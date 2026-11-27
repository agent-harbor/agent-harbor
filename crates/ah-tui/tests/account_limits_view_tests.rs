// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah tui` limits page's model, projection, keys and dashboard plumbing
//! (milestones AL35 and AL43; `specs/Account-Limits-Dashboard.md`
//! § "TUI limits page").
//!
//! AL35's view module read the REST list into its own rows (a percentage per
//! meter, the AL16 sync line as the source note). AL43 replaced it with the
//! WebUI's dense table on the hub view (no percentage in a row, AL44; the
//! view line of the `view` object), so these tests, AL35's in intent, check
//! the AL43 forms:
//!
//! * the row reads the account-wide 5-hour and weekly windows as bars, and the
//!   others appear in the row detail;
//! * a window the provider stated without a used share stays unknown (`?`, an
//!   empty bar), never 0 % (AL-AREQ9, MiniMax);
//! * an account the provider publishes no limits for says so (Data: "no limit
//!   source", the detail's sentence) instead of showing a reading;
//! * the header's view line says where the rows come from, for every origin,
//!   and no local copy is worded like the hub's view;
//! * the page applies the stream's events in place, re-reads the list for an
//!   unknown account and the named accounts for a `device_status_updated`;
//! * a source that cannot be read is reported, not drawn as "no accounts";
//! * an account with no 5-hour limit (milestone AL48) draws `no 5h cap` in
//!   the 5h column, never its superseded window; its detail names the absent
//!   limit and its evidence; the stream carries the state and the plan;
//! * the keys: `keys:open-account-limits` (F7) opens the page from the
//!   dashboard, `keys:dismiss-overlay` closes it, `s` cycles the WebUI's
//!   orders and the choice is kept for the next opening.
//!
//! # Mocks
//!
//! `MockAccountLimitsApi` and `ScenarioAccountLimitsApi` stand in for the hub
//! (`specs/TUI-Testing-Architecture.md` § Scenario-Driven Mocking): these
//! tests exercise the page's own logic and plumbing; the hub data path runs
//! against real processes in `tests/account_limits_page_hub.rs`. Invented
//! accounts only.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use ah_account_limits_hub::dense::DenseOrder;
use ah_rest_api_contract::{
    AccountAvailability, AccountLimitWindow, AccountLimitWindowUpdated, AccountLimits,
    AccountLimitsDeviceStatusUpdated, AccountLimitsList, AccountLimitsView,
};
use ah_tui::account_limits::model::{AccountLimitsPageModel, PageMsg};
use ah_tui::account_limits::page::{AccountLimitsPage, AccountLimitsSource, PageClock};
use ah_tui::account_limits::prefs::{MemoryOrder, OrderPreference};
use ah_tui::account_limits::stubs::{MockAccountLimitsApi, Scenario, ScenarioAccountLimitsApi};
use ah_tui::account_limits::view_model::{BarView, ClockZone, project, view_line};
use ah_tui::account_limits::{AccountLimitsApi, FeedEvent};
use ah_tui::view_model::Msg;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

const NOW_MS: i64 = 1_800_000_000_000;
const MINUTE_MS: i64 = 60_000;
const UTC: ClockZone = ClockZone::Fixed(match chrono::FixedOffset::east_opt(0) {
    Some(zone) => zone,
    None => panic!("UTC"),
});

fn window(kind: &str, scope: &str, used_percent: Option<f64>, status: &str) -> AccountLimitWindow {
    AccountLimitWindow {
        window_kind: kind.to_string(),
        scope: scope.to_string(),
        label: None,
        used_percent,
        used: Some(40.0),
        limit_value: Some(100.0),
        unit: Some("messages".to_string()),
        status: status.to_string(),
        reset_at_ms: Some(NOW_MS + 30 * MINUTE_MS),
        window_seconds: Some(18_000),
        observed_at_ms: NOW_MS - MINUTE_MS,
        freshness: "fresh".to_string(),
        source: "provider_api".to_string(),
        source_detail: None,
        device_id: "device-al35-fixture".to_string(),
    }
}

fn account(
    account_id: &str,
    provider: &str,
    windows: Vec<AccountLimitWindow>,
    no_limit_source: bool,
) -> AccountLimits {
    let (agent, name) = account_id.split_once(':').expect("an id");
    AccountLimits {
        account_id: account_id.to_string(),
        agent: agent.to_string(),
        name: name.to_string(),
        limit_provider: provider.to_string(),
        plan_tier: None,
        signed_in: "signed_in".to_string(),
        availability: AccountAvailability {
            state: "now".to_string(),
            available_at_ms: None,
            reason: None,
            stale: false,
        },
        windows,
        credentials: Vec::new(),
        collectors: Vec::new(),
        no_limit_source,
        subscription: None,
        credential_summary: None,
        refreshing: None,
        last_refresh: None,
        last_fallback: None,
        reset_credits: None,
        pacing: None,
        limit_eta: None,
        runway: None,
        five_hour_limit: None,
        plan: None,
        created_at_ms: None,
        vault_credentials: Vec::new(),
        view: None,
        latest_binding: None,
    }
}

fn hub(now: i64) -> AccountLimitsView {
    AccountLimitsView {
        origin: "hub".to_string(),
        hub: Some("hub-al35".to_string()),
        as_of_ms: Some(now),
        hub_unreachable_since_ms: None,
        reason: None,
        scope: None,
    }
}

/// Claude with both account-wide windows and two per-model ones; MiniMax
/// stating a total but no share; a Kimi Code membership with no source.
fn list() -> AccountLimitsList {
    AccountLimitsList {
        now_ms: NOW_MS,
        accounts: vec![
            account(
                "claude:work",
                "anthropic",
                vec![
                    window("rolling_5h", "", Some(40.0), "ok"),
                    window("weekly", "", Some(86.0), "warning"),
                    window("rolling_5h", "opus", Some(91.0), "warning"),
                    window("weekly", "opus", Some(12.0), "ok"),
                ],
                false,
            ),
            account(
                "opencode:mm",
                "minimax",
                // AL29: the total and the reset are known, the share is not.
                vec![window("rolling_5h", "", None, "unknown")],
                false,
            ),
            account("opencode:kimi", "kimi-code", Vec::new(), true),
        ],
        sync_status: None,
        view: Some(hub(NOW_MS)),
    }
}

fn model_of(list: AccountLimitsList) -> AccountLimitsPageModel {
    let mut model = AccountLimitsPageModel::new(DenseOrder::Alphabetical);
    assert!(model.apply(PageMsg::Snapshot(list), NOW_MS));
    model
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

#[test]
fn the_row_reads_the_account_wide_windows_and_the_detail_the_rest() {
    let mut model = model_of(list());
    let view = project(&model, NOW_MS, UTC);
    let claude = view.rows.iter().find(|row| row.account_id == "claude:work").expect("claude");
    assert_eq!(claude.provider_plan, "anthropic");
    let BarView::Bar { fill, word, .. } = &claude.five_hour else {
        panic!("a 5h bar: {:?}", claude.five_hour);
    };
    assert!((fill.expect("a share") - 0.4).abs() < 1e-9);
    // 40 % of a five-hour window that resets in 30 min: far under the marker.
    assert_eq!(*word, Some("under"));
    assert!(
        matches!(&claude.weekly, BarView::Bar { fill: Some(fill), .. } if (*fill - 0.86).abs() < 1e-9)
    );
    assert_eq!(claude.resets_in.0, "5h 30m");

    // The per-model windows are in the detail, with their numbers.
    let index = view
        .rows
        .iter()
        .position(|row| row.account_id == "claude:work")
        .expect("listed");
    for _ in 0..index {
        model.move_selection(1, NOW_MS);
    }
    model.toggle_detail(NOW_MS);
    let detail = project(&model, NOW_MS, UTC).detail.expect("open").1;
    let text: Vec<&str> = detail.iter().map(|line| line.text.as_str()).collect();
    assert!(
        text.iter().any(|line| line.starts_with("rolling 5h opus: 91% used")),
        "{text:#?}"
    );
    assert!(
        text.iter().any(|line| line.starts_with("weekly opus: 12% used")),
        "{text:#?}"
    );
    assert!(
        text.iter().any(|line| line.contains("40 / 100 messages")),
        "{text:#?}"
    );
}

/// AL-AREQ9: MiniMax states its total and reset but not how much is spent.
/// The bar keeps that unknown; reporting 0 % would be a reading nobody made.
#[test]
fn a_window_without_a_stated_share_stays_unknown() {
    let view = project(&model_of(list()), NOW_MS, UTC);
    let minimax = view.rows.iter().find(|row| row.account_id == "opencode:mm").expect("mm");
    match &minimax.five_hour {
        BarView::Bar { fill, word, .. } => {
            assert_eq!(*fill, None, "no fill, not an empty one");
            assert_eq!(*word, Some("?"));
        }
        other => panic!("a bar with no share: {other:?}"),
    }
    assert_eq!(minimax.weekly, BarView::Absent);
}

/// An account whose provider publishes nothing says so; one with a source
/// but nothing read yet is a different state.
#[test]
fn an_account_with_no_limit_source_says_why_instead_of_showing_a_reading() {
    let view = project(&model_of(list()), NOW_MS, UTC);
    let kimi = view.rows.iter().find(|row| row.account_id == "opencode:kimi").expect("kimi");
    assert_eq!(kimi.data, "no limit source");
    assert_eq!(kimi.five_hour, BarView::Absent);

    let mut fresh = list();
    fresh.accounts[2].no_limit_source = false;
    let view = project(&model_of(fresh), NOW_MS, UTC);
    let kimi = view.rows.iter().find(|row| row.account_id == "opencode:kimi").expect("kimi");
    assert_eq!(kimi.data, "no data yet");
    assert_eq!(kimi.five_hour, BarView::NoData);
}

/// The view line of every origin; no local copy is worded like the hub's.
#[test]
fn the_view_line_says_where_the_rows_come_from() {
    let line = |view: AccountLimitsView, live| view_line(Some(&view), true, live, NOW_MS, UTC);
    assert_eq!(
        line(hub(NOW_MS), true).text,
        "Fleet view from hub hub-al35 · live"
    );
    assert!(!line(hub(NOW_MS), true).warning);
    assert_eq!(
        line(hub(NOW_MS), false).text,
        "Fleet view from hub hub-al35 · connecting"
    );
    let local_only = AccountLimitsView {
        origin: "local_only".to_string(),
        hub: None,
        as_of_ms: None,
        hub_unreachable_since_ms: None,
        reason: Some("not_configured".to_string()),
        scope: Some("fleet".to_string()),
    };
    assert_eq!(
        line(local_only.clone(), true).text,
        "This device's data only (no hub configured)"
    );
    assert!(!line(local_only, true).warning);

    // 1_800_000_000_000 is 2027-01-15 08:00 UTC.
    for (reason, scope, words) in [
        (
            "unreachable",
            "fleet",
            "Hub hub-al35 unreachable since 07:30; showing this device's local copy as of 07:00",
        ),
        (
            "timeout",
            "fleet",
            "Hub hub-al35 not answering since 07:30; showing this device's local copy as of 07:00",
        ),
        (
            "refused",
            "own_device",
            "Hub hub-al35 refused this device's credential since 07:30; showing this device's own readings only (the fleet copy, as of 07:00, is too old to show). Check its [servers.hub-al35] entry, or run ah login --server hub-al35",
        ),
        // AL49: a hub named by several addresses.
        (
            "all_addresses_unreachable",
            "fleet",
            "Hub hub-al35 unreachable at every address since 07:30; showing this device's local copy as of 07:00",
        ),
        (
            "all_addresses_timeout",
            "fleet",
            "Hub hub-al35 not answering at any address since 07:30; showing this device's local copy as of 07:00",
        ),
        (
            "a later reason",
            "fleet",
            "Hub hub-al35 could not be read since 07:30; showing this device's local copy as of 07:00",
        ),
    ] {
        let fallback = AccountLimitsView {
            origin: "local_fallback".to_string(),
            hub: Some("hub-al35".to_string()),
            as_of_ms: Some(NOW_MS - 60 * MINUTE_MS),
            hub_unreachable_since_ms: Some(NOW_MS - 30 * MINUTE_MS),
            reason: Some(reason.to_string()),
            scope: Some(scope.to_string()),
        };
        let line = line(fallback, true);
        assert_eq!(line.text, words);
        assert!(line.warning, "{reason}: the warning style");
        assert!(!line.text.contains("Fleet view from hub"));
    }
    let local = AccountLimitsView {
        origin: "local".to_string(),
        hub: Some("hub-al35".to_string()),
        as_of_ms: Some(NOW_MS - 60 * MINUTE_MS),
        hub_unreachable_since_ms: None,
        reason: Some("forced_local".to_string()),
        scope: Some("fleet".to_string()),
    };
    let local = line(local, true);
    assert_eq!(
        local.text,
        "Showing this device's local copy as of 07:00, as asked; not hub hub-al35's fleet view"
    );
    assert!(local.warning);
    // A list without a view (a source that predates AL40) is a local copy.
    let unmarked = view_line(None, true, true, NOW_MS, UTC);
    assert!(unmarked.warning && !unmarked.text.contains("Fleet view"));
}

/// Events apply in place; an unknown account is not applied (the page
/// re-reads the list); a device status takes the re-read collectors.
#[test]
fn the_stream_is_applied_in_place() {
    let mut model = model_of(list());
    let mut update = window("rolling_5h", "", Some(97.0), "limited");
    update.device_id = "device-al43-other".to_string();
    let event = AccountLimitWindowUpdated {
        account_id: "claude:work".to_string(),
        availability: AccountAvailability {
            state: "at".to_string(),
            available_at_ms: Some(NOW_MS + 30 * MINUTE_MS),
            reason: None,
            stale: false,
        },
        window: update,
        five_hour_limit: None,
        now_ms: NOW_MS,
    };
    assert!(model.apply(PageMsg::WindowUpdated(event.clone()), NOW_MS));
    let view = project(&model, NOW_MS, UTC);
    let claude = view.rows.iter().find(|row| row.account_id == "claude:work").expect("claude");
    assert!(
        matches!(
            &claude.five_hour,
            BarView::Bar {
                word: Some("full"),
                ..
            }
        ),
        "{:?}",
        claude.five_hour
    );

    let mut unknown = event;
    unknown.account_id = "claude:new".to_string();
    assert!(
        !model.apply(PageMsg::WindowUpdated(unknown), NOW_MS),
        "re-read the list instead"
    );

    let mut reread = list().accounts[0].clone();
    reread.collectors = vec![
        serde_json::from_value(serde_json::json!({
            "collector": "anthropic.oauth_usage", "last_outcome": "ok",
            "last_success_at_ms": NOW_MS - MINUTE_MS, "next_due_at_ms": null,
            "backoff_until_ms": null, "device_id": "device-al43-other"
        }))
        .expect("a collector"),
    ];
    let status = AccountLimitsDeviceStatusUpdated {
        device_id: "device-al43-other".to_string(),
        accounts: vec!["claude:work".to_string()],
        now_ms: NOW_MS,
    };
    assert!(model.apply(
        PageMsg::DeviceStatus {
            event: status.clone(),
            reread: vec![reread]
        },
        NOW_MS
    ));
    let index = project(&model, NOW_MS, UTC)
        .rows
        .iter()
        .position(|row| row.account_id == "claude:work")
        .expect("listed");
    for _ in 0..index {
        model.move_selection(1, NOW_MS);
    }
    model.toggle_detail(NOW_MS);
    let detail = project(&model, NOW_MS, UTC).detail.expect("open").1;
    assert!(
        detail.iter().any(|line| line.text
            == "Collector anthropic.oauth_usage on device-al43-other: ok, last success 1m ago"),
        "{detail:#?}"
    );
    // A status naming an account that was not re-read re-reads the list.
    assert!(!model.apply(
        PageMsg::DeviceStatus {
            event: status,
            reread: Vec::new()
        },
        NOW_MS
    ));
}

/// A source that cannot be read is reported, not an empty table pretending
/// there are no accounts.
#[test]
fn an_unreadable_source_is_reported() {
    let mut model = AccountLimitsPageModel::new(DenseOrder::default());
    assert_eq!(
        project(&model, NOW_MS, UTC).notice.as_deref(),
        Some("Reading the account limits…")
    );
    model.apply(
        PageMsg::ReadFailed(
            "neither the hub nor this device's local copy could be read".to_string(),
        ),
        NOW_MS,
    );
    let view = project(&model, NOW_MS, UTC);
    assert_eq!(
        view.notice.as_deref(),
        Some(
            "The account limits could not be read: neither the hub nor this device's local copy could be read"
        )
    );
    assert!(view.rows.is_empty());
    let empty = AccountLimitsList {
        now_ms: NOW_MS,
        accounts: Vec::new(),
        sync_status: None,
        view: Some(hub(NOW_MS)),
    };
    assert_eq!(
        project(&model_of(empty), NOW_MS, UTC).notice.as_deref(),
        Some("No accounts.")
    );
}

fn fixed_clock(now: &Arc<AtomicI64>) -> PageClock {
    let now = Arc::clone(now);
    Arc::new(move || now.load(Ordering::SeqCst))
}

/// Pump `page` until `done` holds, within two seconds of real time (the
/// feed is a task on this runtime).
async fn pump_until(page: &mut AccountLimitsPage, done: impl Fn(&AccountLimitsPage) -> bool) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        page.pump();
        if done(page) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the page did not reach the state: {:?}", page.model());
}

/// The page reads the list, then follows the stream: a `device_status_updated`
/// re-reads its account, a `window_updated` for an account it does not hold
/// re-reads the list.
#[tokio::test]
async fn the_page_reads_the_list_then_follows_the_stream() {
    let mut fresh = list();
    fresh.accounts[0].refreshing = Some(serde_json::from_value(serde_json::json!({
        "started_at_ms": NOW_MS - MINUTE_MS, "trigger": "stale", "device_id": "device-al43-other"
    })).expect("a refresh"));
    let scenario = Scenario {
        list: fresh,
        events: serde_json::from_value(serde_json::json!([
            { "event": "device_status_updated", "data": {
                "device_id": "device-al43-other", "accounts": ["claude:work"], "now_ms": NOW_MS } },
        ]))
        .expect("events"),
    };
    let api: Arc<dyn AccountLimitsApi> =
        Arc::new(ScenarioAccountLimitsApi::new(&scenario).expect("a scenario"));
    let now = Arc::new(AtomicI64::new(NOW_MS));
    let mut page = AccountLimitsPage::open(
        api,
        Arc::new(MemoryOrder::default()),
        UTC,
        fixed_clock(&now),
    );
    // The re-read account carries the refresh the list listed: "refreshing…".
    pump_until(&mut page, |page| {
        page.model().is_live()
            && page
                .view()
                .rows
                .iter()
                .any(|row| row.account_id == "claude:work" && row.data == "refreshing…")
    })
    .await;

    // The one-second clock: another second redraws without a message.
    assert!(!page.pump(), "nothing new within the second");
    now.fetch_add(1_000, Ordering::SeqCst);
    assert!(page.pump(), "the next second redraws");

    // An event for an account the list does not hold re-reads the list.
    let unknown = FeedEvent::WindowUpdated(AccountLimitWindowUpdated {
        account_id: "claude:new".to_string(),
        availability: list().accounts[0].availability.clone(),
        window: window("rolling_5h", "", Some(1.0), "ok"),
        five_hour_limit: None,
        now_ms: NOW_MS,
    });
    let FeedEvent::WindowUpdated(data) = &unknown else {
        unreachable!()
    };
    let scenario = Scenario {
        list: list(),
        events: serde_json::from_value(serde_json::json!([
            { "event": "window_updated", "data": data },
        ]))
        .expect("events"),
    };
    let api = Arc::new(ScenarioAccountLimitsApi::new(&scenario).expect("a scenario"));
    let mut page = AccountLimitsPage::open(
        Arc::clone(&api) as Arc<dyn AccountLimitsApi>,
        Arc::new(MemoryOrder::default()),
        UTC,
        fixed_clock(&now),
    );
    let reads = Arc::clone(&api);
    pump_until(&mut page, move |page| {
        page.model().has_list() && reads.list_reads() >= 2
    })
    .await;
    assert_eq!(
        api.list_reads(),
        2,
        "the list once, and once more for the unknown account"
    );
}

/// The dashboard plumbing: no source, no page; F7 (`keys:open-account-limits`)
/// opens it from the dashboard; the page captures keys; Esc
/// (`keys:dismiss-overlay`) closes it; `s` cycles the WebUI's orders and the
/// choice is kept for the next opening.
#[tokio::test]
async fn the_page_opens_from_the_dashboard_and_keeps_its_order() {
    let mut vm = common::build_view_model();
    assert!(!vm.account_limits_available());
    vm.update(Msg::Key(key(KeyCode::F(7)))).expect("a key");
    assert!(!vm.account_limits_open(), "no source, no page");

    let prefs = Arc::new(MemoryOrder::default());
    let now = Arc::new(AtomicI64::new(NOW_MS));
    vm.set_account_limits_source(AccountLimitsSource {
        api: Arc::new(MockAccountLimitsApi::new(list())),
        prefs: Arc::clone(&prefs) as Arc<dyn OrderPreference>,
        zone: UTC,
        clock: fixed_clock(&now),
    });
    vm.update(Msg::Key(key(KeyCode::F(7)))).expect("a key");
    assert!(vm.account_limits_open(), "F7 opens the page");
    let page = vm.account_limits_page.as_ref().expect("open");
    assert_eq!(
        page.order(),
        DenseOrder::Underutilization,
        "the default order"
    );

    vm.update(Msg::Key(key(KeyCode::Char('s')))).expect("a key");
    assert_eq!(
        vm.account_limits_page.as_ref().expect("open").order(),
        DenseOrder::NearestReset
    );
    assert_eq!(
        prefs.load(),
        Some(DenseOrder::NearestReset),
        "the choice is kept"
    );
    // A draft key goes to the page, not the draft.
    vm.update(Msg::Key(key(KeyCode::Char('x')))).expect("a key");
    assert!(vm.account_limits_open());

    vm.update(Msg::Key(key(KeyCode::Esc))).expect("a key");
    assert!(!vm.account_limits_open(), "Esc returns to the task feed");

    vm.update(Msg::Key(key(KeyCode::F(7)))).expect("a key");
    assert_eq!(
        vm.account_limits_page.as_ref().expect("reopened").order(),
        DenseOrder::NearestReset,
        "the page reopens in the kept order"
    );
    // The mouse: the header button's action opens it too.
    vm.close_account_limits();
    vm.update(Msg::MouseClick {
        action: ah_tui::view_model::MouseAction::OpenAccountLimits,
        column: 0,
        row: 0,
        bounds: ratatui::layout::Rect::new(0, 0, 10, 1),
    })
    .expect("a click");
    assert!(vm.account_limits_open(), "the Limits button opens the page");
}

/// AL35's availability intent, in the AL43 row detail: an account available
/// now says so, one that waits says for how long and until when, and one
/// whose availability is unknown gives the stated reason.
#[test]
fn availability_reads_as_now_a_wait_or_a_stated_reason() {
    let mut waiting = list();
    waiting.accounts[0].availability = AccountAvailability {
        state: "at".to_string(),
        available_at_ms: Some(NOW_MS + 22 * MINUTE_MS),
        reason: None,
        stale: false,
    };
    waiting.accounts[1].availability = AccountAvailability {
        state: "unknown".to_string(),
        available_at_ms: None,
        reason: Some("signed_out".to_string()),
        stale: false,
    };
    let availability_of = |list: AccountLimitsList, account_id: &str| {
        let mut model = model_of(list);
        let index = project(&model, NOW_MS, UTC)
            .rows
            .iter()
            .position(|row| row.account_id == account_id)
            .expect("listed");
        for _ in 0..index {
            model.move_selection(1, NOW_MS);
        }
        model.toggle_detail(NOW_MS);
        let detail = project(&model, NOW_MS, UTC).detail.expect("open").1;
        detail
            .into_iter()
            .map(|line| line.text)
            .find(|text| text.starts_with("Availability: "))
            .unwrap_or_else(|| panic!("{account_id}: no availability line"))
    };
    assert_eq!(
        availability_of(list(), "claude:work"),
        "Availability: available now"
    );
    // 1_800_000_000_000 is 2027-01-15 08:00 UTC.
    assert_eq!(
        availability_of(waiting.clone(), "claude:work"),
        "Availability: available in 22m (08:22)"
    );
    assert_eq!(
        availability_of(waiting, "opencode:mm"),
        "Availability: unknown (signed out)"
    );
}

/// The dashboard draws its "Limits" header button, with the key that opens
/// the page, only when it has a source, and a click on the drawn button is
/// the action that opens the page.
#[test]
fn the_limits_button_is_drawn_only_with_a_source() {
    use ah_tui::theme::Theme;
    use ah_tui::view::{HitTestRegistry, ViewCache, render};
    use ah_tui::view_model::MouseAction;
    use ratatui::{Terminal, backend::TestBackend};

    fn draw(vm: &mut ah_tui::view_model::ViewModel) -> (Vec<String>, HitTestRegistry<MouseAction>) {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("a terminal");
        let mut cache = ViewCache::default();
        let mut hits = HitTestRegistry::new();
        terminal
            .draw(|frame| render(frame, vm, &mut cache, &mut hits, &Theme::default()))
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let lines = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect();
        (lines, hits)
    }

    let mut vm = common::build_view_model();
    let (lines, hits) = draw(&mut vm);
    assert!(
        !lines.iter().any(|line| line.contains("Limits")),
        "no source, no button:\n{}",
        lines.join("\n")
    );
    assert!(!hits.zones().iter().any(|zone| zone.action == MouseAction::OpenAccountLimits));

    let now = Arc::new(AtomicI64::new(NOW_MS));
    vm.set_account_limits_source(AccountLimitsSource {
        api: Arc::new(MockAccountLimitsApi::new(list())),
        prefs: Arc::new(MemoryOrder::default()),
        zone: UTC,
        clock: fixed_clock(&now),
    });
    let (lines, hits) = draw(&mut vm);
    let (row, line) = lines
        .iter()
        .enumerate()
        .find(|(_, line)| line.contains(" Limits F7 "))
        .unwrap_or_else(|| panic!("the button:\n{}", lines.join("\n")));
    assert_eq!(row, 0, "on the top row");
    let column = line.find(" Limits F7 ").expect("drawn");
    // The button is in the right-hand half (its column counted in cells:
    // the row before it may hold multi-byte box-drawing characters).
    let cell = line[..column].chars().count() as u16;
    assert!(cell > 60, "top-right: column {cell}");
    let hit = hits.hit_test(cell + 2, row as u16).expect("the button is clickable");
    assert_eq!(hit.action, MouseAction::OpenAccountLimits);
}

/// Closing the page stops its feed: the stream it was following is dropped,
/// so a closed page no longer reads the hub.
#[tokio::test]
async fn closing_the_page_stops_its_feed() {
    use std::sync::atomic::AtomicBool;

    /// Sets its flag when dropped, which happens when the feed's stream is.
    struct Dropped(Arc<AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// A list and a stream that never yields, holding the guard.
    struct Following {
        followed: Arc<AtomicBool>,
        dropped: Arc<AtomicBool>,
    }
    #[async_trait::async_trait]
    impl AccountLimitsApi for Following {
        async fn list(&self) -> Result<AccountLimitsList, String> {
            Ok(list())
        }
        async fn account(&self, _account_id: &str) -> Result<AccountLimits, String> {
            Err("no such account".to_string())
        }
        fn events(&self) -> futures::stream::BoxStream<'static, FeedEvent> {
            self.followed.store(true, Ordering::SeqCst);
            let guard = Dropped(Arc::clone(&self.dropped));
            Box::pin(futures::stream::unfold(guard, |guard| async move {
                std::future::pending::<()>().await;
                Some((FeedEvent::View(hub(NOW_MS)), guard))
            }))
        }
    }

    let followed = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let mut vm = common::build_view_model();
    let now = Arc::new(AtomicI64::new(NOW_MS));
    vm.set_account_limits_source(AccountLimitsSource {
        api: Arc::new(Following {
            followed: Arc::clone(&followed),
            dropped: Arc::clone(&dropped),
        }),
        prefs: Arc::new(MemoryOrder::default()),
        zone: UTC,
        clock: fixed_clock(&now),
    });
    vm.update(Msg::Key(key(KeyCode::F(7)))).expect("a key");
    let wait = |flag: Arc<AtomicBool>| async move {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !flag.load(Ordering::SeqCst) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        flag.load(Ordering::SeqCst)
    };
    assert!(
        wait(Arc::clone(&followed)).await,
        "the open page follows the stream"
    );
    assert!(!dropped.load(Ordering::SeqCst), "and keeps following it");

    vm.update(Msg::Key(key(KeyCode::Esc))).expect("a key");
    assert!(!vm.account_limits_open());
    assert!(wait(dropped).await, "the closed page's stream is dropped");
}

/// The served 5-hour limit of a verified Ultra account (milestone AL48),
/// decided by the usage API a minute ago.
fn absent_limit() -> ah_rest_api_contract::AccountFiveHourLimit {
    ah_rest_api_contract::AccountFiveHourLimit {
        state: "absent".to_string(),
        reason: None,
        verified: Some(true),
        evidence: Some(ah_rest_api_contract::AccountFiveHourEvidence {
            signal: "usage_api".to_string(),
            verdict: "absent".to_string(),
            source: "provider_api".to_string(),
            source_detail: Some("/api/oauth/usage".to_string()),
            observed_at_ms: NOW_MS - MINUTE_MS,
            device_id: "device-al48-fixture".to_string(),
        }),
    }
}

/// AL48: an account with no 5-hour limit draws `no 5h cap` in the 5h
/// column, its weekly bar as before, and no superseded 5-hour window in its
/// detail (its per-model windows stay); the detail names the absent limit
/// and its evidence. The stream's `window_updated` carries the state and
/// `credentials_updated` the plan, so a watched page adapts in place.
#[test]
fn test_al48_an_account_with_no_five_hour_limit_reads_no_5h_cap() {
    let mut model = model_of(list());
    let claude_row = |model: &AccountLimitsPageModel| {
        project(model, NOW_MS, UTC)
            .rows
            .into_iter()
            .find(|row| row.account_id == "claude:work")
            .expect("claude")
    };
    assert!(matches!(claude_row(&model).five_hour, BarView::Bar { .. }));

    let event = AccountLimitWindowUpdated {
        account_id: "claude:work".to_string(),
        availability: list().accounts[0].availability.clone(),
        window: window("weekly", "", Some(20.0), "ok"),
        five_hour_limit: Some(absent_limit()),
        now_ms: NOW_MS,
    };
    assert!(model.apply(PageMsg::WindowUpdated(event.clone()), NOW_MS));
    let row = claude_row(&model);
    assert_eq!(row.five_hour, BarView::NoFiveHourCap);
    assert!(
        matches!(&row.weekly, BarView::Bar { fill: Some(fill), .. } if (*fill - 0.2).abs() < 1e-9),
        "{:?}",
        row.weekly
    );
    assert!(row.resets_in.0.starts_with("5h -"), "{:?}", row.resets_in);
    // An event from a server that predates AL48 keeps the state.
    let mut older = event;
    older.five_hour_limit = None;
    assert!(model.apply(PageMsg::WindowUpdated(older), NOW_MS));
    assert_eq!(claude_row(&model).five_hour, BarView::NoFiveHourCap);

    let credentials = ah_rest_api_contract::AccountCredentialsUpdated {
        account_id: "claude:work".to_string(),
        signed_in: "signed_in".to_string(),
        plan_tier: Some("max_20x".to_string()),
        subscription: None,
        plan: Some(ah_rest_api_contract::AccountPlan {
            tier: "ultra".to_string(),
            label: Some("Ultra".to_string()),
            raw_tier: Some("max_20x".to_string()),
        }),
        availability: list().accounts[0].availability.clone(),
        credentials: Vec::new(),
        credential_summary: None,
        now_ms: NOW_MS,
    };
    assert!(model.apply(PageMsg::CredentialsUpdated(credentials), NOW_MS));
    assert_eq!(claude_row(&model).provider_plan, "anthropic · Ultra");

    let index = project(&model, NOW_MS, UTC)
        .rows
        .iter()
        .position(|row| row.account_id == "claude:work")
        .expect("listed");
    for _ in 0..index {
        model.move_selection(1, NOW_MS);
    }
    model.toggle_detail(NOW_MS);
    let detail = project(&model, NOW_MS, UTC).detail.expect("open").1;
    let text: Vec<&str> = detail.iter().map(|line| line.text.as_str()).collect();
    assert!(
        text.contains(&"Verified: no 5-hour limit (usage API, 1m ago)"),
        "{text:#?}"
    );
    assert!(
        !text.iter().any(|line| line.starts_with("5h: ")),
        "the superseded window is listed: {text:#?}"
    );
    assert!(
        text.iter().any(|line| line.starts_with("rolling 5h opus: 91% used")),
        "a per-model window is not superseded: {text:#?}"
    );
    assert!(
        text.iter().any(|line| line.starts_with("Weekly: 20% used")),
        "{text:#?}"
    );
}

/// M11 (AUL-AREQ2): an `agent-harbor://portal/account-limits?surface=tui` link
/// the daemon delivers to this dashboard opens the limits page; a dashboard
/// without the page says so in the status bar instead of failing silently.
#[tokio::test]
async fn a_delivered_limits_target_opens_the_page() {
    use ah_core::dashboard_wire::OpenTarget;
    let target = OpenTarget::Portal {
        page: "account-limits".into(),
    };

    let mut without = common::build_view_model();
    without.update(Msg::OpenTarget(target.clone())).expect("a target");
    assert!(!without.account_limits_open());
    assert!(
        without
            .status_bar
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("limits page")),
        "the user is told: {:?}",
        without.status_bar.error_message
    );

    let mut vm = common::build_view_model();
    let now = Arc::new(AtomicI64::new(NOW_MS));
    vm.set_account_limits_source(AccountLimitsSource {
        api: Arc::new(MockAccountLimitsApi::new(list())),
        prefs: Arc::new(MemoryOrder::default()) as Arc<dyn OrderPreference>,
        zone: UTC,
        clock: fixed_clock(&now),
    });
    vm.update(Msg::OpenTarget(target)).expect("a target");
    assert!(vm.account_limits_open(), "the target opens the page");

    // A task target returns to the task feed: the page closes.
    vm.update(Msg::OpenTarget(OpenTarget::Task {
        task_id: "01JNOT-ON-THIS-DASHBOARD".into(),
    }))
    .expect("a target");
    assert!(!vm.account_limits_open());
}

/// M11: a shared target runs `ah session join` from an argument vector built
/// from the validated fields; nothing in it reaches a shell.
#[test]
fn the_joiner_window_runs_ah_session_join_from_an_argument_vector() {
    use ah_core::dashboard_wire::OpenTarget;
    let target = OpenTarget::Shared {
        session_id: "s-1".into(),
        share_token: "tok".into(),
        host: None,
    };
    let link = target.joiner_link().expect("a shared target has a link");
    assert_eq!(
        ah_tui::view_model::joiner_window_args("/opt/ah/bin/ah", &link),
        [
            "new-window",
            "-n",
            "ah-join",
            "/opt/ah/bin/ah",
            "session",
            "join",
            "--intent-origin",
            "os",
            "agent-harbor://shared/s-1?st=tok",
        ]
    );
}
