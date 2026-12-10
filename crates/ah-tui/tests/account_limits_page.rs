// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone AL43 verification: the `ah tui` limits page's rendering
//! (`specs/Account-Limits-Dashboard.md` § "TUI limits page").
//!
//! * `tui_al43_limits_page_renders_the_dense_table_in_pacing_order`: golden
//!   `TestBackend` frames at 160, 100 and 70 columns of a scenario in the
//!   contract types (the list, then the stream's events): the WebUI's
//!   columns, the 5-hour underutilization order of the shared pacing
//!   vectors, the bars with the `│` marker and the `under` / `over` / `full`
//!   words, the ETAs, and the collapse order; and a frame of the fallback
//!   with a row's detail open.
//! * `tui_al44_the_column_headers_stay_in_every_empty_state`: the AL44
//!   addendum's one adaptive layout: loading, an unreadable list and a list
//!   without accounts draw the same header line and column headers, with
//!   the state's notice in the rows' place.
//! * `tui_al51_a_rolled_over_window_draws_reset_at_and_no_bar`: the golden
//!   frame `al51_rolled_over_100` (milestone AL51): a rolled-over 5-hour and
//!   a rolled-over weekly window each draw `reset at …` in place of the bar,
//!   with no marker, word or ETA; the order still reads them at the presumed
//!   0 %, and the open detail names the reset with no share.
//! * `tui_al43_limits_page_frames_carry_no_secret`: seeded secrets in the
//!   scenario's credential fields never reach a rendered frame, at any width,
//!   in any order, with any row's detail open, under either view.
//!
//! # Mocks
//!
//! The scenario-driven client of `specs/TUI-Testing-Architecture.md`
//! (`ah_tui::account_limits::stubs::Scenario`) supplies the list and the
//! events, for rendering only: the page's Model, ViewModel and View run as
//! in the terminal, the time is fake (the shared vectors' clock, so the
//! countdowns and the pacing order are deterministic) and the time zone is
//! UTC. The data path (the hub, the stream, the fallback) is tested against
//! real processes in `tests/account_limits_page_hub.rs`. Invented accounts
//! and devices only.

use std::collections::BTreeSet;
use std::io::Write as _;

use ah_account_limits_hub::dense::DenseOrder;
use ah_rest_api_contract::{
    AccountAvailability, AccountLimitWindow, AccountLimits, AccountLimitsList, AccountLimitsView,
};
use ah_tui::account_limits::FeedEvent;
use ah_tui::account_limits::model::{AccountLimitsPageModel, PageMsg};
use ah_tui::account_limits::stubs::Scenario;
use ah_tui::account_limits::view::{layout_at, render_page};
use ah_tui::account_limits::view_model::{ClockZone, PageView, project};
use ah_tui::theme::Theme;
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};

/// The shared pacing vectors (`crates/ah-account-limits/tests/fixtures/pacing/vectors.json`).
const VECTORS: &str = include_str!("../../ah-account-limits/tests/fixtures/pacing/vectors.json");

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const HEIGHT: u16 = 48;

fn log_file(name: &str) -> (std::fs::File, std::path::PathBuf) {
    let dir = std::env::temp_dir().join("ah-tui-account-limits-page");
    std::fs::create_dir_all(&dir).expect("the log directory");
    let path = dir.join(format!("{name}-{}.log", std::process::id()));
    (std::fs::File::create(&path).expect("the log"), path)
}

fn vectors() -> (i64, Vec<serde_json::Value>) {
    let fixture: serde_json::Value = serde_json::from_str(VECTORS).expect("the shared vectors");
    (
        fixture["now_ms"].as_i64().expect("now_ms"),
        fixture["vectors"].as_array().expect("vectors").clone(),
    )
}

/// The vector's windows as served windows, observed on an invented device.
fn vector_windows(vector: &serde_json::Value) -> Vec<AccountLimitWindow> {
    vector["windows"]
        .as_array()
        .expect("windows")
        .iter()
        .map(|w| AccountLimitWindow {
            window_kind: w["window_kind"].as_str().expect("kind").into(),
            scope: w["scope"].as_str().unwrap_or_default().into(),
            label: None,
            used_percent: w["used_percent"].as_f64(),
            used: None,
            limit_value: w["limit_value"].as_f64(),
            unit: w["unit"].as_str().map(str::to_string),
            status: w["status"].as_str().expect("status").into(),
            reset_at_ms: w["reset_at_ms"].as_i64(),
            window_seconds: w["window_seconds"].as_i64(),
            observed_at_ms: w["observed_at_ms"].as_i64().expect("observed"),
            freshness: w["freshness"].as_str().expect("freshness").into(),
            source: "proxy_header".into(),
            source_detail: None,
            device_id: "dev-al43-a".into(),
        })
        .collect()
}

fn account(id: &str, provider: &str, windows: Vec<AccountLimitWindow>) -> AccountLimits {
    let (agent, name) = id.split_once(':').expect("an id");
    AccountLimits {
        account_id: id.into(),
        agent: agent.into(),
        name: name.into(),
        limit_provider: provider.into(),
        plan_tier: None,
        subscription: None,
        signed_in: "signed_in".into(),
        availability: AccountAvailability {
            state: "now".into(),
            available_at_ms: None,
            reason: None,
            stale: false,
        },
        windows,
        credentials: Vec::new(),
        collectors: Vec::new(),
        no_limit_source: false,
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

fn hub_view(now: i64) -> AccountLimitsView {
    AccountLimitsView {
        origin: "hub".into(),
        hub: Some("hub-al43".into()),
        as_of_ms: Some(now),
        hub_unreachable_since_ms: None,
        reason: None,
        scope: None,
    }
}

/// The scenario's list: one account per shared vector (`claude:v00` …),
/// listed in reverse so the served order cannot pass for the page's, and
/// the states the vectors lack: a share the provider does not state
/// (MiniMax, AL-AREQ9), no limit source, no reading yet, banked resets with
/// a plan, and a stale reading.
fn scenario_list(now: i64, vectors: &[serde_json::Value]) -> AccountLimitsList {
    let mut accounts: Vec<AccountLimits> = vectors
        .iter()
        .enumerate()
        .map(|(index, vector)| {
            account(
                &format!("claude:v{index:02}"),
                "anthropic",
                vector_windows(vector),
            )
        })
        .collect();
    accounts.reverse();

    let window = |kind: &str, used: Option<f64>, status: &str, reset: Option<i64>, seconds: i64| {
        AccountLimitWindow {
            window_kind: kind.into(),
            scope: String::new(),
            label: None,
            used_percent: used,
            used: None,
            limit_value: None,
            unit: None,
            status: status.into(),
            reset_at_ms: reset,
            window_seconds: Some(seconds),
            observed_at_ms: now - 2 * MINUTE,
            freshness: "fresh".into(),
            source: "provider_api".into(),
            source_detail: None,
            device_id: "dev-al43-b".into(),
        }
    };
    accounts.push(account(
        "opencode:mm",
        "minimax",
        vec![window(
            "rolling_5h",
            None,
            "unknown",
            Some(now + 2 * HOUR),
            18_000,
        )],
    ));
    let mut kimi = account("opencode:kimi", "kimi-code", Vec::new());
    kimi.no_limit_source = true;
    accounts.push(kimi);
    accounts.push(account("claude:fresh", "anthropic", Vec::new()));
    let mut codex = account(
        "codex:banked",
        "openai-chatgpt",
        vec![
            window("rolling_5h", Some(30.0), "ok", Some(now + 3 * HOUR), 18_000),
            window(
                "weekly",
                Some(70.0),
                "warning",
                Some(now + 30 * HOUR),
                604_800,
            ),
        ],
    );
    codex.plan_tier = Some("pro".into());
    codex.reset_credits = Some(ah_rest_api_contract::AccountResetCredits {
        available_count: 3,
        next_available_at_ms: None,
        window: None,
        observed_at_ms: now - 2 * MINUTE,
        freshness: "fresh".into(),
        source: "provider_api".into(),
        device_id: "dev-al43-b".into(),
        confirmed: true,
        banked_count: None,
        expires_at_ms: None,
        expiring_window: None,
    });
    accounts.push(codex);
    let mut stale = window("rolling_5h", Some(12.0), "ok", Some(now + 4 * HOUR), 18_000);
    stale.freshness = "stale".into();
    stale.observed_at_ms = now - 3 * HOUR;
    accounts.push(account("claude:stale", "anthropic", vec![stale]));

    AccountLimitsList {
        now_ms: now,
        accounts,
        sync_status: None,
        view: Some(hub_view(now)),
    }
}

/// The scenario's stream: a reading of `claude:v03` (nothing used, first in
/// the order) at 95 %, so the page re-orders in place; the codex plan
/// changing through `credentials_updated`.
fn scenario_events(now: i64) -> String {
    format!(
        r#"[
  {{ "event": "window_updated", "data": {{
      "account_id": "claude:v03",
      "availability": {{ "state": "now", "available_at_ms": null, "reason": null, "stale": false }},
      "window": {{ "window_kind": "rolling_5h", "scope": "", "label": null, "used_percent": 95.0,
                  "used": null, "limit_value": null, "unit": null, "status": "warning",
                  "reset_at_ms": 1792602000000, "window_seconds": 18000, "observed_at_ms": {observed},
                  "freshness": "fresh", "source": "proxy_header", "source_detail": null,
                  "device_id": "dev-al43-c" }},
      "now_ms": {now} }} }},
  {{ "event": "credentials_updated", "data": {{
      "account_id": "codex:banked", "signed_in": "signed_in", "plan_tier": "plus",
      "availability": {{ "state": "now", "available_at_ms": null, "reason": null, "stale": false }},
      "credentials": [], "now_ms": {now} }} }}
]"#,
        observed = now - MINUTE,
    )
}

fn scenario(now: i64, vectors: &[serde_json::Value]) -> Scenario {
    let json = serde_json::json!({
        "list": scenario_list(now, vectors),
        "events": serde_json::from_str::<serde_json::Value>(&scenario_events(now)).expect("events"),
    });
    Scenario::from_json(&json.to_string()).expect("the scenario")
}

/// The model after the scenario: the list, the page live, every event
/// applied in place.
fn model_of(scenario: &Scenario, now: i64, order: DenseOrder) -> AccountLimitsPageModel {
    let mut model = AccountLimitsPageModel::new(order);
    assert!(model.apply(PageMsg::Snapshot(scenario.list.clone()), now));
    assert!(model.apply(PageMsg::Live, now));
    for event in scenario.feed_events().expect("the events") {
        let msg = match event {
            FeedEvent::View(view) => PageMsg::View(view),
            FeedEvent::Snapshot(list) => PageMsg::Snapshot(list),
            FeedEvent::WindowUpdated(update) => PageMsg::WindowUpdated(update),
            FeedEvent::CredentialsUpdated(update) => PageMsg::CredentialsUpdated(update),
            FeedEvent::DeviceStatusUpdated(event) => PageMsg::DeviceStatus {
                event,
                reread: Vec::new(),
            },
        };
        assert!(
            model.apply(msg, now),
            "every scripted event names a listed account"
        );
    }
    model
}

/// The frame of `view` at `width` × [`HEIGHT`], and its buffer.
fn frame(view: &PageView, width: u16) -> (String, Buffer) {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("a terminal");
    let theme = Theme::default();
    terminal
        .draw(|frame| render_page(view, frame.area(), frame.buffer_mut(), &theme))
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    let text = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    (text, buffer)
}

/// The rows of the table in `text`: the lines between the column headers and
/// the key hint.
/// The page's border is cut off, so its `│` cannot pass for a marker.
fn table_lines(text: &str) -> Vec<String> {
    text.lines()
        .skip_while(|line| !line.contains("Resets in"))
        .skip(1)
        .take_while(|line| !line.contains("Esc back"))
        .map(|line| {
            let chars: Vec<char> = line.chars().collect();
            chars[1..chars.len().saturating_sub(1).max(1)].iter().collect()
        })
        .collect()
}

/// The expected order of the vector accounts: the vectors' own states and
/// scores (paced ascending, unknown, depleted: since AL45 weekly-depleted
/// before 5-hour-depleted, each vector with one depleted window and one
/// such account per group, so `depleted_window` names the group), ties by
/// id, with
/// `claude:v03` moved by the scenario's reading (95 % an hour in: over pace).
fn expected_vector_order(now: i64, vectors: &[serde_json::Value]) -> Vec<String> {
    let mut expected: Vec<(u8, f64, String)> = vectors
        .iter()
        .enumerate()
        .map(|(index, vector)| {
            let expected = &vector["expected"];
            let rank = match (
                expected["state"].as_str().expect("state"),
                expected["depleted_window"].as_str(),
            ) {
                ("paced", _) => 0,
                ("unknown", _) => 1,
                (_, Some("weekly")) => 2,
                _ => 3,
            };
            (
                rank,
                vector["expected"]["score"].as_f64().unwrap_or(0.0),
                format!("claude:v{index:02}"),
            )
        })
        .collect();
    // The scenario's reading of v03: 95 % used of a five-hour window that
    // resets at 1792602000000, five hours from now, so it opened now and its
    // elapsed time is floored at one minute (spec § "Pacing and the
    // underutilization score"): the score is the used share over the
    // elapsed share.
    let start = 1_792_602_000_000_i64 - 5 * HOUR;
    let elapsed = (now - start).max(MINUTE) as f64 / (5 * HOUR) as f64;
    let v03 = expected.iter_mut().find(|(_, _, id)| id == "claude:v03").expect("v03");
    *v03 = (0, 0.95 / elapsed, v03.2.clone());
    expected.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    expected.into_iter().map(|(_, _, id)| id).collect()
}

#[test]
fn tui_al43_limits_page_renders_the_dense_table_in_pacing_order() {
    let (mut log, log_path) = log_file("dense_table");
    let (now, vectors) = vectors();
    let scenario = scenario(now, &vectors);
    let model = model_of(&scenario, now, DenseOrder::Underutilization);
    let zone = ClockZone::Fixed(chrono::FixedOffset::east_opt(0).expect("UTC"));
    let view = project(&model, now, zone);

    // The pacing order of the shared vectors, with the scenario's reading
    // applied in place.
    let shown: Vec<&str> = view
        .rows
        .iter()
        .map(|row| row.account_id.as_str())
        .filter(|id| id.starts_with("claude:v"))
        .collect();
    let expected = expected_vector_order(now, &vectors);
    assert_eq!(
        shown,
        expected,
        "the vector accounts in the pacing order (log: {})",
        log_path.display()
    );
    assert_ne!(shown[0], "claude:v03", "the reading moved v03 off the top");

    // The collapse order, widest to narrowest (spec § "Narrow terminals").
    let layouts: Vec<_> = [160u16, 100, 70].iter().map(|width| layout_at(&view, *width)).collect();
    writeln!(log, "layouts: {layouts:?}").expect("log");
    assert!(
        layouts[0].data && layouts[0].source && layouts[0].plan,
        "160: every column"
    );
    assert!(
        !layouts[1].source && layouts[1].plan,
        "100: Data's source goes first"
    );
    assert!(
        !layouts[2].data && !layouts[2].plan,
        "70: then Data, then the provider and plan"
    );

    for width in [160u16, 100, 70] {
        let (text, _) = frame(&view, width);
        writeln!(log, "--- {width} columns ---\n{text}").expect("log");
        let table = table_lines(&text).join("\n");
        // The columns in the WebUI's words, the marker and the words.
        for header in ["Account", "5h limit", "Resets in", "Resets"] {
            assert!(text.contains(header), "{width}: the {header} column");
        }
        assert!(
            !text.contains("Bankable"),
            "{width}: AL44 renamed it Resets"
        );
        for word in [
            "│", "under", "over", "full", "reset", "5h ", "wk ", "3 banked",
        ] {
            assert!(
                table.contains(word),
                "{width}: {word:?} in the table:\n{table}"
            );
        }
        // AL44: no percentage in a row; the detail has them.
        assert!(
            !table.contains('%'),
            "{width}: no percentage in a row:\n{table}"
        );
        insta::assert_snapshot!(format!("al43_dense_table_{width}"), text);
    }
    let (wide, _) = frame(&view, 160);
    assert!(
        wide.contains("Data") && wide.contains("· proxy"),
        "160: Data and its source"
    );
    assert!(
        wide.contains("Fleet view from hub hub-al43 · live"),
        "the hub's view line"
    );
    assert!(wide.contains("limit in ~"), "160: an ETA under a bar");
    let (narrow, _) = frame(&view, 70);
    assert!(
        !narrow.contains("Data") && !narrow.contains("anthropic"),
        "70: no Data, no plan"
    );
    let narrow_table = table_lines(&narrow).join("\n");
    for kept in [
        "claude:v", "5h ", "wk ", "3 banked", "│", "under", "over", "full",
    ] {
        assert!(
            narrow_table.contains(kept),
            "70 keeps {kept:?}:\n{narrow_table}"
        );
    }
}

#[test]
fn tui_al43_the_fallback_header_and_the_open_detail_render() {
    let (mut log, log_path) = log_file("fallback_detail");
    let (now, vectors) = vectors();
    let scenario = scenario(now, &vectors);
    let mut model = model_of(&scenario, now, DenseOrder::Underutilization);
    // The hub goes away: the stream's `view`, then the local copy's snapshot.
    let fallback = AccountLimitsView {
        origin: "local_fallback".into(),
        hub: Some("hub-al43".into()),
        as_of_ms: Some(now - 4 * MINUTE),
        hub_unreachable_since_ms: Some(now - MINUTE),
        reason: Some("unreachable".into()),
        scope: Some("fleet".into()),
    };
    assert!(model.apply(PageMsg::View(fallback.clone()), now));
    let mut copy = scenario.list.clone();
    copy.view = Some(fallback);
    assert!(model.apply(PageMsg::Snapshot(copy), now));
    // Open the codex row's detail.
    let zone = ClockZone::Fixed(chrono::FixedOffset::east_opt(0).expect("UTC"));
    let target = project(&model, now, zone)
        .rows
        .iter()
        .position(|row| row.account_id == "codex:banked")
        .expect("codex is listed");
    for _ in 0..target {
        model.move_selection(1, now);
    }
    model.toggle_detail(now);
    let view = project(&model, now, zone);
    assert!(
        view.view_line.warning,
        "the fallback is in the warning style"
    );
    let (text, buffer) = frame(&view, 100);
    writeln!(log, "{text}").expect("log");
    assert!(
        text.contains(
            "⚠ Hub hub-al43 unreachable since 11:59; showing this device's local copy as of 11:56"
        ),
        "the fallback line with the hub's name and the copy's time (log: {})",
        log_path.display()
    );
    assert!(
        !text.contains("Fleet view from hub"),
        "never worded like the hub's view"
    );
    // The warning color with the words.
    let theme = Theme::default();
    let warned = (0..buffer.area.width).any(|x| buffer[(x, 1)].fg == theme.warning);
    assert!(warned, "the view line is drawn in the warning color");
    // The detail: the windows with their percentages and absolute resets, the
    // plan from the credentials event, the banked resets.
    for line in [
        "5h: 30% used",
        "Weekly: 70% used",
        "resets 15:00 (in 3h)",
        "Resets: 3 banked",
        "Availability: available now",
    ] {
        assert!(text.contains(line), "the detail holds {line:?}:\n{text}");
    }
    assert!(
        text.contains("openai-chatgpt · pro"),
        "the plan of the local copy's snapshot"
    );
    insta::assert_snapshot!("al43_fallback_detail_100", text);
}

// ---------------------------------------------------------------------------
// No 5-hour limit (AL48)
// ---------------------------------------------------------------------------

/// AL48's scenario: a verified Ultra account with no 5-hour limit (its
/// superseded 5-hour window at 93 % still in `windows`, as a hub that
/// predates AL48 would leave it), a Max account, and an Ultra account whose
/// signals disagree, read as before.
fn al48_list(now: i64) -> AccountLimitsList {
    let window =
        |kind: &str, used: f64, reset: i64, seconds: i64, observed: i64| AccountLimitWindow {
            window_kind: kind.into(),
            scope: String::new(),
            label: None,
            used_percent: Some(used),
            used: None,
            limit_value: None,
            unit: None,
            status: "ok".into(),
            reset_at_ms: Some(now + reset),
            window_seconds: Some(seconds),
            observed_at_ms: now - observed,
            freshness: "fresh".into(),
            source: "provider_api".into(),
            source_detail: None,
            device_id: "dev-al48-a".into(),
        };
    let plan = |label: &str, tier: &str, raw: &str| ah_rest_api_contract::AccountPlan {
        tier: tier.into(),
        label: Some(label.into()),
        raw_tier: Some(raw.into()),
    };
    let limit = |state: &str, reason: Option<&str>, verified: Option<bool>| {
        ah_rest_api_contract::AccountFiveHourLimit {
            state: state.into(),
            reason: reason.map(str::to_string),
            verified,
            evidence: None,
        }
    };
    let day = 24 * HOUR;

    let mut ultra = account(
        "claude:ultra",
        "anthropic",
        vec![
            window("rolling_5h", 93.0, 2 * HOUR, 18_000, MINUTE),
            window("weekly", 10.0, 5 * day, 604_800, 12 * MINUTE),
        ],
    );
    ultra.plan_tier = Some("max_20x".into());
    ultra.plan = Some(plan("Ultra", "ultra", "max_20x"));
    let mut absent = limit("absent", None, Some(true));
    absent.evidence = Some(ah_rest_api_contract::AccountFiveHourEvidence {
        signal: "usage_api".into(),
        verdict: "absent".into(),
        source: "provider_api".into(),
        source_detail: Some("/api/oauth/usage".into()),
        observed_at_ms: now - 12 * MINUTE,
        device_id: "dev-al48-a".into(),
    });
    ultra.five_hour_limit = Some(absent);

    let mut max = account(
        "claude:max",
        "anthropic",
        vec![
            window("rolling_5h", 42.0, 150 * MINUTE, 18_000, 2 * MINUTE),
            window("weekly", 30.0, 5 * day, 604_800, 2 * MINUTE),
        ],
    );
    max.plan_tier = Some("max_5x".into());
    max.plan = Some(plan("Max", "max", "max_5x"));
    max.five_hour_limit = Some(limit("present", None, None));

    let mut disagree = account(
        "claude:disagree",
        "anthropic",
        vec![
            window("rolling_5h", 60.0, 2 * HOUR, 18_000, 2 * MINUTE),
            window("weekly", 30.0, 5 * day, 604_800, 2 * MINUTE),
        ],
    );
    disagree.plan_tier = Some("ultra".into());
    disagree.plan = Some(plan("Ultra", "ultra", "ultra"));
    disagree.five_hour_limit = Some(limit("unknown", Some("signals_disagree"), None));

    AccountLimitsList {
        now_ms: now,
        accounts: vec![disagree, max, ultra],
        sync_status: None,
        view: Some(hub_view(now)),
    }
}

/// AL48: the 5h column of an account with no 5-hour limit draws `no 5h cap`
/// (muted, in the column's place and width), never its superseded window's
/// bar, share or ETA; its weekly bar, the `- ·` 5-hour side of Resets in,
/// the `Ultra` plan, and the detail's absent limit with its evidence and its
/// weekly pace; the Max account and the disagreeing one draw their 5-hour
/// bars as before, and the disagreement is named in its detail.
#[test]
fn tui_al48_an_account_with_no_five_hour_limit_draws_no_5h_cap() {
    let (mut log, log_path) = log_file("al48_no_five_hour_cap");
    let (now, _) = vectors();
    let zone = ClockZone::Fixed(chrono::FixedOffset::east_opt(0).expect("UTC"));
    let mut model = AccountLimitsPageModel::new(DenseOrder::Underutilization);
    assert!(model.apply(PageMsg::Snapshot(al48_list(now)), now));
    assert!(model.apply(PageMsg::Live, now));
    let order: Vec<String> = project(&model, now, zone)
        .rows
        .iter()
        .map(|row| row.account_id.clone())
        .collect();
    // Ultra paced on its weekly window (0.35), Max on its 5-hour one (0.84),
    // the disagreeing account on its 5-hour one (1.0).
    assert_eq!(order, ["claude:ultra", "claude:max", "claude:disagree"]);
    model.toggle_detail(now);
    let view = project(&model, now, zone);
    let (text, buffer) = frame(&view, 100);
    writeln!(log, "{text}").expect("log");
    let rows = table_lines(&text);
    let ultra = rows
        .iter()
        .position(|line| line.contains("claude:ultra"))
        .expect("the Ultra row");
    assert!(
        rows[ultra].contains("no 5h cap"),
        "{} (log: {})",
        rows[ultra],
        log_path.display()
    );
    assert!(!text.contains("93%"), "the superseded window:\n{text}");
    assert!(rows[ultra + 1].contains("anthropic · Ultra"), "{text}");
    for line in [
        "Verified: no 5-hour limit (usage API, 12m ago)",
        "Pace: 0.35× ideal pace (weekly)",
        "Weekly: 10% used",
    ] {
        assert!(text.contains(line), "the detail holds {line:?}:\n{text}");
    }
    assert_eq!(text.matches("no 5h cap").count(), 1, "{text}");
    // The words are drawn muted, as the other placeholders are.
    let theme = Theme::default();
    let y = text.lines().position(|line| line.contains("claude:ultra")).expect("the row") as u16;
    let cap: Vec<String> = "no 5h cap".chars().map(String::from).collect();
    let x = (0..buffer.area.width.saturating_sub(9))
        .find(|x| (0..9u16).all(|i| buffer[(x + i, y)].symbol() == cap[usize::from(i)]))
        .unwrap_or_else(|| panic!("the cell is drawn:\n{text}"));
    assert_eq!(buffer[(x, y)].fg, theme.muted, "the cell is muted");

    // The disagreeing account's detail.
    model.toggle_detail(now);
    model.move_selection(2, now);
    model.toggle_detail(now);
    let (text, _) = frame(&project(&model, now, zone), 100);
    assert!(text.contains("5-hour limit: signals disagree"), "{text}");
    assert!(text.contains("5h: 60% used"), "{text}");
    insta::assert_snapshot!("al48_no_five_hour_cap_100", frame(&view, 100).0);
}

// ---------------------------------------------------------------------------
// A rolled-over window shows its reset time only (AL51)
// ---------------------------------------------------------------------------

/// AL51's scenario at 12:00 UTC: an account whose 5-hour window reset at
/// 11:05 and was last read at 09:30 (85 % then), one whose weekly window
/// reset on Monday at 09:30 (100 %, limited then) beside a fresh 5-hour
/// window, and a fresh account beside them.
fn al51_list(now: i64) -> AccountLimitsList {
    let window = |kind: &str, used: f64, status: &str, reset: i64, seconds: i64, observed: i64| {
        AccountLimitWindow {
            window_kind: kind.into(),
            scope: String::new(),
            label: None,
            used_percent: Some(used),
            used: Some(used / 2.0),
            limit_value: Some(50.0),
            unit: Some("messages".into()),
            status: status.into(),
            reset_at_ms: Some(now + reset),
            window_seconds: Some(seconds),
            observed_at_ms: now - observed,
            freshness: "fresh".into(),
            source: "provider_api".into(),
            source_detail: None,
            device_id: "dev-al51-a".into(),
        }
    };
    let day = 24 * HOUR;
    // The hub served these before their resets; the page's clock rolls
    // them over (the client-side transition every surface applies).
    let five_rolled = account(
        "claude:five-rolled",
        "anthropic",
        vec![
            window(
                "rolling_5h",
                85.0,
                "warning",
                -55 * MINUTE,
                18_000,
                150 * MINUTE,
            ),
            window("weekly", 40.0, "ok", 3 * day, 604_800, 150 * MINUTE),
        ],
    );
    let weekly_rolled = account(
        "claude:weekly-rolled",
        "anthropic",
        vec![
            window("rolling_5h", 30.0, "ok", 150 * MINUTE, 18_000, 2 * MINUTE),
            window(
                "weekly",
                100.0,
                "limited",
                -(2 * day + 150 * MINUTE),
                604_800,
                3 * day,
            ),
        ],
    );
    let fresh = account(
        "claude:fresh",
        "anthropic",
        vec![
            window("rolling_5h", 60.0, "ok", 150 * MINUTE, 18_000, 2 * MINUTE),
            window("weekly", 20.0, "ok", 3 * day, 604_800, 2 * MINUTE),
        ],
    );
    AccountLimitsList {
        now_ms: now,
        accounts: vec![fresh, weekly_rolled, five_rolled],
        sync_status: None,
        view: Some(hub_view(now)),
    }
}

/// AL51 (Open Question 23, Option B): a rolled-over 5-hour window and a
/// rolled-over weekly window each draw `reset at …` in their cell, with no
/// bar, marker, pace word or ETA, while the fresh windows beside them keep
/// their bars; the order still reads them at the presumed 0 % (the rolled
/// accounts are the most underutilized); the open detail names the reset
/// with no presumed share.
#[test]
fn tui_al51_a_rolled_over_window_draws_reset_at_and_no_bar() {
    let (mut log, log_path) = log_file("al51_rolled_over");
    let (now, _) = vectors();
    let zone = ClockZone::Fixed(chrono::FixedOffset::east_opt(0).expect("UTC"));
    let mut model = AccountLimitsPageModel::new(DenseOrder::Underutilization);
    assert!(model.apply(PageMsg::Snapshot(al51_list(now)), now));
    assert!(model.apply(PageMsg::Live, now));
    let order: Vec<String> = project(&model, now, zone)
        .rows
        .iter()
        .map(|row| row.account_id.clone())
        .collect();
    // The rolled 5-hour window paces at its presumed 0 (first); the weekly
    // reset does not deplete its account, paced on its 5-hour window (0.6),
    // ahead of the fresh account's 1.2.
    assert_eq!(
        order,
        ["claude:five-rolled", "claude:weekly-rolled", "claude:fresh"]
    );
    model.toggle_detail(now);
    let view = project(&model, now, zone);
    let (text, _) = frame(&view, 100);
    writeln!(log, "{text}").expect("log");
    let rows = table_lines(&text);
    let row = |id: &str| {
        rows.iter()
            .position(|line| line.contains(id))
            .unwrap_or_else(|| panic!("the {id} row (log: {})", log_path.display()))
    };
    // The rolled 5-hour cell: its reset time; the weekly bar beside it.
    let five = row("claude:five-rolled");
    assert!(rows[five].contains("reset at 11:05"), "{}", rows[five]);
    let weekly = row("claude:weekly-rolled");
    assert!(
        rows[weekly].contains("reset at Mon 09:30"),
        "{}",
        rows[weekly]
    );
    for index in [five, weekly] {
        // Each rolled row keeps exactly one bar (its other window) with its
        // marker, and the rolled cell's ETA line under it is empty: one ETA.
        assert_eq!(rows[index].matches('│').count(), 1, "{}", rows[index]);
    }
    let etas = |line: &str| {
        ["idle", "ok until reset", "limit in ~", "limited"]
            .iter()
            .filter(|eta| line.contains(*eta))
            .count()
    };
    assert_eq!(etas(&rows[weekly + 1]), 1, "{}", rows[weekly + 1]);
    // No presumed share anywhere, in a row or the detail.
    assert!(!text.contains("presumed"), "{text}");
    let zero_share = text
        .split(|c: char| !(c.is_ascii_digit() || c == '%'))
        .any(|token| token == "0%");
    assert!(!zero_share, "no 0 % share:\n{text}");
    // The detail of the rolled 5-hour account: the reset, no share, no counts.
    assert!(
        text.contains("5h: reset 11:05 — not observed since"),
        "{text}"
    );
    assert!(
        !text.contains("42.5 / 50"),
        "the old reading's counts:
{text}"
    );
    assert!(text.contains("Weekly: 40% used"), "{text}");
    // The fresh account keeps both bars.
    let fresh = row("claude:fresh");
    assert_eq!(rows[fresh].matches('│').count(), 2, "{}", rows[fresh]);
    insta::assert_snapshot!("al51_rolled_over_100", text);
}

// ---------------------------------------------------------------------------
// No secret
// ---------------------------------------------------------------------------

/// Invented secret byte strings, one per credential field they are seeded
/// in. None is a real token: each carries the marker `AL43SEED`.
const SECRETS: [&str; 10] = [
    "sk-ant-oat01-AL43SEED-access-0001",
    "sk-ant-ort01-AL43SEED-refresh-0002",
    "sessionKey=AL43SEED-cookie-0003",
    "JBSWY3DPAL43SEEDTOTP0004",
    "ya29.AL43SEED-google-0005",
    "ghp_AL43SEEDcopilot0006",
    "c-al43seed0007",
    "eyJAL43SEED.jwt.0008",
    "AL43SEED-imap-app-password-0009",
    "sk-AL43SEED-apikey-0010",
];

/// The scenario with [`SECRETS`] seeded in every free-text credential field
/// of the codex and Claude accounts: the facts (kind, source, verification,
/// urgency, factor labels and kinds), the summary (its served label and kind,
/// the plan's source), and the vault credentials (id, label, kinds, minting,
/// holder, state, local copy, conflict).
fn seeded_list(now: i64, vectors: &[serde_json::Value]) -> AccountLimitsList {
    let mut list = scenario_list(now, vectors);
    let facts = |secret: usize| ah_rest_api_contract::AccountCredentialFacts {
        device_id: "dev-al43-b".into(),
        signed_in: "signed_in".into(),
        credential_kind: Some(SECRETS[secret].into()),
        access_expires_at_ms: Some(now + HOUR),
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: None,
        session_expires_at_ms: None,
        plan_tier: None,
        last_verified_at_ms: Some(now - HOUR),
        last_verify_result: Some(SECRETS[(secret + 1) % SECRETS.len()].into()),
        refresh_urgency: Some(SECRETS[(secret + 2) % SECRETS.len()].into()),
        factors: vec![ah_rest_api_contract::AccountCredentialFactor {
            kind: SECRETS[3].into(),
            label: SECRETS[8].into(),
            enrolled_at: now - 100 * HOUR,
        }],
        observed_at_ms: now - MINUTE,
        source: SECRETS[(secret + 3) % SECRETS.len()].into(),
    };
    let summary = ah_rest_api_contract::AccountCredentialSummary {
        agent_credential: ah_rest_api_contract::AgentCredentialSummary {
            kind: Some(SECRETS[9].into()),
            label: Some(SECRETS[0].into()),
            device_id: Some("dev-al43-b".into()),
        },
        soft: ah_rest_api_contract::SoftCredentialSummary {
            present: true,
            expires_at_ms: Some(now + 50 * HOUR),
            device_id: Some("dev-al43-b".into()),
        },
        hard: ah_rest_api_contract::HardCredentialSummary {
            factor_kinds: vec!["totp".into(), SECRETS[3].into()],
            factor_count: 2,
        },
        plan_tier_source: Some(SECRETS[2].into()),
    };
    let vault = ah_rest_api_contract::AccountVaultCredential {
        id: SECRETS[6].into(),
        label: SECRETS[1].into(),
        kind: SECRETS[4].into(),
        credential_kind: Some(SECRETS[5].into()),
        state: "active".into(),
        minted_at: Some("2026-10-01T00:00:00Z".into()),
        minted_by: Some(SECRETS[7].into()),
        holder: Some(ah_rest_api_contract::AccountVaultCredentialHolder {
            device: SECRETS[8].into(),
            device_name: Some(SECRETS[9].into()),
            this_device: true,
            serves: "device".into(),
            custody: "held".into(),
            since: "2026-10-01T00:00:00Z".into(),
            handover_from: Some(SECRETS[0].into()),
        }),
        holder_state: None,
        secret_here: true,
        active_here: true,
        local_copy: Some(SECRETS[2].into()),
        in_vault: true,
        conflict: Some(SECRETS[3].into()),
        pool_member: true,
    };
    for account in list.accounts.iter_mut().filter(|account| {
        account.account_id == "codex:banked" || account.account_id == "claude:v01"
    }) {
        account.credentials = (0..4).map(facts).collect();
        account.credential_summary = Some(summary.clone());
        account.vault_credentials = vec![vault.clone()];
    }
    list
}

/// One adaptive layout (AL44 addendum, 2026-11-02;
/// `specs/Account-Limits-Dashboard.md` § "One adaptive layout"): with no row
/// to show, the page keeps its column headers and puts the state's notice
/// under them, at every width; it never draws a bare message instead.
#[test]
fn tui_al44_the_column_headers_stay_in_every_empty_state() {
    let now = 1_800_000_000_000;
    let loading = AccountLimitsPageModel::new(DenseOrder::default());
    let mut failed = AccountLimitsPageModel::new(DenseOrder::default());
    failed.apply(
        PageMsg::ReadFailed("the invented hub could not be read".to_string()),
        now,
    );
    let mut empty = AccountLimitsPageModel::new(DenseOrder::default());
    assert!(empty.apply(
        PageMsg::Snapshot(AccountLimitsList {
            now_ms: now,
            accounts: Vec::new(),
            sync_status: None,
            view: Some(hub_view(now)),
        }),
        now,
    ));
    let cases = [
        (loading, "Reading the account limits…"),
        (
            failed,
            "The account limits could not be read: the invented hub could not be read",
        ),
        (empty, "No accounts."),
    ];
    for (model, notice) in &cases {
        let zone = ClockZone::Fixed(chrono::FixedOffset::east_opt(0).expect("UTC"));
        let view = project(model, now, zone);
        assert_eq!(view.notice.as_deref(), Some(*notice));
        for width in [160, 100, 70] {
            let (text, _) = frame(&view, width);
            let lines: Vec<&str> = text.lines().collect();
            let header = lines
                .iter()
                .position(|line| line.contains("Account") && line.contains("Resets in"))
                .unwrap_or_else(|| panic!("no column headers at {width} for {notice:?}:\n{text}"));
            let below = lines[header + 1..].join(" ");
            let first_words: String =
                notice.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
            assert!(
                below.contains(&first_words),
                "the notice is not under the headers at {width}:\n{text}"
            );
        }
    }
}

#[test]
fn tui_al43_limits_page_frames_carry_no_secret() {
    let (mut log, log_path) = log_file("no_secret");
    let (now, vectors) = vectors();
    let list = seeded_list(now, &vectors);
    let scenario_json = serde_json::json!({ "list": list, "events": [] }).to_string();
    // Vacuity guard: every seeded secret is in the scenario the page reads,
    // and the decoded scenario still holds them in its credential fields.
    for secret in SECRETS {
        assert!(scenario_json.contains(secret), "{secret} is seeded");
    }
    let scenario = Scenario::from_json(&scenario_json).expect("the seeded scenario");
    let decoded = serde_json::to_string(&scenario.list).expect("encode");
    for secret in SECRETS {
        assert!(decoded.contains(secret), "{secret} survives decoding");
    }

    let zone = ClockZone::Fixed(chrono::FixedOffset::east_opt(0).expect("UTC"));
    let fallback = AccountLimitsView {
        origin: "local_fallback".into(),
        hub: Some("hub-al43".into()),
        as_of_ms: Some(now - 4 * MINUTE),
        hub_unreachable_since_ms: Some(now - MINUTE),
        reason: Some("refused".into()),
        scope: Some("own_device".into()),
    };
    let mut frames = 0;
    let mut drawn = BTreeSet::new();
    for order in DenseOrder::ALL {
        for view in [hub_view(now), fallback.clone()] {
            let mut model = model_of(&scenario, now, order);
            assert!(model.apply(PageMsg::View(view), now));
            let rows = project(&model, now, zone).rows.len();
            // Every row's detail open in turn, and none.
            for open in 0..=rows {
                let mut model = model.clone();
                if open < rows {
                    for _ in 0..open {
                        model.move_selection(1, now);
                    }
                    model.toggle_detail(now);
                }
                let page = project(&model, now, zone);
                for width in [160u16, 100, 70] {
                    let (text, _) = frame(&page, width);
                    frames += 1;
                    for secret in SECRETS {
                        assert!(
                            !text.contains(secret)
                                && !text.contains("AL43SEED")
                                && !text.contains("al43seed"),
                            "a seeded secret reached a frame ({order:?}, row {open}, {width} columns; log: {})",
                            log_path.display()
                        );
                    }
                    if open < rows && width == 160 {
                        drawn.insert(page.rows[open].account_id.clone());
                    }
                }
            }
        }
    }
    writeln!(log, "{frames} frames scanned; details opened: {drawn:?}").expect("log");
    assert!(
        drawn.contains("codex:banked") && drawn.contains("claude:v01"),
        "the seeded accounts' details were drawn"
    );
    // The seeded accounts' credential badges were drawn (from the fixed
    // vocabulary), so the scan covered the credential line.
    let mut model = model_of(&scenario, now, DenseOrder::Alphabetical);
    let index = project(&model, now, zone)
        .rows
        .iter()
        .position(|row| row.account_id == "codex:banked")
        .expect("listed");
    for _ in 0..index {
        model.move_selection(1, now);
    }
    model.toggle_detail(now);
    let (text, _) = frame(&project(&model, now, zone), 160);
    assert!(
        text.contains("Credential: credential on dev-al43-b") && text.contains("2FA: TOTP, other"),
        "the badges are drawn from the fixed vocabulary:\n{text}"
    );
}
