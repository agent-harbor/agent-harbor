// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`super::fuse`] and [`super::Cursor`]: the order, the lineage rule, what is
//! left out, and resuming.

use super::*;
use ah_rest_api_contract::SessionLogLevel;
use ah_rest_api_contract::areq_ledger::{LineageRole, TurnAuthor};
use chrono::{DateTime, TimeZone as _, Utc};

fn at(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(1_800_000_000_000 + ms).unwrap()
}

fn ms(offset: i64) -> u64 {
    u64::try_from(1_800_000_000_000 + offset).unwrap()
}

fn turn(seq: u64, author: TurnAuthor, text: &str, when: i64) -> ConversationTurn {
    ConversationTurn {
        seq,
        author,
        text: text.into(),
        at: at(when),
        fork_session_id: None,
    }
}

fn decision(session: &str, for_turn: u64, reused: bool, when: i64) -> ConversationLineage {
    ConversationLineage {
        session_id: session.into(),
        role: LineageRole::Reply,
        for_turn,
        reused,
        at: at(when),
    }
}

fn log(text: &str, when: i64) -> SessionEvent {
    SessionEvent::log(SessionLogLevel::Info, text.into(), None, ms(when))
}

fn prompt(text: &str, when: i64) -> SessionEvent {
    SessionEvent::user_input(text.into(), "text", None, None, ms(when))
}

/// Each frame as `kind:what`.
fn names(frames: &[(Frame, String)]) -> Vec<String> {
    frames
        .iter()
        .map(|(frame, _)| match frame {
            Frame::Turn(turn) => format!("turn:{}", turn.text),
            Frame::Lineage(entry) => {
                format!(
                    "lineage:{}@{}{}",
                    entry.session_id,
                    entry.for_turn,
                    if entry.reused { "+" } else { "" }
                )
            }
            Frame::Session { session_id, event } => match event.as_ref() {
                SessionEvent::Log(log) => {
                    format!("{session_id}:{}", String::from_utf8_lossy(&log.message))
                }
                other => format!("{session_id}:{other:?}"),
            },
        })
        .collect()
}

/// What [`fuse`] is given: turns, decisions, and each session's events.
type Conversation = (
    Vec<ConversationTurn>,
    Vec<ConversationLineage>,
    Vec<Vec<(i64, SessionEvent)>>,
);

/// A conversation answered by F1, then, after the window, by a fresh F2. Both
/// decisions are recorded when the Manager turn is posted, after the events,
/// as the REST route records them before the turn router exists.
fn two_forks() -> Conversation {
    let turns = vec![
        turn(1, TurnAuthor::Operator, "OP-1", 0),
        turn(2, TurnAuthor::Manager, "MGR-1", 40),
        turn(3, TurnAuthor::Operator, "OP-2", 100),
        turn(4, TurnAuthor::Manager, "MGR-2", 140),
    ];
    let lineage = vec![decision("F1", 1, false, 40), decision("F2", 3, false, 140)];
    let events = vec![
        vec![
            (1, prompt("KICKOFF-1", 10)),
            (2, log("WORK-1a", 20)),
            (3, log("WORK-1b", 30)),
        ],
        vec![(7, prompt("KICKOFF-2", 110)), (8, log("WORK-2", 120))],
    ];
    (turns, lineage, events)
}

#[test]
fn a_session_is_named_before_its_first_event_and_its_prompts_are_left_out() {
    let (turns, lineage, events) = two_forks();
    let mut cursor = Cursor::default();
    let frames = fuse(&turns, &lineage, events, &mut cursor);
    assert_eq!(
        names(&frames),
        [
            "turn:OP-1",
            "lineage:F1@1",
            "F1:WORK-1a",
            "F1:WORK-1b",
            "turn:MGR-1",
            "turn:OP-2",
            "lineage:F2@3",
            "F2:WORK-2",
            "turn:MGR-2",
        ]
    );
    assert_eq!(
        cursor,
        Cursor {
            turns: 4,
            lineage: 2,
            events: vec![3, 8]
        }
    );
    // Every frame id is distinct and names the cursor after its frame.
    let ids: std::collections::BTreeSet<&String> = frames.iter().map(|(_, id)| id).collect();
    assert_eq!(ids.len(), frames.len());
    assert_eq!(frames.last().unwrap().1, cursor.encode());
}

#[test]
fn a_resumed_stream_gets_the_rest_and_nothing_twice() {
    let (turns, lineage, events) = two_forks();
    let all = fuse(&turns, &lineage, events.clone(), &mut Cursor::default());
    for split in 0..all.len() {
        let mut cursor = Cursor::parse(&all[split].1).unwrap();
        let rest = fuse(&turns, &lineage, events.clone(), &mut cursor);
        assert_eq!(
            names(&rest),
            names(&all[split + 1..]),
            "resumed after frame {split}"
        );
    }
}

#[test]
fn a_kept_session_is_named_again_for_the_next_turn_without_repeating_its_events() {
    let turns = vec![
        turn(1, TurnAuthor::Operator, "OP-1", 0),
        turn(2, TurnAuthor::Manager, "MGR-1", 40),
        turn(3, TurnAuthor::Operator, "OP-2", 50),
        turn(4, TurnAuthor::Manager, "MGR-2", 90),
    ];
    let lineage = vec![decision("F1", 1, false, 5), decision("F1", 3, true, 55)];
    let events = vec![vec![(1, log("A", 20)), (2, log("B", 70))]];
    let mut cursor = Cursor::default();
    let frames = fuse(&turns, &lineage, events, &mut cursor);
    assert_eq!(
        names(&frames),
        [
            "turn:OP-1",
            "lineage:F1@1",
            "F1:A",
            "turn:MGR-1",
            "turn:OP-2",
            "lineage:F1@3+",
            "F1:B",
            "turn:MGR-2"
        ]
    );
    assert_eq!(cursor.events, vec![2], "one serving session, one position");
}

#[test]
fn a_live_read_adds_only_what_is_new() {
    let (turns, lineage, events) = two_forks();
    let mut cursor = Cursor::default();
    fuse(&turns, &lineage, events, &mut cursor);
    let mut later_turns = turns.clone();
    later_turns.push(turn(5, TurnAuthor::Operator, "OP-3", 200));
    // The store reads F2 after its position only.
    let later_events = vec![Vec::new(), vec![(9, log("LIVE", 210))]];
    let frames = fuse(&later_turns, &lineage, later_events, &mut cursor);
    assert_eq!(names(&frames), ["turn:OP-3", "F2:LIVE"]);
}

#[test]
fn a_left_out_event_still_moves_the_cursor() {
    let turns = vec![turn(1, TurnAuthor::Operator, "OP-1", 0)];
    let lineage = vec![decision("F1", 1, false, 1)];
    let events = vec![vec![(4, prompt("KICKOFF", 10))]];
    let mut cursor = Cursor::default();
    let frames = fuse(&turns, &lineage, events, &mut cursor);
    assert_eq!(names(&frames), ["turn:OP-1", "lineage:F1@1"]);
    assert_eq!(cursor.events, vec![4]);
}

#[test]
fn a_cursor_round_trips_and_a_foreign_id_is_refused() {
    let cursor = Cursor {
        turns: 7,
        lineage: 3,
        events: vec![0, 12, 5],
    };
    assert_eq!(cursor.encode(), "c1.7.3.0.12.5");
    assert_eq!(Cursor::parse(&cursor.encode()).unwrap(), cursor);
    assert_eq!(Cursor::parse("c1.0.0").unwrap(), Cursor::default());
    for bad in [
        "",
        "17",
        "c2.1.1",
        "c1.x.0",
        "c1.1",
        "c1.1.1.-4",
        "c1.1.1.a",
    ] {
        assert!(Cursor::parse(bad).is_err(), "{bad:?} is refused");
    }
    assert_eq!(Cursor::from_request(None, None).unwrap(), Cursor::default());
    assert_eq!(
        Cursor::from_request(Some("c1.2.0"), Some("c1.9.0")).unwrap().turns,
        2,
        "the query wins over the header"
    );
}

/// A session whose recorder stamped an event earlier than one it stored
/// before (the store order is the cursor's): the events keep store order, so
/// a later read never delivers one twice.
#[test]
fn a_session_keeps_its_store_order_whatever_its_stamps_say() {
    let turns = vec![turn(1, TurnAuthor::Operator, "OP-1", 0)];
    let lineage = vec![decision("F1", 1, false, 1)];
    let events = vec![vec![
        (2, log("LATE-STAMP", 50)),
        (4, log("A", 40)),
        (5, log("B", 41)),
    ]];
    let mut cursor = Cursor::default();
    let frames = fuse(&turns, &lineage, events.clone(), &mut cursor);
    assert_eq!(
        names(&frames),
        ["turn:OP-1", "lineage:F1@1", "F1:LATE-STAMP", "F1:A", "F1:B"]
    );
    assert_eq!(cursor.events, vec![5]);
    assert!(
        fuse(&turns, &lineage, events, &mut cursor).is_empty(),
        "nothing twice"
    );
}
