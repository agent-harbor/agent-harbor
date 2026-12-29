// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dashboard inbox's chips, live countdown and order: the WebUI's wording
//! (`webui/shared/src/viewmodel/inbox-vm.ts`) for the same inputs.

use super::*;
use ah_rest_api_contract::{InboxItemKind, InboxSessionSummary, SessionStatus};

fn now() -> DateTime<Utc> {
    "2026-11-06T10:30:00Z".parse().expect("time")
}

fn warmth(
    state: CacheWarmthState,
    confidence: CacheWarmthConfidence,
    deadline_in_secs: Option<i64>,
) -> SessionCacheWarmth {
    SessionCacheWarmth {
        state,
        deadline: deadline_in_secs.map(|secs| now() + chrono::Duration::seconds(secs)),
        confidence,
        surface: None,
        ttl_secs: None,
        anchor: None,
        prefix_tokens: None,
        source: None,
    }
}

fn item(session: &str, position: u32, server: Option<&str>) -> InboxItem {
    InboxItem {
        id: format!("{session}@0"),
        kind: InboxItemKind::EndedTurn,
        session: Some(InboxSessionSummary {
            id: session.to_string(),
            title: None,
            host: None,
            agent: ah_domain_types::AgentSoftware::Claude,
            status: SessionStatus::Running,
            label: String::new(),
            handle: None,
        }),
        priority: SessionPriority::Normal,
        effective_priority: SessionPriority::Normal,
        boost: None,
        position,
        explanation: "Normal priority · waiting 2 hours".to_string(),
        entered_at: now(),
        question: None,
        cache_warmth: None,
        budget: None,
        server: server.map(str::to_string),
        server_origin: None,
        task_id: None,
        task_title: None,
        request_id: None,
        manager: None,
        manager_role: None,
        manager_composing: None,
        security: None,
        areq: None,
        command: None,
        call: None,
        note: None,
        last_message: None,
        manager_disposition: None,
        blocking_live: false,
        question_payload: None,
        rotation: None,
        tags: Vec::new(),
    }
}

fn label(chip: Option<WarmthChip>) -> Option<String> {
    chip.map(|chip| chip.label)
}

#[test]
fn test_priority_keys_and_chips() {
    assert_eq!(priority_for_key('1'), Some(SessionPriority::Urgent));
    assert_eq!(priority_for_key('2'), Some(SessionPriority::High));
    assert_eq!(priority_for_key('3'), Some(SessionPriority::Normal));
    assert_eq!(priority_for_key('4'), Some(SessionPriority::Low));
    assert_eq!(priority_for_key('5'), None);
    assert_eq!(priority_for_key('0'), None);
    assert_eq!(priority_chip(SessionPriority::Urgent), Some("Urgent"));
    assert_eq!(priority_chip(SessionPriority::High), Some("High"));
    assert_eq!(priority_chip(SessionPriority::Normal), None);
    assert_eq!(priority_chip(SessionPriority::Low), Some("Low"));
}

#[test]
fn test_countdown_formats() {
    let secs = chrono::Duration::seconds;
    assert_eq!(format_countdown(secs(0)), "0:00");
    assert_eq!(format_countdown(secs(-5)), "0:00");
    assert_eq!(format_countdown(secs(41)), "0:41");
    assert_eq!(format_countdown(secs(750)), "12:30");
    assert_eq!(format_countdown(secs(3600)), "1:00:00");
    assert_eq!(format_countdown(secs(4205)), "1:10:05");
    assert_eq!(format_minutes_left(secs(59)), "0m");
    assert_eq!(format_minutes_left(secs(750)), "12m");
    assert_eq!(format_minutes_left(secs(3599)), "59m");
    assert_eq!(format_minutes_left(secs(3900)), "1h05m");
    assert_eq!(format_minutes_left(secs(-60)), "0m");
}

/// Every state the WebUI's chip renders, compact (a card) and not (an item).
#[test]
fn test_warmth_chip_matches_the_webui() {
    use CacheWarmthConfidence::{Estimated, Exact, Learned};
    use CacheWarmthState::{Cold, Expiring, Neutral, Unknown, Warm};
    let chip = |state, confidence, deadline, compact| {
        label(warmth_chip(
            Some(&warmth(state, confidence, deadline)),
            now(),
            compact,
        ))
    };
    assert_eq!(
        chip(Warm, Exact, Some(750), true).as_deref(),
        Some("warm 12m")
    );
    assert_eq!(
        chip(Warm, Estimated, Some(750), false).as_deref(),
        Some("warm 12:30")
    );
    assert_eq!(
        chip(Warm, Learned, Some(750), true).as_deref(),
        Some("likely warm")
    );
    assert_eq!(
        chip(Warm, Exact, None, true).as_deref(),
        Some("likely warm")
    );
    assert_eq!(
        chip(Expiring, Exact, Some(41), true).as_deref(),
        Some("expiring")
    );
    assert_eq!(
        chip(Expiring, Exact, Some(41), false).as_deref(),
        Some("expiring 0:41")
    );
    assert_eq!(
        chip(Expiring, Learned, Some(41), false).as_deref(),
        Some("expiring")
    );
    assert_eq!(chip(Cold, Exact, None, true).as_deref(), Some("cold"));
    // Past the deadline the cache is cold, whatever the server said.
    assert_eq!(chip(Warm, Exact, Some(-1), true).as_deref(), Some("cold"));
    assert_eq!(
        chip(Expiring, Exact, Some(0), false).as_deref(),
        Some("cold")
    );
    // A learned deadline is no timer: never declared cold by the clock.
    assert_eq!(
        chip(Warm, Learned, Some(-1), true).as_deref(),
        Some("likely warm")
    );
    assert_eq!(chip(Neutral, Exact, None, true), None);
    assert_eq!(chip(Unknown, Exact, None, true), None);
    assert_eq!(label(warmth_chip(None, now(), true)), None);
    let tone = |state, deadline| {
        warmth_chip(Some(&warmth(state, Exact, deadline)), now(), true).map(|chip| chip.tone)
    };
    assert_eq!(tone(Warm, Some(750)), Some(WarmthTone::Warm));
    assert_eq!(tone(Expiring, Some(41)), Some(WarmthTone::Expiring));
    assert_eq!(tone(Warm, Some(-1)), Some(WarmthTone::Cold));
}

#[test]
fn test_live_explanation_counts_down() {
    let mut waiting = item("a", 1, None);
    waiting.explanation =
        "Normal priority, raised · cache warm, 4:40 left · stopped 2 minutes ago".to_string();
    waiting.cache_warmth = Some(warmth(
        CacheWarmthState::Warm,
        CacheWarmthConfidence::Exact,
        Some(200),
    ));
    assert_eq!(
        live_explanation(&waiting, now()),
        "Normal priority, raised · cache warm, 3:20 left · stopped 2 minutes ago"
    );
    // Past the deadline the countdown becomes "cache cold".
    assert_eq!(
        live_explanation(&waiting, now() + chrono::Duration::seconds(201)),
        "Normal priority, raised · cache cold · stopped 2 minutes ago"
    );
    // A learned estimate has no seconds to count down.
    waiting.cache_warmth = Some(warmth(
        CacheWarmthState::Warm,
        CacheWarmthConfidence::Learned,
        Some(200),
    ));
    assert_eq!(live_explanation(&waiting, now()), waiting.explanation);
    // Without a countdown in the line, or without a deadline, it stands.
    let mut cold = item("b", 2, None);
    cold.explanation = "Normal priority · cache cold".to_string();
    cold.cache_warmth = Some(warmth(
        CacheWarmthState::Cold,
        CacheWarmthConfidence::Exact,
        Some(-10),
    ));
    assert_eq!(
        live_explanation(&cold, now()),
        "Normal priority · cache cold"
    );
    let plain = item("c", 3, None);
    assert_eq!(live_explanation(&plain, now()), plain.explanation);
    // Something that only looks like a countdown is left alone.
    let mut odd = item("d", 4, None);
    odd.explanation = "High priority · cache warm, soon left".to_string();
    odd.cache_warmth = Some(warmth(
        CacheWarmthState::Warm,
        CacheWarmthConfidence::Exact,
        Some(60),
    ));
    assert_eq!(live_explanation(&odd, now()), odd.explanation);
}

/// The cards with an item lead in the items' order; the others keep theirs.
#[test]
fn test_inbox_order_is_stable_for_cards_without_items() {
    let mut indices = vec![0, 1, 2, 3, 4, 5];
    let positions = [None, Some(3), None, Some(1), Some(2), None];
    inbox_order(&mut indices, |idx| positions[idx]);
    assert_eq!(indices, [3, 4, 1, 0, 2, 5]);
    // A filtered subset keeps its own membership.
    let mut filtered = vec![5, 1, 0];
    inbox_order(&mut filtered, |idx| positions[idx]);
    assert_eq!(filtered, [1, 5, 0]);
}

/// A card matches the first of its sessions' items, and never an item
/// relayed from a connected server (a session of the same id there is not
/// this card's).
#[test]
fn test_item_for_reads_this_servers_items_only() {
    let start = Instant::now();
    let inbox = DashboardInbox::new(
        InboxResponse {
            // Out of order on purpose: the dashboard keeps the positions.
            items: vec![
                item("b", 2, None),
                item("x", 1, Some("hub")),
                item("a", 3, None),
            ],
            generated_at: now(),
            next_change_at: Some(now() + chrono::Duration::seconds(90)),
            degraded: Vec::new(),
            backfill: None,
            unknown: 0,
            cursor: None,
        },
        start,
    );
    let positions: Vec<u32> = inbox.items().iter().map(|item| item.position).collect();
    assert_eq!(positions, [1, 2, 3]);
    assert_eq!(inbox.item_for(&["x"]).map(|item| item.position), None);
    assert_eq!(
        inbox.item_for(&["a", "b"]).map(|item| item.position),
        Some(2)
    );
    assert!(inbox.item_for(&["z"]).is_none());
    // The server's clock runs from `generatedAt`, by the dashboard's clock.
    let later = start + Duration::from_secs(30);
    assert_eq!(
        inbox.server_now(later),
        now() + chrono::Duration::seconds(30)
    );
    assert_eq!(inbox.next_change_in(later), Some(Duration::from_secs(60)));
    assert_eq!(
        inbox.next_change_in(start + Duration::from_secs(120)),
        Some(Duration::ZERO)
    );
    let view = inbox.card_view(&["b"], start).expect("b waits");
    assert_eq!(view.position, 2);
    assert_eq!(view.priority, None, "normal shows no chip");
    assert_eq!(view.warmth, None);
    assert_eq!(view.explanation, "Normal priority · waiting 2 hours");
}
