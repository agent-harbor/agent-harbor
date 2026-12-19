// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the selector. Nothing is mocked: the selector is a pure
//! function of its candidates, its options and the time, so every test passes
//! explicit times and builds the warmth estimates the way the shared
//! `ah_llm_cost::warmth` reports them.

use std::time::Duration;

use ah_domain_types::SessionPriority::{self, High, Low, Normal, Urgent};
use ah_llm_cost::{CacheWarmth, Stake, WarmthConfidence, WarmthState};
use chrono::{DateTime, Utc};

use crate::{
    Boost, BoostReason, InboxCandidate, InboxItemKind, RankedItem, SelectorConfig, next_change,
    rank,
};
use BoostReason::{CacheWarm, Recent};
use InboxItemKind::{AsyncFeedback, BlockedQuestion, EndedTurn, LoginRequest, PermissionGate};

const MIN: i64 = 60;
const HOUR: i64 = 3600;

fn t(secs: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000 + secs, 0).expect("time")
}

/// The selector's `now` in every case.
fn now() -> DateTime<Utc> {
    t(0)
}

/// A warm estimate expiring `left` seconds from now, on a `ttl`-second cache,
/// with a stake of `stake` token equivalents.
fn warm(left: i64, ttl: u64, stake: u64, confidence: WarmthConfidence) -> CacheWarmth {
    CacheWarmth {
        state: WarmthState::Warm,
        deadline: Some(now() + chrono::Duration::seconds(left)),
        confidence,
        surface: None,
        ttl_secs: Some(ttl),
        anchor: Some(now() + chrono::Duration::seconds(left - ttl as i64)),
        prefix_tokens: Some(stake),
        stake: Some(Stake::TokenEquivalents(stake)),
        source: None,
    }
}

fn exact_warm(left: i64, ttl: u64, stake: u64) -> CacheWarmth {
    warm(left, ttl, stake, WarmthConfidence::Exact)
}

fn with_state(state: WarmthState, stake: Option<u64>) -> CacheWarmth {
    CacheWarmth {
        state,
        deadline: None,
        confidence: WarmthConfidence::Estimated,
        surface: None,
        ttl_secs: None,
        anchor: None,
        prefix_tokens: None,
        stake: stake.map(Stake::TokenEquivalents),
        source: None,
    }
}

fn cold(stake: u64) -> CacheWarmth {
    with_state(WarmthState::Cold, Some(stake))
}

/// An item of `kind` at `priority` that entered the inbox `ago` seconds
/// before now.
fn item(
    id: &str,
    kind: InboxItemKind,
    priority: SessionPriority,
    ago: i64,
    warmth: Option<CacheWarmth>,
) -> InboxCandidate {
    InboxCandidate {
        id: id.to_string(),
        session_id: Some(format!("session-{id}")),
        kind,
        priority,
        entered_at: now() - chrono::Duration::seconds(ago),
        warmth,
        live_blocking: false,
    }
}

fn ids(ranked: &[RankedItem]) -> Vec<&str> {
    ranked.iter().map(|item| item.candidate.id.as_str()).collect()
}

fn find<'a>(ranked: &'a [RankedItem], id: &str) -> &'a RankedItem {
    ranked
        .iter()
        .find(|item| item.candidate.id == id)
        .unwrap_or_else(|| panic!("{id} ranked"))
}

fn reasons(item: &RankedItem) -> Vec<BoostReason> {
    item.boosts.iter().map(|boost| boost.reason).collect()
}

/// The mixed table the order and the explanations are checked over: every
/// level, every kind, warm / expiring / cold / neutral / unknown / no
/// estimate, stakes above and below the threshold, recent and old stops.
fn order_table() -> Vec<InboxCandidate> {
    vec![
        item("A", EndedTurn, Urgent, 2 * HOUR, Some(cold(100_000))),
        item(
            "B",
            BlockedQuestion,
            High,
            30 * MIN,
            Some(exact_warm(40 * MIN, 3600, 300_000)),
        ),
        item(
            "C",
            EndedTurn,
            Normal,
            20 * MIN,
            Some(exact_warm(20 * MIN, 3600, 100_000)),
        ),
        item("D", EndedTurn, High, 3 * HOUR, Some(cold(400_000))),
        item(
            "E",
            EndedTurn,
            Low,
            2 * MIN,
            Some(with_state(WarmthState::Unknown, None)),
        ),
        item(
            "F",
            BlockedQuestion,
            Normal,
            HOUR,
            Some(exact_warm(10 * MIN, 3600, 10_000)),
        ),
        item(
            "G",
            AsyncFeedback,
            Normal,
            5 * MIN,
            Some(exact_warm(50 * MIN, 3600, 900_000)),
        ),
        item("H", EndedTurn, Normal, 90 * MIN, Some(cold(200_000))),
        item("I", EndedTurn, Normal, 3 * HOUR, Some(cold(50_000))),
        item("J", PermissionGate, Normal, 2 * HOUR, None),
        item("K", LoginRequest, Normal, 4 * HOUR, None),
        item(
            "L",
            EndedTurn,
            Normal,
            5 * MIN,
            Some(exact_warm(4 * MIN, 300, 50_000)),
        ),
        item("M", EndedTurn, Low, HOUR, Some(cold(10_000))),
        item("N", EndedTurn, Urgent, MIN, None),
    ]
}

/// The full order of a mixed table, each item's effective level and boost
/// reasons, and the boost deadlines that order the boosted items.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#order
#[test]
fn test_selector_order_rules() {
    let ranked = rank(order_table(), &SelectorConfig::default(), now());

    // urgent: N (recent) before A; high: L, C, B boosted by deadline, then D;
    // normal: E (raised from low), then the stopped items by stake (H, I, F)
    // and age (K, J), then the async feedback G; low: M.
    assert_eq!(
        ids(&ranked),
        [
            "N", "A", "L", "C", "B", "D", "E", "H", "I", "F", "K", "J", "G", "M"
        ],
        "the full order"
    );
    for (index, item) in ranked.iter().enumerate() {
        assert_eq!(
            item.position,
            index + 1,
            "{} is numbered by its place",
            item.candidate.id
        );
    }

    let expected: [(&str, SessionPriority, &[BoostReason]); 14] = [
        ("N", Urgent, &[Recent]),
        ("A", Urgent, &[]),
        ("L", High, &[CacheWarm, Recent]),
        ("C", High, &[CacheWarm]),
        // A high session that qualifies keeps its level: a boost never
        // reaches urgent.
        ("B", High, &[CacheWarm]),
        ("D", High, &[]),
        ("E", Normal, &[Recent]),
        ("H", Normal, &[]),
        ("I", Normal, &[]),
        // Warm, but its stake is below the threshold.
        ("F", Normal, &[]),
        ("K", Normal, &[]),
        ("J", Normal, &[]),
        // Its agent is working: never boosted, whatever its cache.
        ("G", Normal, &[]),
        ("M", Low, &[]),
    ];
    for (id, effective, boost_reasons) in expected {
        let item = find(&ranked, id);
        assert_eq!(
            item.effective_priority, effective,
            "{id}'s effective priority"
        );
        assert_eq!(reasons(item), boost_reasons, "{id}'s boost reasons");
    }
    assert!(find(&ranked, "C").raised() && find(&ranked, "E").raised());
    assert!(!find(&ranked, "B").raised() && find(&ranked, "B").boosted());

    // Boost deadlines: the cache's minus the reach margin (3 minutes above
    // a 10-minute lifetime, 1 minute up to it), the stop plus the window;
    // L has both and uses the later.
    let at = |secs: i64| Some(now() + chrono::Duration::seconds(secs));
    assert_eq!(find(&ranked, "B").boost_deadline(), at(37 * MIN));
    assert_eq!(find(&ranked, "C").boost_deadline(), at(17 * MIN));
    assert_eq!(
        find(&ranked, "L").boosts,
        [
            Boost {
                reason: CacheWarm,
                until: at(3 * MIN)
            },
            Boost {
                reason: Recent,
                until: at(5 * MIN)
            }
        ]
    );
    assert_eq!(find(&ranked, "L").boost_deadline(), at(5 * MIN));
    assert_eq!(find(&ranked, "E").boost_deadline(), at(8 * MIN));
    assert_eq!(find(&ranked, "A").boost_deadline(), None);

    // The order does not depend on the order the candidates arrive in.
    let mut reversed = order_table();
    reversed.reverse();
    assert_eq!(
        ids(&rank(reversed, &SelectorConfig::default(), now())),
        ids(&ranked)
    );
}

/// Each item's explanation line in the mixed table.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#explanation
#[test]
fn test_selector_explanation_lines() {
    let ranked = rank(order_table(), &SelectorConfig::default(), now());
    let expected = [
        ("N", "Urgent priority · stopped 1 minute ago"),
        ("A", "Urgent priority · cache cold"),
        (
            "L",
            "Normal priority, raised · cache warm, 4:00 left · stopped 5 minutes ago",
        ),
        ("C", "Normal priority, raised · cache warm, 20:00 left"),
        ("B", "High priority · cache warm, 40:00 left"),
        ("E", "Low priority, raised · stopped 2 minutes ago"),
        ("F", "Normal priority · cache warm, 10:00 left"),
        ("G", "Normal priority · agent still working"),
        ("H", "Normal priority · cache cold"),
        ("K", "Normal priority · waiting 4 hours"),
        ("J", "Normal priority · waiting 2 hours"),
    ];
    for (id, line) in expected {
        assert_eq!(find(&ranked, id).explanation, line, "{id}'s explanation");
    }

    // A learned estimate shows no seconds; a lifetime over an hour shows
    // hours; a neutral surface says timing does not matter.
    let others = rank(
        [
            item(
                "learned",
                EndedTurn,
                Normal,
                HOUR,
                Some(warm(30 * MIN, 3600, 90_000, WarmthConfidence::Learned)),
            ),
            item(
                "long",
                EndedTurn,
                High,
                2 * HOUR,
                Some(exact_warm(70 * MIN + 5, 7200, 90_000)),
            ),
            item(
                "neutral",
                EndedTurn,
                Low,
                2 * HOUR,
                Some(with_state(WarmthState::Neutral, None)),
            ),
            item("now", EndedTurn, Low, 10, None),
        ],
        &SelectorConfig::default(),
        now(),
    );
    assert_eq!(
        find(&others, "learned").explanation,
        "Normal priority, raised · cache likely warm"
    );
    assert_eq!(
        find(&others, "long").explanation,
        "High priority · cache warm, 1:10:05 left"
    );
    assert_eq!(
        find(&others, "neutral").explanation,
        "Low priority · request-billed plan, timing does not matter"
    );
    assert_eq!(
        find(&others, "now").explanation,
        "Low priority, raised · stopped just now"
    );
}

/// A warm item one second inside the reach margin is expiring and loses its
/// cache boost; one second outside it is boosted; a recent item keeps its
/// recency boost either way.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#order
#[test]
fn test_selector_reach_margin_drops_cache_boost() {
    // (lifetime, its auto reach margin): 3 minutes above 10 minutes, 1
    // minute up to it.
    for (ttl, margin) in [(3600_u64, 3 * MIN), (300, MIN)] {
        let ranked = rank(
            [
                item(
                    "inside",
                    EndedTurn,
                    Normal,
                    HOUR,
                    Some(exact_warm(margin - 1, ttl, 300_000)),
                ),
                item(
                    "outside",
                    EndedTurn,
                    Normal,
                    HOUR,
                    Some(exact_warm(margin + 1, ttl, 300_000)),
                ),
                item(
                    "inside-recent",
                    EndedTurn,
                    Normal,
                    2 * MIN,
                    Some(exact_warm(margin - 1, ttl, 300_000)),
                ),
                item(
                    "outside-recent",
                    EndedTurn,
                    Normal,
                    2 * MIN,
                    Some(exact_warm(margin + 1, ttl, 300_000)),
                ),
            ],
            &SelectorConfig::default(),
            now(),
        );
        let inside = find(&ranked, "inside");
        assert_eq!(
            inside.cache_state,
            Some(WarmthState::Expiring),
            "ttl {ttl}: inside the margin"
        );
        assert!(
            inside.boosts.is_empty(),
            "ttl {ttl}: an expiring cache earns no boost"
        );
        assert_eq!(inside.effective_priority, Normal);
        assert_eq!(
            inside.explanation,
            "Normal priority · cache likely to expire before you finish"
        );

        let outside = find(&ranked, "outside");
        assert_eq!(
            outside.cache_state,
            Some(WarmthState::Warm),
            "ttl {ttl}: outside the margin"
        );
        assert_eq!(reasons(outside), [CacheWarm], "ttl {ttl}");
        assert_eq!(outside.effective_priority, High);

        assert_eq!(
            reasons(find(&ranked, "inside-recent")),
            [Recent],
            "ttl {ttl}"
        );
        assert_eq!(
            reasons(find(&ranked, "outside-recent")),
            [CacheWarm, Recent],
            "ttl {ttl}"
        );
    }

    // A configured margin replaces the automatic one.
    let config = SelectorConfig {
        reach_margin: ah_llm_cost::ReachMargin::Fixed(600),
        ..SelectorConfig::default()
    };
    let ranked = rank(
        [item(
            "x",
            EndedTurn,
            Normal,
            HOUR,
            Some(exact_warm(9 * MIN, 3600, 300_000)),
        )],
        &config,
        now(),
    );
    assert_eq!(ranked[0].cache_state, Some(WarmthState::Expiring));
    assert!(ranked[0].boosts.is_empty());

    // Past the deadline the estimate reads cold, whatever it said before.
    let ranked = rank(
        [item(
            "x",
            EndedTurn,
            Normal,
            HOUR,
            Some(exact_warm(10, 3600, 300_000)),
        )],
        &SelectorConfig::default(),
        now() + chrono::Duration::seconds(11),
    );
    assert_eq!(ranked[0].cache_state, Some(WarmthState::Cold));
}

/// A just-stopped session on a request-billed surface is boosted for
/// recency, and after the window is ordered by priority and age alone.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#order
#[test]
fn test_selector_neutral_surface_gets_recency_but_no_cache_boost() {
    let candidates = || {
        [
            item(
                "neutral",
                EndedTurn,
                Normal,
                2 * MIN,
                Some(with_state(WarmthState::Neutral, None)),
            ),
            item(
                "older",
                EndedTurn,
                Normal,
                12 * MIN,
                Some(with_state(WarmthState::Unknown, None)),
            ),
        ]
    };
    let ranked = rank(candidates(), &SelectorConfig::default(), now());
    assert_eq!(ids(&ranked), ["neutral", "older"]);
    let neutral = find(&ranked, "neutral");
    assert_eq!(
        reasons(neutral),
        [Recent],
        "recency applies on every surface"
    );
    assert_eq!(neutral.effective_priority, High);
    assert_eq!(
        neutral.explanation,
        "Normal priority, raised · request-billed plan, timing does not matter · stopped 2 minutes ago"
    );
    // The older item stopped 12 minutes ago: its window has ended.
    assert!(find(&ranked, "older").boosts.is_empty());

    // Nine minutes on, the neutral session's window has ended (11 minutes)
    // and the older one's long before: priority and age alone.
    let later = now() + chrono::Duration::seconds(9 * MIN);
    let ranked = rank(candidates(), &SelectorConfig::default(), later);
    assert_eq!(ids(&ranked), ["older", "neutral"], "the oldest first");
    for item in &ranked {
        assert!(
            item.boosts.is_empty(),
            "{} is no longer boosted",
            item.candidate.id
        );
        assert_eq!(item.effective_priority, Normal);
    }

    // With the window off nothing is boosted for recency even at once.
    let off = SelectorConfig {
        recency_window: None,
        ..SelectorConfig::default()
    };
    assert!(rank(candidates(), &off, now()).iter().all(|item| item.boosts.is_empty()));
    // With the cache boost off a warm cache earns nothing.
    let no_cache = SelectorConfig {
        cache_boost: false,
        ..SelectorConfig::default()
    };
    let ranked = rank(
        [item(
            "w",
            EndedTurn,
            Low,
            HOUR,
            Some(exact_warm(HOUR, 3600, 900_000)),
        )],
        &no_cache,
        now(),
    );
    assert!(ranked[0].boosts.is_empty());
    assert_eq!(ranked[0].effective_priority, Low);
}

/// Local inference is gated by prefill time, and a capacity surface with no
/// deadline gives an open-ended cache boost ordered after timed ones.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#order
#[test]
fn test_selector_local_inference_threshold_is_prefill_time() {
    let local = |prefill: f64| CacheWarmth {
        stake: Some(Stake::PrefillSeconds(prefill)),
        ..with_state(WarmthState::Warm, None)
    };
    let ranked = rank(
        [
            item("slow", EndedTurn, Normal, HOUR, Some(local(12.0))),
            item("fast", EndedTurn, Normal, HOUR, Some(local(8.0))),
            item(
                "timed",
                EndedTurn,
                Normal,
                HOUR,
                Some(exact_warm(HOUR, 3600, 300_000)),
            ),
        ],
        &SelectorConfig::default(),
        now(),
    );
    assert_eq!(ids(&ranked), ["timed", "slow", "fast"]);
    assert_eq!(
        find(&ranked, "slow").boosts,
        [Boost {
            reason: CacheWarm,
            until: None
        }]
    );
    assert!(
        find(&ranked, "fast").boosts.is_empty(),
        "under 10 s of prefill"
    );
}

/// Over every case of the order table and the explanation cases, no line
/// names money or shows the stake.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#non-goals
#[test]
fn test_selector_explanations_contain_no_money() {
    let mut lines = Vec::new();
    for at in [0, 3 * MIN, 9 * MIN, 30 * MIN, 2 * HOUR] {
        let when = now() + chrono::Duration::seconds(at);
        lines.extend(
            rank(order_table(), &SelectorConfig::default(), when)
                .into_iter()
                .map(|item| item.explanation),
        );
    }
    lines.extend(
        rank(
            [
                item(
                    "n",
                    EndedTurn,
                    Low,
                    2 * HOUR,
                    Some(with_state(WarmthState::Neutral, None)),
                ),
                item(
                    "l",
                    EndedTurn,
                    Normal,
                    HOUR,
                    Some(warm(30 * MIN, 3600, 90_000, WarmthConfidence::Learned)),
                ),
            ],
            &SelectorConfig::default(),
            now(),
        )
        .into_iter()
        .map(|item| item.explanation),
    );
    assert!(
        lines.len() > 70,
        "every case was explained ({} lines)",
        lines.len()
    );
    for line in &lines {
        let lower = line.to_lowercase();
        for forbidden in [
            "$", "€", "£", "¥", "cost", "saved", "price", "token", "stake",
        ] {
            assert!(
                !lower.contains(forbidden),
                "{line:?} contains {forbidden:?}"
            );
        }
        for stake in [
            "300000", "300,000", "100000", "900000", "400000", "200000", "50000",
        ] {
            assert!(!line.contains(stake), "{line:?} shows a stake");
        }
    }
}

/// The next instant the order changes on its own: the earliest boost end,
/// expiring start or deadline among the items.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Inbox-Prioritization.md#stability
#[test]
fn test_selector_next_change_is_the_earliest_timed_transition() {
    let config = SelectorConfig::default();
    let at = |secs: i64| now() + chrono::Duration::seconds(secs);

    // L's cache boost ends at +3 min (deadline 4 min, margin 1 min), before
    // anything else in the table changes.
    let ranked = rank(order_table(), &config, now());
    assert_eq!(
        next_change(&ranked, &config, now()),
        Some(at(3 * MIN) + chrono::Duration::milliseconds(1))
    );

    // An expiring cache changes again at its deadline; a recent item when
    // its window ends.
    let ranked = rank(
        [
            item(
                "expiring",
                EndedTurn,
                Normal,
                HOUR,
                Some(exact_warm(30, 300, 300_000)),
            ),
            item("recent", EndedTurn, Normal, 9 * MIN, None),
        ],
        &config,
        now(),
    );
    assert_eq!(next_change(&ranked, &config, now()), Some(at(30)));
    let ranked = rank(
        [item("recent", EndedTurn, Normal, 9 * MIN, None)],
        &config,
        now(),
    );
    assert_eq!(next_change(&ranked, &config, now()), Some(at(MIN)));

    // A warm cache below the threshold is not boosted but still changes
    // its explanation when it starts expiring: the first instant less than
    // the margin is left (the tracker's convention, `deadline_state`).
    let ranked = rank(
        [item(
            "small",
            EndedTurn,
            Normal,
            HOUR,
            Some(exact_warm(10 * MIN, 3600, 1_000)),
        )],
        &config,
        now(),
    );
    assert_eq!(
        next_change(&ranked, &config, now()),
        Some(at(7 * MIN) + chrono::Duration::milliseconds(1))
    );

    // Nothing timed: cold, unknown, async feedback past its window.
    let ranked = rank(
        [
            item("cold", EndedTurn, Normal, HOUR, Some(cold(1))),
            item("fb", AsyncFeedback, Normal, MIN, None),
        ],
        &config,
        now(),
    );
    assert_eq!(next_change(&ranked, &config, now()), None);
    let _ = Duration::ZERO;
}

/// The inbox page's three more kinds (`specs/Inbox-Prioritization.md`
/// § Inbox Items): their wire spellings, and which of them let a cache age.
/// A security approval stops the agent on its gate and an interactive
/// command waits on a terminal, so their caches are at risk; an AREQ
/// approval waits on a person while the Manager's session keeps running.
#[test]
fn the_inbox_page_kinds_are_spelled_and_age_as_the_table_says() {
    use InboxItemKind::{AreqApproval, InteractiveCommand, SecurityApproval};
    assert_eq!(SecurityApproval.as_str(), "security_approval");
    assert_eq!(AreqApproval.as_str(), "areq_approval");
    assert_eq!(InteractiveCommand.as_str(), "interactive_command");
    assert!(SecurityApproval.agent_stopped());
    assert!(InteractiveCommand.agent_stopped());
    assert!(!AreqApproval.agent_stopped());
    assert_eq!(InboxItemKind::ALL.len(), 13);
    let spelled: std::collections::HashSet<&str> =
        InboxItemKind::ALL.iter().map(|kind| kind.as_str()).collect();
    assert_eq!(
        spelled.len(),
        InboxItemKind::ALL.len(),
        "every kind has its own spelling"
    );
}

/// A call's verdict to confirm (`specs/Inbox-Prioritization.md` § Inbox
/// Items, `call_verdict`): spelled as the wire names it, and it does not
/// await input, so it lets no cache age and is never boosted.
#[test]
fn a_call_verdict_is_spelled_as_the_wire_names_it_and_lets_no_cache_age() {
    assert_eq!(InboxItemKind::CallVerdict.as_str(), "call_verdict");
    assert!(!InboxItemKind::CallVerdict.agent_stopped());
    assert!(InboxItemKind::ALL.contains(&InboxItemKind::CallVerdict));
}

/// A call verdict sorts with the async feedback requests, after the items
/// whose agent is stopped at its level (rule 4), and gets no cache boost.
#[test]
fn a_call_verdict_ranks_after_a_stopped_agent_at_its_level_and_is_not_boosted() {
    let config = SelectorConfig::default();
    let ranked = rank(
        vec![
            // A warm cache with a large stake would boost a stopped agent's item.
            item(
                "verdict",
                InboxItemKind::CallVerdict,
                Normal,
                HOUR,
                Some(exact_warm(600, 3600, 50_000_000)),
            ),
            item("stopped", EndedTurn, Normal, MIN, None),
        ],
        &config,
        now(),
    );
    assert_eq!(ids(&ranked), ["stopped", "verdict"]);
    assert!(
        !find(&ranked, "verdict").boosted(),
        "a call verdict saves no cache"
    );
}

/// An unreviewed rough note (`specs/Inbox-Prioritization.md` § Inbox Items,
/// `unreviewed_note`): spelled as the wire names it, and no agent waits on
/// it, so it lets no cache age.
#[test]
fn an_unreviewed_note_is_spelled_as_the_wire_names_it_and_lets_no_cache_age() {
    assert_eq!(InboxItemKind::UnreviewedNote.as_str(), "unreviewed_note");
    assert!(!InboxItemKind::UnreviewedNote.agent_stopped());
    assert!(InboxItemKind::UnreviewedNote.awaits_no_agent());
    assert!(InboxItemKind::CallVerdict.awaits_no_agent());
    assert!(!InboxItemKind::AsyncFeedback.awaits_no_agent());
    assert!(InboxItemKind::ALL.contains(&InboxItemKind::UnreviewedNote));
}

/// "It sorts with the async feedback requests in rule 4, after the items
/// whose agent is stopped, and rule 6 puts the older notes first", with no
/// boost; at `low` a day of notes sits below every `normal` item.
#[test]
fn notes_rank_after_the_stopped_agents_oldest_first_and_low_below_normal() {
    let config = SelectorConfig::default();
    let ranked = rank(
        vec![
            item("note-new", InboxItemKind::UnreviewedNote, Low, MIN, None),
            item(
                "note-old",
                InboxItemKind::UnreviewedNote,
                Low,
                HOUR,
                Some(exact_warm(600, 3600, 50_000_000)),
            ),
            item("normal-feedback", AsyncFeedback, Normal, MIN, None),
            item(
                "note-normal",
                InboxItemKind::UnreviewedNote,
                Normal,
                HOUR,
                None,
            ),
            item("stopped", EndedTurn, Normal, MIN, None),
        ],
        &config,
        now(),
    );
    assert_eq!(
        ids(&ranked),
        [
            "stopped",
            "note-normal",
            "normal-feedback",
            "note-old",
            "note-new"
        ]
    );
    assert!(
        !find(&ranked, "note-old").boosted(),
        "a note saves no cache"
    );
}

/// A note's explanation is how long it has waited; the server names it.
#[test]
fn an_item_no_agent_waits_on_is_explained_by_its_wait() {
    let ranked = rank(
        vec![
            item("note", InboxItemKind::UnreviewedNote, Low, 2 * HOUR, None),
            item("verdict", InboxItemKind::CallVerdict, Normal, 3 * MIN, None),
        ],
        &SelectorConfig::default(),
        now(),
    );
    assert_eq!(find(&ranked, "note").explanation, "waiting 2 hours");
    assert_eq!(find(&ranked, "verdict").explanation, "waiting 3 minutes");
}

/// Rule 0 (operator, 2026-12-18, R94): a question a running agent is blocked
/// on comes first, above an `urgent` item, a boosted one and an async feedback
/// request, and above the same question parked by an agent that has exited.
#[test]
fn test_selector_live_blocking_question_leads_every_level() {
    let live = InboxCandidate {
        live_blocking: true,
        ..item(
            "live",
            InboxItemKind::BlockedQuestion,
            SessionPriority::Low,
            5,
            None,
        )
    };
    let candidates = vec![
        item(
            "urgent-feedback",
            InboxItemKind::AsyncFeedback,
            SessionPriority::Urgent,
            900,
            None,
        ),
        item(
            "exited-question",
            InboxItemKind::BlockedQuestion,
            SessionPriority::Urgent,
            3_600,
            None,
        ),
        item(
            "boosted-turn",
            InboxItemKind::EndedTurn,
            SessionPriority::High,
            30,
            Some(exact_warm(240, 300, 100_000)),
        ),
        live,
    ];
    let ranked = rank(candidates, &SelectorConfig::default(), now());
    assert_eq!(ids(&ranked)[0], "live");
    assert_eq!(find(&ranked, "live").position, 1);
    assert!(
        find(&ranked, "live").explanation.starts_with("Running agent blocked on it · "),
        "{}",
        find(&ranked, "live").explanation
    );
    // The rest keep the order they had without it.
    assert_eq!(
        &ids(&ranked)[1..],
        ["exited-question", "urgent-feedback", "boosted-turn"]
    );
}
