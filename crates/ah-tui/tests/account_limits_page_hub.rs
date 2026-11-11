// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone AL43 verification: the `ah tui` limits page follows the hub and
//! marks the fallback (`specs/Account-Limits-Dashboard.md` § "TUI limits
//! page", § "Pull: every display surface from the hub", § "The local
//! fallback copy").
//!
//! `e2e_al43_limits_page_follows_the_hub_and_marks_the_fallback`: the page's
//! model fed by a real `HubViewReader` against a real hub process and real
//! workstation daemons. A reading recorded on daemon A appears on the page
//! within 3 s; stopping the hub puts the fallback line, with the hub's name
//! and the copy's time, in the page's header; restarting it removes it.
//!
//! The page runs as in the terminal: `AccountLimitsPage` with its feed task,
//! `HubAccountLimitsApi` over the reader, the system clock. The reader is the
//! one `ah tui` builds (`ah_cli::credentials::hub_view::display_reader`),
//! assembled from its public parts because this package cannot depend on
//! `ah-cli`: the hub's `[servers.hub]` catalog entry as a `RestHubTransport`
//! with workstation B's own key, and B's local copy read from B's database
//! read-only through the REST server's own readers (`StoreLocalCopy`, the
//! CLI's fallback when no daemon answers).
//!
//! # Mocks
//!
//! None: the hub and both workstations are real `ah` processes, each in a
//! namespace of its own (`ah-cli`'s fleet harness,
//! `crates/ah-cli/tests/common/account_limits_fleet.rs`, included here), with
//! real databases; readings are recorded through the store. The `ah` binary
//! is built by the nextest setup script `build-workspace-bin-ah`
//! (`AH_TEST_WORKSPACE_BIN_ah`), with the workspace test build's features,
//! `account-limits-test-support` among them. Invented accounts, devices and
//! keys only.

#[path = "../../ah-cli/tests/common/account_limits_fleet.rs"]
mod account_limits_fleet;
#[path = "../../ah-cli/tests/common/private_daemon.rs"]
mod private_daemon;

use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use account_limits_fleet::{Hub, Node, now_ms, reading, record, start_workstation};
use ah_account_limits::{ResetBasis, WindowKind};
use ah_account_limits_hub::{
    HubChoice, HubResolution, HubTarget, HubViewReader, ReaderSettings, RestHubTransport,
};
use ah_rest_api_contract::AccountLimitsList;
use ah_tui::account_limits::page::AccountLimitsPage;
use ah_tui::account_limits::prefs::MemoryOrder;
use ah_tui::account_limits::view::render_page;
use ah_tui::account_limits::view_model::{ClockZone, PageView};
use ah_tui::account_limits::{AccountLimitsApi, HubAccountLimitsApi};
use ah_tui::theme::Theme;
use ratatui::{Terminal, backend::TestBackend};

/// The workstations' invented keys, as the hub's named keys know them.
const KEY_A: &str = "al43-invented-key-workstation-a-5d1f";
const KEY_B: &str = "al43-invented-key-workstation-b-c072";
/// The invented device ids.
const DEVICE_A: &str = "a43a0000000000000000000000000001";
const DEVICE_B: &str = "a43b0000000000000000000000000002";
/// The hub's catalog name in B's configuration.
const HUB_NAME: &str = "hub";
const HOUR_MS: i64 = 3_600_000;

fn log_file() -> (std::fs::File, std::path::PathBuf) {
    let dir = std::env::temp_dir().join("ah-tui-account-limits-page-hub");
    std::fs::create_dir_all(&dir).expect("the log directory");
    let path = dir.join(format!("e2e-{}.log", std::process::id()));
    (std::fs::File::create(&path).expect("the log"), path)
}

/// The reader `ah tui` builds on workstation B: the hub `[servers.hub]`
/// names, with B's own key, falling back to B's local copy.
async fn reader_of_b(hub: &Hub, b: &Node) -> HubViewReader {
    let client = ah_rest_client::RestClient::from_url(
        &hub.url(),
        ah_rest_client::AuthConfig::with_api_key(KEY_B.to_string()),
    )
    .expect("a client for the hub");
    let transport = RestHubTransport::new(client).expect("the hub's transport");
    let resolution = HubResolution {
        choice: HubChoice::Hub(HubTarget {
            name: HUB_NAME.to_string(),
            identity: format!("{HUB_NAME}\n{}", hub.url()),
            transport: Arc::new(transport),
        }),
        settings: ReaderSettings {
            hub_timeout: Duration::from_secs(2),
            ..ReaderSettings::default()
        },
    };
    let pool = ah_local_db::connection::open_sqlite_read_only(&b.home().join("daemon.sqlite"))
        .await
        .expect("B's database, read-only");
    let local = ah_rest_server::account_limits::relay::StoreLocalCopy::new(
        pool,
        Some(account_limits_fleet::credentials_of(b.home())),
        Some(DEVICE_B.to_string()),
        Some(HUB_NAME.to_string()),
    );
    HubViewReader::new(
        Arc::new(move || resolution.clone()),
        Arc::new(local),
        Arc::new(|| chrono::Utc::now().timestamp_millis()),
    )
}

/// The page's frame at 120 columns.
fn frame(view: &PageView) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).expect("a terminal");
    terminal
        .draw(|frame| render_page(view, frame.area(), frame.buffer_mut(), &Theme::default()))
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether the page's model lists a window of `account_id` that `device`
/// observed at `used` percent.
fn page_lists(page: &AccountLimitsPage, account_id: &str, device: &str, used: f64) -> bool {
    page.model()
        .accounts_in_order(now_ms())
        .iter()
        .filter(|account| account.account_id == account_id)
        .flat_map(|account| account.windows.iter())
        .any(|window| {
            window.device_id == device
                && window.used_percent.is_some_and(|value| (value - used).abs() < 1e-9)
        })
}

/// Pump `page` (as the dashboard's tick does) until `done` holds, within
/// `within`, or fail with `what`, the page's state and the processes' logs.
async fn pump_until(
    page: &mut AccountLimitsPage,
    what: &str,
    within: Duration,
    logs: &[&Node],
    done: impl Fn(&AccountLimitsPage) -> bool,
) {
    let started = Instant::now();
    loop {
        page.pump();
        if done(page) {
            return;
        }
        if started.elapsed() > within {
            let logs: Vec<String> = logs.iter().map(|node| node.logs()).collect();
            panic!(
                "timed out after {within:?} waiting until {what}\npage: {:?}\nframe:\n{}\n{}",
                page.model(),
                frame(page.view()),
                logs.join("\n=== next ===\n")
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn lists_reading(list: &AccountLimitsList, account_id: &str, device: &str, used: f64) -> bool {
    list.accounts
        .iter()
        .filter(|account| account.account_id == account_id)
        .flat_map(|account| account.windows.iter())
        .any(|window| {
            window.device_id == device
                && window.used_percent.is_some_and(|value| (value - used).abs() < 1e-9)
        })
}

fn fresh(
    device: &str,
    account_id: &str,
    used: f64,
    seed: &str,
) -> ah_account_limits::WindowObservation {
    let now = now_ms();
    reading(
        device,
        account_id,
        WindowKind::Rolling5h,
        used,
        now - 1_000,
        now + 2 * HOUR_MS,
        ResetBasis::Absolute,
        seed,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al43_limits_page_follows_the_hub_and_marks_the_fallback() {
    let (mut log, log_path) = log_file();
    let mut hub = Hub::start(
        &[("workstation-a", KEY_A), ("workstation-b", KEY_B)],
        Vec::new(),
        &[],
    )
    .await;
    let a = start_workstation(
        "al43-a-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        account_limits_fleet::claude_accounts(&["work-a"]),
        &[],
    )
    .await;
    let b = start_workstation(
        "al43-b-",
        &hub.url(),
        KEY_B,
        DEVICE_B,
        0,
        account_limits_fleet::claude_accounts(&["work-a", "work-b"]),
        &[],
    )
    .await;

    // B's own reading, and the hub holding it, so the local copy has a row
    // of B's when the hub goes away.
    record(
        &b,
        &fresh(DEVICE_B, "claude:work-b", 22.0, "al43-b"),
        now_ms(),
    )
    .await;
    account_limits_fleet::wait_until(
        "the hub holds B's reading",
        &[&hub.node, &a, &b],
        || async { lists_reading(&hub.list(KEY_B).await, "claude:work-b", DEVICE_B, 22.0) },
    )
    .await;

    // The page, as `ah tui` opens it on B.
    let api: Arc<dyn AccountLimitsApi> =
        Arc::new(HubAccountLimitsApi::new(reader_of_b(&hub, &b).await));
    let mut page = AccountLimitsPage::open(
        api,
        Arc::new(MemoryOrder::default()),
        ClockZone::Local,
        Arc::new(|| chrono::Utc::now().timestamp_millis()),
    );
    pump_until(
        &mut page,
        "the page shows the hub's view, live",
        Duration::from_secs(30),
        &[&hub.node, &a, &b],
        |page| {
            page.view().view_line.text == format!("Fleet view from hub {HUB_NAME} · live")
                && page_lists(page, "claude:work-b", DEVICE_B, 22.0)
        },
    )
    .await;
    let shown = frame(page.view());
    writeln!(log, "hub view:\n{shown}").expect("log");
    assert!(
        !page.view().view_line.warning,
        "the hub's view is the quiet line"
    );
    assert!(
        shown.contains("claude:work-a") && shown.contains("claude:work-b"),
        "{shown}"
    );

    // A reading recorded on daemon A appears on B's page within 3 s: A pushes
    // it to the hub, and the hub's stream carries it to the page.
    let recorded = Instant::now();
    record(
        &a,
        &fresh(DEVICE_A, "claude:work-a", 63.0, "al43-a-63"),
        now_ms(),
    )
    .await;
    let left = Duration::from_secs(3).saturating_sub(recorded.elapsed());
    pump_until(
        &mut page,
        "A's reading is on the page within 3 s",
        left,
        &[&hub.node, &a, &b],
        |page| page_lists(page, "claude:work-a", DEVICE_A, 63.0),
    )
    .await;
    writeln!(
        log,
        "A's reading on the page after {:?}",
        recorded.elapsed()
    )
    .expect("log");

    // Stop the hub: the page's header becomes the fallback line, naming the
    // hub and the copy's time, in the warning style; the rows are B's copy.
    hub.node.stop();
    pump_until(
        &mut page,
        "the fallback line is in the header",
        Duration::from_secs(20),
        &[&hub.node, &a, &b],
        |page| {
            page.view().view_line.warning
                && page.model().view().is_some_and(|view| view.origin == "local_fallback")
        },
    )
    .await;
    let view = page.model().view().cloned().expect("a view");
    let since = ClockZone::Local.clock(view.hub_unreachable_since_ms.expect("since"), now_ms());
    let line = page.view().view_line.text.clone();
    let shown = frame(page.view());
    writeln!(log, "fallback:\n{shown}").expect("log");
    assert!(
        line.starts_with(&format!(
            "Hub {HUB_NAME} unreachable since {since}; showing this device's"
        )),
        "the hub's name and when it went away: {line} (log: {})",
        log_path.display()
    );
    match view.as_of_ms {
        Some(as_of) => {
            let copy_time = ClockZone::Local.clock(as_of, now_ms());
            assert!(
                line.contains(&format!("as of {copy_time}")),
                "the copy's time: {line}"
            );
        }
        None => panic!("B's copy merged the hub's rows before the outage: {view:?}"),
    }
    assert!(
        shown.contains(&format!("⚠ {line}")),
        "the header draws the line with the ⚠:\n{shown}"
    );
    assert!(
        !shown.contains("Fleet view from hub"),
        "never the hub's words:\n{shown}"
    );
    assert!(
        page_lists(&page, "claude:work-b", DEVICE_B, 22.0),
        "B's copy is listed"
    );

    // Restart the hub on the same port and database: the line goes, within
    // the reader's re-probe backoff (1 s doubling to 30 s).
    hub.spawn().await;
    pump_until(
        &mut page,
        "the hub's line is back",
        Duration::from_secs(45),
        &[&hub.node, &a, &b],
        |page| {
            !page.view().view_line.warning
                && page.view().view_line.text == format!("Fleet view from hub {HUB_NAME} · live")
        },
    )
    .await;
    let shown = frame(page.view());
    writeln!(log, "hub again:\n{shown}").expect("log");
    assert!(
        !shown.contains('⚠') && !shown.contains("unreachable"),
        "{shown}"
    );
    assert!(
        page_lists(&page, "claude:work-a", DEVICE_A, 63.0),
        "the hub's rows again"
    );
    drop(page);
}
