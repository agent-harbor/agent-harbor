// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The walk's rules (`specs/REST-Service/API.md` § "Inbox cursors"), on the
//! pure functions alone: no server, no store. The REST-level behaviour (two
//! clients, the store, the stream) is `tests/inbox_cursors.rs`.

use super::*;

fn order(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_string()).collect()
}

/// Presses `dir` once, returning the item landed on and the new walk; a
/// press with nowhere to go leaves the walk as it was.
fn press(walk: &mut Walk, order: &[String], dir: Direction) -> Option<String> {
    let moved = step(walk, order, dir)?;
    assert_eq!(
        moved.version,
        walk.version + 1,
        "every move bumps the version once"
    );
    *walk = moved;
    walk.item_id.clone()
}

fn presses(walk: &mut Walk, order: &[String], dirs: &[Direction]) -> Vec<Option<String>> {
    dirs.iter().map(|dir| press(walk, order, *dir)).collect()
}

use Direction::{Next, Prev};

fn some(ids: &[&str]) -> Vec<Option<String>> {
    ids.iter().map(|id| Some((*id).to_string())).collect()
}

#[test]
fn next_walks_the_order_then_starts_a_new_lap_at_the_top() {
    let items = order(&["a", "b", "c"]);
    let mut walk = Walk::default();
    assert_eq!(
        presses(&mut walk, &items, &[Next, Next, Next]),
        some(&["a", "b", "c"])
    );
    assert_eq!(walk.visited, order(&["a", "b"]));
    // Every item was visited in this lap: the next Next starts over.
    assert_eq!(
        presses(&mut walk, &items, &[Next, Next, Next]),
        some(&["a", "b", "c"])
    );
}

#[test]
fn prev_returns_along_the_visited_stack_and_wraps_from_the_first_to_the_last() {
    let items = order(&["a", "b", "c"]);
    let mut walk = Walk::default();
    presses(&mut walk, &items, &[Next, Next, Next]);
    assert_eq!(presses(&mut walk, &items, &[Prev, Prev]), some(&["b", "a"]));
    assert!(walk.visited.is_empty());
    // At the first item with nothing on the stack, Prev wraps to the last
    // (operator, 2026-11-26), and then keeps stepping back through the order.
    assert_eq!(
        presses(&mut walk, &items, &[Prev, Prev, Prev]),
        some(&["c", "b", "a"])
    );
}

#[test]
fn prev_on_a_cursor_never_moved_lands_on_the_last_item() {
    let items = order(&["a", "b", "c"]);
    let mut walk = Walk::default();
    assert_eq!(press(&mut walk, &items, Prev), Some("c".into()));
}

#[test]
fn next_after_prev_goes_forward_to_the_item_prev_left() {
    let items = order(&["a", "b", "c"]);
    let mut walk = Walk::default();
    presses(&mut walk, &items, &[Next, Next]);
    assert_eq!(press(&mut walk, &items, Prev), Some("a".into()));
    assert_eq!(press(&mut walk, &items, Next), Some("b".into()));
}

#[test]
fn prev_skips_and_discards_visited_items_that_left_the_inbox() {
    let mut walk = Walk::default();
    presses(
        &mut walk,
        &order(&["a", "b", "c", "d"]),
        &[Next, Next, Next, Next],
    );
    assert_eq!(walk.visited, order(&["a", "b", "c"]));
    // `c` and `b` were answered meanwhile.
    let now = order(&["a", "d"]);
    assert_eq!(press(&mut walk, &now, Prev), Some("a".into()));
    assert!(
        walk.visited.is_empty(),
        "the items that left are discarded, not kept"
    );
}

#[test]
fn a_cursor_whose_item_left_is_on_nothing_and_next_starts_from_the_top() {
    let mut walk = Walk::default();
    presses(&mut walk, &order(&["a", "b", "c"]), &[Next, Next]);
    // `b`, the item the cursor is on, was answered.
    let now = order(&["a", "c"]);
    assert_eq!(on_listed(&walk, &now), None);
    // `a` was visited in this lap, so Next goes to `c`; `b` is not pushed.
    assert_eq!(press(&mut walk, &now, Next), Some("c".into()));
    assert_eq!(walk.visited, order(&["a"]));
}

#[test]
fn an_item_entering_ahead_of_the_walk_is_visited_next() {
    let mut walk = Walk::default();
    presses(&mut walk, &order(&["a", "b", "c"]), &[Next, Next]);
    let now = order(&["x", "a", "b", "c"]);
    assert_eq!(presses(&mut walk, &now, &[Next, Next]), some(&["x", "c"]));
}

#[test]
fn with_no_items_neither_direction_moves() {
    let mut walk = Walk::default();
    assert_eq!(step(&walk, &[], Next), None);
    assert_eq!(step(&walk, &[], Prev), None);
    presses(&mut walk, &order(&["a"]), &[Next]);
    let before = walk.clone();
    assert_eq!(step(&walk, &[], Next), None);
    assert_eq!(walk, before, "the cursor is unchanged");
}

#[test]
fn with_only_the_item_the_cursor_is_on_neither_direction_moves() {
    let items = order(&["a"]);
    let mut walk = Walk::default();
    assert_eq!(press(&mut walk, &items, Next), Some("a".into()));
    assert_eq!(step(&walk, &items, Next), None);
    assert_eq!(step(&walk, &items, Prev), None);
}

#[test]
fn the_visited_stack_is_bounded_and_the_lap_stays_inside_it() {
    let ids = (0..(MAX_VISITED + 40)).map(|n| format!("s{n}@1")).collect::<Vec<_>>();
    let mut walk = Walk::default();
    for _ in 0..(MAX_VISITED * 2 + 7) {
        press(&mut walk, &ids, Next);
        assert!(walk.visited.len() <= MAX_VISITED);
        assert!(walk.lap_start <= walk.visited.len());
    }
}

#[test]
fn ahead_lists_the_next_three_presses_each_way() {
    let items = order(&["a", "b", "c", "d", "e"]);
    let walk = Walk::default();
    let targets = ahead(&walk, &items);
    assert_eq!(targets.next, order(&["a", "b", "c"]));
    assert_eq!(targets.prev, order(&["e", "d", "c"]));
    assert_eq!(targets.based_on, 0);

    let mut walk = Walk::default();
    presses(&mut walk, &items, &[Next, Next]);
    let targets = ahead(&walk, &items);
    assert_eq!(targets.next, order(&["c", "d", "e"]));
    assert_eq!(targets.prev, order(&["a", "e", "d"]));
    assert_eq!(targets.based_on, 2);
}

#[test]
fn ahead_stops_where_the_walk_has_nowhere_to_go() {
    assert_eq!(ahead(&Walk::default(), &[]), InboxCursorAhead::default());
    let items = order(&["a"]);
    let targets = ahead(&Walk::default(), &items);
    assert_eq!(targets.next, order(&["a"]));
    assert_eq!(targets.prev, order(&["a"]));
}

#[test]
fn ahead_predicts_every_press_of_a_burst_that_nothing_interrupts() {
    let items = order(&["a", "b", "c", "d", "e"]);
    for dirs in [[Next, Next, Next], [Prev, Prev, Prev]] {
        let mut walk = Walk::default();
        presses(&mut walk, &items, &[Next, Next]);
        let predicted = match dirs[0] {
            Next => ahead(&walk, &items).next,
            Prev => ahead(&walk, &items).prev,
        };
        let landed = presses(&mut walk, &items, &dirs).into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(landed, predicted);
    }
}

// § Fast Next and Prev (proposed): the press's `expectedVersion` and
// `landedOn`.

fn request(expected: u64, landed_on: &str) -> InboxCursorMoveRequest {
    InboxCursorMoveRequest {
        expected_version: Some(expected),
        landed_on: Some(landed_on.to_string()),
    }
}

#[test]
fn a_current_press_lands_where_the_front_end_already_switched() {
    let items = order(&["a", "b", "c"]);
    let mut walk = Walk::default();
    presses(&mut walk, &items, &[Next]);
    // The front-end showed `c` (its `ahead` was older than the order); the
    // server agrees with the screen.
    let moved = reconcile(&walk, &items, Next, &request(walk.version, "c")).expect("moved");
    assert_eq!(moved.item_id.as_deref(), Some("c"));
    assert_eq!(moved.visited, order(&["a"]));
    assert_eq!(moved.version, walk.version + 1);
}

#[test]
fn a_current_prev_onto_a_visited_item_pops_the_stack_to_it() {
    let items = order(&["a", "b", "c", "d"]);
    let mut walk = Walk::default();
    presses(&mut walk, &items, &[Next, Next, Next, Next]);
    let moved = reconcile(&walk, &items, Prev, &request(walk.version, "b")).expect("moved");
    assert_eq!(moved.item_id.as_deref(), Some("b"));
    assert_eq!(moved.visited, order(&["a"]));
}

#[test]
fn a_stale_press_follows_the_servers_rules() {
    let items = order(&["a", "b", "c"]);
    let mut walk = Walk::default();
    presses(&mut walk, &items, &[Next, Next]);
    let moved = reconcile(&walk, &items, Next, &request(walk.version - 1, "a")).expect("moved");
    assert_eq!(moved, step(&walk, &items, Next).expect("rules"));
}

#[test]
fn a_press_onto_an_item_that_left_follows_the_servers_rules() {
    let items = order(&["a", "b", "c"]);
    let mut walk = Walk::default();
    presses(&mut walk, &items, &[Next]);
    let moved = reconcile(&walk, &items, Next, &request(walk.version, "gone")).expect("moved");
    assert_eq!(moved, step(&walk, &items, Next).expect("rules"));
}

#[test]
fn a_burst_numbered_from_one_ahead_is_current_at_every_press() {
    // Press k of a burst sends `basedOn + k - 1`: each is current when it
    // arrives, so each lands on the id the front-end switched to.
    let items = order(&["a", "b", "c", "d"]);
    let mut walk = Walk::default();
    let predicted = ahead(&walk, &items);
    for (k, landed_on) in predicted.next.iter().enumerate() {
        let expected = predicted.based_on + k as u64;
        assert_eq!(walk.version, expected);
        walk = reconcile(&walk, &items, Next, &request(expected, landed_on)).expect("moved");
        assert_eq!(walk.item_id.as_ref(), Some(landed_on));
    }
}

#[test]
fn an_empty_request_is_the_servers_rules() {
    let items = order(&["a", "b"]);
    let walk = Walk::default();
    assert_eq!(
        reconcile(&walk, &items, Next, &InboxCursorMoveRequest::default()),
        step(&walk, &items, Next)
    );
}

#[test]
fn after_a_next_from_x_prev_goes_to_x_then_where_prev_went_from_x() {
    // The front-end's local shift of `ahead` after a Next (§ Fast Next and
    // Prev, point 2) is exact: Prev does not depend on the lap.
    let items = order(&["a", "b", "c", "d", "e"]);
    for presses_before in 1..=6 {
        let mut walk = Walk::default();
        for _ in 0..presses_before {
            press(&mut walk, &items, Next);
        }
        let from = walk.item_id.clone().expect("on an item");
        let before = ahead(&walk, &items);
        press(&mut walk, &items, Next);
        let mut shifted = vec![from];
        shifted.extend(before.prev.iter().take(INBOX_CURSOR_AHEAD - 1).cloned());
        assert_eq!(
            ahead(&walk, &items).prev,
            shifted,
            "after {presses_before} presses"
        );
    }
}
