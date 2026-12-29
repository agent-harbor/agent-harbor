// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for dashboard task ordering.
//!
//! Mocks: the inbox tests below go through the real REST client to a real
//! REST server, except that the viewing heartbeat test wraps that client in
//! `RecordingInbox`, which records each heartbeat it passes on: a heartbeat
//! changes nothing the dashboard reads back, so the record is how the test
//! sees when one was sent.

mod common;

use std::io::Write;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};

#[test]
fn newest_task_cards_render_first() {
    let (mut log, log_path) = common::create_test_log("dashboard_newest_first_ordering");
    let log_hint = common::format_log_hint(&log_path, &mut log);

    let mut vm = common::build_view_model();

    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Codex,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("GPT-5".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let older = TaskExecution {
        id: "task-old".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Running,
        timestamp: "2026-02-22T10:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let newer = TaskExecution {
        id: "task-new".to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![agent_choice],
        state: TaskState::Running,
        timestamp: "2026-02-22T11:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    vm.add_task_card_for_testing(older);
    vm.add_task_card_for_testing(newer);

    let first_id = vm
        .task_cards
        .first()
        .and_then(|card| card.lock().ok().map(|card| card.id.clone()))
        .unwrap_or_else(|| "<missing>".to_string());

    let _ = writeln!(log, "first_id={first_id}");

    assert_eq!(
        first_id, "task-new",
        "expected newest task to appear first (log: {log_hint})"
    );
}

// ---------------------------------------------------------------------------
// The server's inbox order on the dashboard (`specs/Inbox-Prioritization.md`
// § "TUI dashboard", milestone M7).
//
// Mocks: none in the view model test. The inbox and the priority change go
// through the real REST client to a real REST server over its own database
// (`ah_rest_server::test_harness::RestHarness`), whose sessions are parked by
// pushing the events a recorder reports through its session store. The
// golden test renders an inbox response written out by hand, because a
// golden needs fixed times and the view under test is the render.

mod support;

use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::SessionPriority;
use ah_rest_api_contract::{
    CacheWarmthConfidence, CacheWarmthState, InboxItem, InboxItemKind, InboxResponse,
    InboxSessionSummary, SessionCacheWarmth, SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use ah_tui::clock::ManualClock;
use ah_tui::theme::Theme;
use ah_tui::view_model::dashboard_inbox::InboxApi;
use ah_tui::view_model::{DashboardFocusState, Msg, ViewModel};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn card_task(id: &str, state: TaskState) -> TaskExecution {
    TaskExecution {
        id: id.to_string(),
        repository: "agent-harbor".to_string(),
        branch: "main".to_string(),
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("Claude Code".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        state,
        timestamp: "2026-11-06T10:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    }
}

/// The ids of the cards in the order the dashboard shows them.
fn shown_order(vm: &ViewModel) -> Vec<String> {
    vm.filtered_task_indices()
        .iter()
        .map(|idx| vm.task_cards[*idx].lock().expect("card").id.clone())
        .collect()
}

/// The index of the card `id` in `task_cards`.
fn card_index(vm: &ViewModel, id: &str) -> usize {
    vm.task_cards
        .iter()
        .position(|card| card.lock().expect("card").id == id)
        .expect("the card exists")
}

fn key(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)
}

fn server_config() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

/// A Claude Code session on `server` at `priority`; parked `ago_ms` ago
/// unless `None`.
async fn session(server: &RestHarness, priority: SessionPriority, ago_ms: Option<u64>) -> String {
    let mut request = RestHarness::sample_task_request();
    request.agents[0].agent.software = AgentSoftware::Claude;
    request.priority = Some(priority);
    let session_id = server
        .session_store
        .create_session(&request)
        .await
        .expect("create session")
        .into_iter()
        .next()
        .expect("one session");
    if let Some(ago_ms) = ago_ms {
        let now = u64::try_from(chrono::Utc::now().timestamp_millis()).expect("time");
        server
            .session_store
            .add_session_event(
                &session_id,
                SessionEvent::session_awaiting_input("stop-hook", now - ago_ms),
            )
            .await
            .expect("park the session");
    }
    session_id
}

/// Deliver the view model's own messages to it, ticking, until one matching
/// `until` has been delivered.
async fn deliver_until(
    vm: &mut ViewModel,
    rx: &crossbeam_channel::Receiver<Msg>,
    log: &mut std::fs::File,
    until: impl Fn(&Msg) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        vm.update(Msg::Tick).expect("tick");
        while let Ok(msg) = rx.try_recv() {
            let done = until(&msg);
            let _ = writeln!(log, "delivered: {msg:?}");
            vm.update(msg).expect("deliver");
            if done {
                return;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the awaited message did not arrive"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Given the server's inbox, the waiting sessions' cards lead in its order,
/// each with the server's explanation and its priority chip, and the other
/// cards follow in their own order. A priority key sends the PATCH: the
/// server's order changes and the dashboard follows it. Next focuses the top
/// item other than the focused card's; Prev returns.
///
/// @tag inbox-prioritization
/// @tag tui
/// @spec specs/Inbox-Prioritization.md#tui-dashboard
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_dashboard_view_model_uses_server_inbox_order() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_view_model_uses_server_inbox_order");
    let server =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), server_config()).await;
    // Parked 90 s ago: two reads seconds apart give the same "stopped 1
    // minute ago", so the explanations compared below agree.
    let urgent = session(&server, SessionPriority::Urgent, Some(90_000)).await;
    let old = session(&server, SessionPriority::Normal, Some(7_200_000)).await;
    let new = session(&server, SessionPriority::Normal, Some(3_600_000)).await;
    let working = session(&server, SessionPriority::Normal, None).await;

    let (mut vm, rx) = common::build_view_model_with_ui_channel();
    // Newest first is the dashboard's own order: working, new, old, urgent.
    vm.add_task_card_for_testing(card_task(&urgent, TaskState::Paused));
    vm.add_task_card_for_testing(card_task(&old, TaskState::Paused));
    vm.add_task_card_for_testing(card_task(&new, TaskState::Paused));
    vm.add_task_card_for_testing(card_task(&working, TaskState::Running));
    assert_eq!(
        shown_order(&vm),
        [
            working.as_str(),
            new.as_str(),
            old.as_str(),
            urgent.as_str()
        ]
    );

    let client =
        ah_rest_client::RestClient::from_url(&server.rest_url, Default::default()).expect("client");
    vm.set_inbox_source(Arc::new(client.clone()));
    deliver_until(&mut vm, &rx, &mut log, |msg| {
        matches!(msg, Msg::InboxLoaded(_))
    })
    .await;

    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        shown_order(&vm),
        [
            urgent.as_str(),
            old.as_str(),
            new.as_str(),
            working.as_str()
        ],
        "the waiting cards lead in the server's order (log: {log_hint})"
    );
    let served = client.get_inbox().await.expect("the server's inbox");
    for item in &served.items {
        let card = vm.task_cards
            [card_index(&vm, &item.session.as_ref().expect("a session item").id)]
        .lock()
        .expect("card")
        .clone();
        let view = vm.card_inbox_view(&card).expect("a waiting card shows its item");
        assert_eq!(
            view.explanation, item.explanation,
            "the server's explanation"
        );
        assert_eq!(view.position, item.position);
    }
    let working_card = vm.task_cards[card_index(&vm, &working)].lock().expect("card").clone();
    assert!(
        vm.card_inbox_view(&working_card).is_none(),
        "a working card has no item"
    );
    let urgent_card = vm.task_cards[card_index(&vm, &urgent)].lock().expect("card").clone();
    assert_eq!(
        vm.card_inbox_view(&urgent_card).and_then(|view| view.priority),
        Some(SessionPriority::Urgent)
    );

    // `2` on the newer normal session raises it to high: the PATCH reaches
    // the server and the dashboard takes the server's new order.
    vm.change_focus(DashboardFocusState::ExistingTask(card_index(&vm, &new)));
    assert!(
        vm.handle_key_event(key('2')),
        "a priority key is handled on a card"
    );
    deliver_until(&mut vm, &rx, &mut log, |msg| {
        matches!(msg, Msg::SessionPriorityChanged { .. })
    })
    .await;
    deliver_until(&mut vm, &rx, &mut log, |msg| {
        matches!(msg, Msg::InboxLoaded(_))
    })
    .await;
    let served = client.get_inbox().await.expect("the server's inbox");
    let new_item = served
        .items
        .iter()
        .find(|item| item.session.as_ref().expect("a session item").id == new)
        .expect("still waits");
    assert_eq!(
        new_item.priority,
        SessionPriority::High,
        "the server has the new level"
    );
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        shown_order(&vm),
        [
            urgent.as_str(),
            new.as_str(),
            old.as_str(),
            working.as_str()
        ],
        "the dashboard follows the server's new order (log: {log_hint})"
    );

    // Next from the top item goes to the next one; Prev comes back.
    vm.change_focus(DashboardFocusState::ExistingTask(card_index(&vm, &urgent)));
    assert!(vm.handle_key_event(key(']')));
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(card_index(&vm, &new))
    );
    assert!(vm.handle_key_event(key('[')));
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(card_index(&vm, &urgent))
    );

    server.shutdown();
}

fn warmth(
    state: CacheWarmthState,
    deadline_in_secs: Option<i64>,
    now: chrono::DateTime<chrono::Utc>,
) -> SessionCacheWarmth {
    SessionCacheWarmth {
        state,
        deadline: deadline_in_secs.map(|secs| now + chrono::Duration::seconds(secs)),
        confidence: CacheWarmthConfidence::Exact,
        surface: Some("claude-code-subscription".to_string()),
        ttl_secs: Some(3600),
        anchor: None,
        prefix_tokens: None,
        source: None,
    }
}

fn item(
    id: &str,
    position: u32,
    priority: SessionPriority,
    explanation: &str,
    cache_warmth: Option<SessionCacheWarmth>,
    now: chrono::DateTime<chrono::Utc>,
) -> InboxItem {
    InboxItem {
        id: format!("{id}@0"),
        kind: InboxItemKind::EndedTurn,
        session: Some(InboxSessionSummary {
            id: id.to_string(),
            title: None,
            host: None,
            agent: AgentSoftware::Claude,
            status: SessionStatus::Running,
            label: String::new(),
            handle: None,
        }),
        priority,
        effective_priority: priority,
        boost: None,
        position,
        explanation: explanation.to_string(),
        entered_at: now - chrono::Duration::minutes(10),
        question: None,
        cache_warmth,
        budget: None,
        server: None,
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

/// A golden of the dashboard with waiting sessions in the server's order:
/// priority chips (none for normal), warmth indicators (warm with minutes
/// left, expiring, cold, none for a request-billed plan) and the live
/// explanation lines, ahead of a working session's card.
///
/// @tag inbox-prioritization
/// @tag tui
/// @spec specs/Inbox-Prioritization.md#tui-dashboard
#[test]
fn test_dashboard_inbox_order_golden() {
    let (mut log, log_path) = common::create_test_log("dashboard_inbox_order_golden");
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_suffix("");
    settings.set_snapshot_path("dashboard_ordering_tests");
    settings.bind(|| {
        let theme = Theme::default();
        let mut vm = common::build_view_model();
        vm.set_inbox_clock(Arc::new(ManualClock::new()));
        for (id, state) in [
            ("s-low", TaskState::Paused),
            ("s-cold", TaskState::Paused),
            ("s-urgent", TaskState::Paused),
            ("s-high", TaskState::Paused),
            ("s-working", TaskState::Running),
        ] {
            vm.add_task_card_for_testing(card_task(id, state));
        }
        for card in &vm.task_cards {
            let mut card = card.lock().expect("card");
            card.title = card.id.clone();
            card.metadata.timestamp = "10:00".to_string();
        }

        let now = "2026-11-06T10:30:00Z".parse::<chrono::DateTime<chrono::Utc>>().expect("time");
        vm.apply_inbox(InboxResponse {
            items: vec![
                item(
                    "s-urgent",
                    1,
                    SessionPriority::Urgent,
                    "Urgent priority · cache likely to expire before you finish",
                    Some(warmth(CacheWarmthState::Expiring, Some(41), now)),
                    now,
                ),
                item(
                    "s-high",
                    2,
                    SessionPriority::High,
                    "High priority · cache warm, 12:30 left",
                    Some(warmth(CacheWarmthState::Warm, Some(750), now)),
                    now,
                ),
                item(
                    "s-cold",
                    3,
                    SessionPriority::Normal,
                    "Normal priority · cache cold",
                    Some(warmth(CacheWarmthState::Cold, None, now)),
                    now,
                ),
                item(
                    "s-low",
                    4,
                    SessionPriority::Low,
                    "Low priority · request-billed plan, timing does not matter",
                    Some(warmth(CacheWarmthState::Neutral, None, now)),
                    now,
                ),
            ],
            generated_at: now,
            next_change_at: None,
            degraded: Vec::new(),
            backfill: None,
            unknown: 0,
            cursor: None,
        });
        vm.change_focus(DashboardFocusState::ExistingTask(card_index(
            &vm, "s-urgent",
        )));

        let buffer = support::dashboard_render::render_dashboard_buffer(&mut vm, 120, 30, &theme);
        let ascii = support::dashboard_render::framed_ascii(&buffer);
        let _ = writeln!(log, "{ascii}");
        let log_hint = common::format_log_hint(&log_path, &mut log);
        let result = std::panic::catch_unwind(|| insta::assert_snapshot!(ascii));
        if result.is_err() {
            panic!("dashboard inbox snapshot mismatch (log: {log_hint})");
        }
    });
}

/// An inbox of `(session, priority, explanation, warmth)` in that order,
/// computed at `now`.
fn inbox_of(
    items: &[(&str, SessionPriority, &str, Option<SessionCacheWarmth>)],
    now: chrono::DateTime<chrono::Utc>,
) -> InboxResponse {
    InboxResponse {
        items: items
            .iter()
            .enumerate()
            .map(|(idx, (id, priority, explanation, warmth))| {
                item(
                    id,
                    idx as u32 + 1,
                    *priority,
                    explanation,
                    warmth.clone(),
                    now,
                )
            })
            .collect(),
        generated_at: now,
        next_change_at: None,
        degraded: Vec::new(),
        backfill: None,
        unknown: 0,
        cursor: None,
    }
}

/// Next goes to the top of the order excluding the focused card, so an item
/// already visited is offered again when it is on top (§ "Stability"), not
/// the next card along; it skips a card the search hides.
///
/// @tag inbox-prioritization
/// @tag tui
/// @spec specs/Inbox-Prioritization.md#tui-dashboard
#[test]
fn test_dashboard_inbox_next_offers_the_top_item_again() {
    let (mut log, log_path) =
        common::create_test_log("dashboard_inbox_next_offers_the_top_item_again");
    let mut vm = common::build_view_model();
    for id in ["c", "b", "a"] {
        vm.add_task_card_for_testing(card_task(id, TaskState::Paused));
    }
    let now = chrono::Utc::now();
    let normal = |id| {
        (
            id,
            SessionPriority::Normal,
            "Normal priority · waiting 2 hours",
            None,
        )
    };
    vm.apply_inbox(inbox_of(&[normal("a"), normal("b"), normal("c")], now));
    vm.change_focus(DashboardFocusState::ExistingTask(card_index(&vm, "a")));
    assert!(vm.handle_key_event(key(']')));
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(card_index(&vm, "b"))
    );
    // From b, the top excluding b is a again: visited, and offered again.
    assert!(vm.handle_key_event(key(']')));
    let _ = writeln!(log, "focus after the second Next: {:?}", vm.focus_element);
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(card_index(&vm, "a")),
        "Next offers the top item again (log: {log_hint})"
    );
    // Prev walks back through the cards Next left: b, then a.
    assert!(vm.handle_key_event(key('[')));
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(card_index(&vm, "b"))
    );
    assert!(vm.handle_key_event(key('[')));
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(card_index(&vm, "a"))
    );

    // A card the search hides is not offered: with only c shown, Next from
    // nothing focused goes to c even though a and b are above it.
    for card in &vm.task_cards {
        let mut card = card.lock().expect("card");
        card.title = format!("task {}", card.id);
    }
    vm.task_search_query = "task c".to_string();
    vm.refresh_task_cards();
    assert_eq!(shown_order(&vm), ["c"]);
    vm.change_focus(DashboardFocusState::FilterBarLine);
    assert!(vm.handle_key_event(key(']')));
    assert_eq!(
        vm.focus_element,
        DashboardFocusState::ExistingTask(card_index(&vm, "c"))
    );
}

/// On an idle dashboard the countdowns still move: a tick a second later asks
/// for a redraw and the card's explanation counts down from `generatedAt`.
///
/// @tag inbox-prioritization
/// @tag tui
/// @spec specs/Inbox-Prioritization.md#tui-dashboard
#[test]
fn test_dashboard_inbox_countdown_stays_live() {
    let (mut log, log_path) = common::create_test_log("dashboard_inbox_countdown_stays_live");
    let mut vm = common::build_view_model();
    let clock = Arc::new(ManualClock::new());
    vm.set_inbox_clock(clock.clone());
    vm.add_task_card_for_testing(card_task("warm", TaskState::Paused));
    let now = chrono::Utc::now();
    vm.apply_inbox(inbox_of(
        &[(
            "warm",
            SessionPriority::High,
            "High priority · cache warm, 12:30 left",
            Some(warmth(CacheWarmthState::Warm, Some(750), now)),
        )],
        now,
    ));
    vm.update(Msg::Tick).expect("tick");
    vm.needs_redraw = false;
    vm.update(Msg::Tick).expect("tick");
    assert!(!vm.needs_redraw, "nothing moved within the same second");

    clock.advance(Duration::from_secs(1));
    vm.update(Msg::Tick).expect("tick");
    let card = vm.task_cards[0].lock().expect("card").clone();
    let view = vm.card_inbox_view(&card).expect("the card waits");
    let _ = writeln!(log, "after one second: {view:?}");
    let log_hint = common::format_log_hint(&log_path, &mut log);
    assert!(
        vm.needs_redraw,
        "a second later the card is redrawn (log: {log_hint})"
    );
    assert_eq!(view.explanation, "High priority · cache warm, 12:29 left");
    assert_eq!(
        view.warmth.map(|chip| chip.label).as_deref(),
        Some("warm 12m")
    );
}

/// The inbox keys are characters like any other while the draft's text
/// field has focus: `2`, `]` and `[` are typed, not taken.
///
/// @tag inbox-prioritization
/// @tag tui
/// @spec specs/Inbox-Prioritization.md#tui-dashboard
#[test]
fn test_dashboard_inbox_keys_type_into_the_draft() {
    let mut vm = common::build_view_model();
    vm.add_task_card_for_testing(card_task("a", TaskState::Paused));
    vm.apply_inbox(inbox_of(
        &[(
            "a",
            SessionPriority::Normal,
            "Normal priority · waiting 2 hours",
            None,
        )],
        chrono::Utc::now(),
    ));
    vm.change_focus(DashboardFocusState::DraftTask(0));
    for ch in ['2', ']', '['] {
        vm.handle_key_event(key(ch));
    }
    assert_eq!(vm.focus_element, DashboardFocusState::DraftTask(0));
    assert_eq!(vm.draft_cards[0].description.lines().join("\n"), "2][");
}

/// The dashboard's [`InboxApi`] over the
/// real REST client, recording each viewing heartbeat it sends and how the
/// server answered it. The heartbeat changes nothing the dashboard reads
/// back, so the test needs this record to see when it was sent; every call
/// still goes to the real server.
struct RecordingInbox {
    client: ah_rest_client::RestClient,
    viewing: std::sync::Mutex<Vec<(String, Result<(), String>)>>,
}

impl RecordingInbox {
    fn sent(&self) -> Vec<(String, Result<(), String>)> {
        self.viewing.lock().expect("record").clone()
    }
}

#[async_trait::async_trait]
impl InboxApi for RecordingInbox {
    async fn inbox(&self) -> Result<InboxResponse, String> {
        self.client.inbox().await
    }

    async fn set_priority(
        &self,
        session_id: &str,
        priority: SessionPriority,
    ) -> Result<(), String> {
        self.client.set_priority(session_id, priority).await
    }

    async fn viewing(&self, session_id: &str) -> Result<(), String> {
        let result = self.client.viewing(session_id).await;
        self.viewing
            .lock()
            .expect("record")
            .push((session_id.to_string(), result.clone()));
        Ok(())
    }
}

/// Tick the view model, delivering its own messages, until `recorder` has
/// recorded `count` heartbeats; then a moment more, to see no extra one.
async fn tick_until_sent(
    vm: &mut ViewModel,
    rx: &crossbeam_channel::Receiver<Msg>,
    recorder: &RecordingInbox,
    count: usize,
) -> Vec<(String, Result<(), String>)> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while recorder.sent().len() < count {
        assert!(
            std::time::Instant::now() < deadline,
            "{count} heartbeats were not sent: {:?}",
            recorder.sent()
        );
        vm.update(Msg::Tick).expect("tick");
        while let Ok(msg) = rx.try_recv() {
            vm.update(msg).expect("deliver");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for _ in 0..10 {
        vm.update(Msg::Tick).expect("tick");
        while let Ok(msg) = rx.try_recv() {
            vm.update(msg).expect("deliver");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    recorder.sent()
}

/// The dashboard's focused card sends its item's viewing heartbeat
/// (`specs/Manager-Agent.md` § The evaluation scheduler, "What holds an
/// item: viewer heartbeats"): at once when a waiting card is focused, again
/// every 20 s while it stays focused, at once for another waiting card
/// focused instead, and none while the focused card has no item or no card
/// is focused, and none while a full-screen page covers the dashboard. The
/// real server answers each one.
///
/// @tag inbox-prioritization
/// @tag tui
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
/// @spec specs/REST-Service/API.md#viewing-heartbeat
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_dashboard_focused_card_sends_the_viewing_heartbeat() {
    let (mut log, _log_path) =
        common::create_test_log("dashboard_focused_card_sends_the_viewing_heartbeat");
    let server =
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), server_config()).await;
    let first = session(&server, SessionPriority::Normal, Some(600_000)).await;
    let second = session(&server, SessionPriority::Normal, Some(300_000)).await;
    let working = session(&server, SessionPriority::Normal, None).await;

    let (mut vm, rx) = common::build_view_model_with_ui_channel();
    let clock = Arc::new(ManualClock::new());
    vm.set_inbox_clock(clock.clone());
    vm.add_task_card_for_testing(card_task(&first, TaskState::Paused));
    vm.add_task_card_for_testing(card_task(&second, TaskState::Paused));
    vm.add_task_card_for_testing(card_task(&working, TaskState::Running));
    // Nothing is focused yet: the draft card is.
    vm.change_focus(DashboardFocusState::DraftTask(0));
    let recorder = Arc::new(RecordingInbox {
        client: ah_rest_client::RestClient::from_url(&server.rest_url, Default::default())
            .expect("client"),
        viewing: std::sync::Mutex::new(Vec::new()),
    });
    vm.set_inbox_source(recorder.clone());
    deliver_until(&mut vm, &rx, &mut log, |msg| {
        matches!(msg, Msg::InboxLoaded(_))
    })
    .await;
    assert!(
        tick_until_sent(&mut vm, &rx, &recorder, 0).await.is_empty(),
        "no card focused, no heartbeat"
    );

    vm.change_focus(DashboardFocusState::ExistingTask(card_index(&vm, &first)));
    let sent = tick_until_sent(&mut vm, &rx, &recorder, 1).await;
    assert_eq!(
        sent,
        [(first.clone(), Ok(()))],
        "one at once, answered by the server"
    );

    clock.advance(Duration::from_secs(19));
    assert_eq!(
        tick_until_sent(&mut vm, &rx, &recorder, 1).await.len(),
        1,
        "none before 20 s"
    );
    clock.advance(Duration::from_secs(1));
    let sent = tick_until_sent(&mut vm, &rx, &recorder, 2).await;
    assert_eq!(sent.len(), 2, "one every 20 s: {sent:?}");
    assert_eq!(sent[1], (first.clone(), Ok(())));

    vm.change_focus(DashboardFocusState::ExistingTask(card_index(&vm, &second)));
    let sent = tick_until_sent(&mut vm, &rx, &recorder, 3).await;
    assert_eq!(
        sent.len(),
        3,
        "one at once for the newly focused item: {sent:?}"
    );
    assert_eq!(sent[2], (second.clone(), Ok(())));

    // A full-screen page over the dashboard hides the focused card: none
    // while it is open, one at once when it closes.
    vm.open_analytics(ah_tui::view_model::AnalyticsViewModel::from_rollup(
        &ah_analytics::AnalyticsStore::new(),
        None,
        None,
        Default::default(),
    ));
    clock.advance(Duration::from_secs(60));
    assert_eq!(
        tick_until_sent(&mut vm, &rx, &recorder, 3).await.len(),
        3,
        "none while the dashboard is not on screen"
    );
    vm.close_analytics();
    let sent = tick_until_sent(&mut vm, &rx, &recorder, 4).await;
    assert_eq!(sent.len(), 4, "one at once when it is back: {sent:?}");
    assert_eq!(sent[3], (second.clone(), Ok(())));

    vm.change_focus(DashboardFocusState::ExistingTask(card_index(&vm, &working)));
    clock.advance(Duration::from_secs(60));
    assert_eq!(
        tick_until_sent(&mut vm, &rx, &recorder, 4).await.len(),
        4,
        "a card with no item sends none"
    );

    server.shutdown();
}
