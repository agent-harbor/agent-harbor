// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone AL35 verification: the TUI account-limits page.
//!
//! Drives the page through its public surface — `rows_of`, `key_to_action`,
//! `dispatch_action` and `render_list` — and asserts:
//!
//! * the row projection reads the REST list the way the CLI table does: the
//!   account-wide 5-hour and weekly windows as meters, the rest counted;
//! * a window the provider stated without a used share stays unknown rather
//!   than reading as 0 % (AL-AREQ9, MiniMax);
//! * an account the provider publishes no limits for says so, instead of
//!   showing three dashes (the Kimi Code membership before AL32, and every
//!   `no_limit_source` account);
//! * the source line says where the readings came from, including a server
//!   that could not be reached;
//! * `R` reads again through the API trait, which is the seam AL33 replaces
//!   with the fleet hub.
//!
//! The page never names a transport, so the whole page is tested against the
//! in-memory mock with no daemon, no terminal and no clock.

use std::sync::Arc;

use ah_rest_api_contract::{
    AccountAvailability, AccountLimitWindow, AccountLimits, AccountLimitsList,
    AccountLimitsSyncStatus,
};
use ah_tui::account_limits::{
    AccountLimitsAction, AccountLimitsApi, dispatch_action, key_to_action, render_list, rows_of,
    stubs::MockAccountLimitsApi,
};
use ratatui::{buffer::Buffer, layout::Rect};

const NOW_MS: i64 = 1_800_000_000_000;
const MINUTE_MS: i64 = 60_000;

fn window(kind: &str, scope: &str, used_percent: Option<f64>, status: &str) -> AccountLimitWindow {
    AccountLimitWindow {
        window_kind: kind.to_string(),
        scope: scope.to_string(),
        label: None,
        used_percent,
        used: None,
        limit_value: None,
        unit: None,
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
    let name = account_id.split_once(':').map(|(_, name)| name).unwrap_or(account_id);
    AccountLimits {
        account_id: account_id.to_string(),
        agent: account_id.split_once(':').map(|(agent, _)| agent).unwrap_or("").to_string(),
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
        created_at_ms: None,
        vault_credentials: Vec::new(),
        view: None,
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
                vec![window("rolling_5h", "MiniMax-Text", None, "unknown")],
                false,
            ),
            account("opencode:kimi", "kimi-code", Vec::new(), true),
        ],
        sync_status: Some(AccountLimitsSyncStatus {
            state: "local".to_string(),
            server: None,
            last_sync_at_ms: None,
            unreachable_since_ms: None,
            reason: None,
        }),
        view: None,
    }
}

#[test]
fn the_row_projection_reads_the_account_wide_windows_and_counts_the_rest() {
    let view = rows_of(&list(), NOW_MS);
    assert_eq!(view.rows.len(), 3);

    let claude = &view.rows[0];
    assert_eq!(claude.account_id, "claude:work");
    assert_eq!(claude.provider, "anthropic");
    assert_eq!(claude.five_hour.as_ref().expect("5h").label(), "40%");
    assert_eq!(claude.weekly.as_ref().expect("weekly").label(), "86%");
    // The two per-model windows are counted, not drawn as the account's.
    assert_eq!(claude.other_windows, 2);
    assert_eq!(claude.availability, "now");
    assert_eq!(claude.no_limits, None);
}

/// AL-AREQ9: MiniMax states its total and reset but not how much is spent.
/// The row keeps that unknown; reporting 0 % would be a reading nobody made.
#[test]
fn a_window_without_a_stated_share_stays_unknown() {
    let view = rows_of(&list(), NOW_MS);
    let minimax = &view.rows[1];
    assert_eq!(minimax.provider, "minimax");
    // The one window is per-model, so it is not the account-wide meter.
    assert!(minimax.five_hour.is_none());
    assert!(minimax.weekly.is_none());
    assert_eq!(minimax.other_windows, 1);
    assert_eq!(
        minimax.no_limits, None,
        "it has a reading, just not a share"
    );

    // And an account-wide window with no share renders as a dash, not 0 %.
    let mut bare = list();
    bare.accounts[1].windows = vec![window("rolling_5h", "", None, "unknown")];
    let view = rows_of(&bare, NOW_MS);
    let cell = view.rows[1].five_hour.as_ref().expect("the account-wide window");
    assert_eq!(cell.percent, None);
    assert_eq!(cell.label(), "—");
}

/// An account whose provider publishes nothing says so. The Kimi Code
/// membership was exactly this before AL32 gave it a collector, and every
/// `no_limit_source` account still is.
#[test]
fn an_account_with_no_limit_source_says_why_instead_of_showing_dashes() {
    let view = rows_of(&list(), NOW_MS);
    let kimi = &view.rows[2];
    assert_eq!(kimi.provider, "kimi-code");
    assert_eq!(
        kimi.no_limits,
        Some("the provider publishes no usage limits")
    );

    // An account with a source but nothing read yet is a different state.
    let mut fresh = list();
    fresh.accounts[2].no_limit_source = false;
    let view = rows_of(&fresh, NOW_MS);
    assert_eq!(view.rows[2].no_limits, Some("no reading yet"));
}

#[test]
fn the_source_line_says_where_the_readings_came_from() {
    let view = rows_of(&list(), NOW_MS);
    assert_eq!(view.source_note, "This device's data only (no sync server)");

    let mut synced = list();
    synced.sync_status = Some(AccountLimitsSyncStatus {
        state: "connected".to_string(),
        server: Some("fleet".to_string()),
        last_sync_at_ms: Some(NOW_MS - MINUTE_MS),
        unreachable_since_ms: None,
        reason: None,
    });
    assert_eq!(
        rows_of(&synced, NOW_MS).source_note,
        "Synchronized with fleet"
    );

    let mut down = list();
    down.sync_status = Some(AccountLimitsSyncStatus {
        state: "unreachable".to_string(),
        server: Some("fleet".to_string()),
        last_sync_at_ms: Some(NOW_MS - 60 * MINUTE_MS),
        unreachable_since_ms: Some(NOW_MS - 30 * MINUTE_MS),
        reason: Some("refused".to_string()),
    });
    assert_eq!(
        rows_of(&down, NOW_MS).source_note,
        "Server unreachable (refused); showing this device's last state"
    );

    // A daemon that predates AL16 states nothing either way.
    let mut silent = list();
    silent.sync_status = None;
    assert_eq!(
        rows_of(&silent, NOW_MS).source_note,
        "This device's data only"
    );
}

#[test]
fn availability_reads_as_now_a_wait_or_a_stated_reason() {
    let mut list = list();
    list.accounts[0].availability = AccountAvailability {
        state: "at".to_string(),
        available_at_ms: Some(NOW_MS + 22 * MINUTE_MS),
        reason: None,
        stale: false,
    };
    list.accounts[1].availability = AccountAvailability {
        state: "unknown".to_string(),
        available_at_ms: None,
        reason: Some("signed out".to_string()),
        stale: false,
    };
    let view = rows_of(&list, NOW_MS);
    assert_eq!(view.rows[0].availability, "in 22m");
    assert_eq!(view.rows[1].availability, "unknown (signed out)");
}

/// The key map, and that `R` reads again through the trait AL33 replaces.
#[tokio::test]
async fn refresh_reads_again_through_the_api_seam() {
    let view = rows_of(&list(), NOW_MS);
    let first = view.rows.first();

    assert_eq!(key_to_action('j', first), AccountLimitsAction::SelectNext);
    assert_eq!(key_to_action('k', first), AccountLimitsAction::SelectPrev);
    assert_eq!(key_to_action('R', first), AccountLimitsAction::Refresh);
    assert_eq!(
        key_to_action('\n', first),
        AccountLimitsAction::OpenAccount("claude:work".to_string())
    );
    assert_eq!(key_to_action('z', first), AccountLimitsAction::None);
    // Enter with nothing highlighted opens nothing.
    assert_eq!(key_to_action('\n', None), AccountLimitsAction::None);

    let api: Arc<dyn AccountLimitsApi> = Arc::new(MockAccountLimitsApi::new(list()));
    assert!(dispatch_action(&api, &AccountLimitsAction::Refresh).await.expect("refresh"));
    assert!(!dispatch_action(&api, &AccountLimitsAction::SelectNext).await.expect("select"));
    assert!(
        !dispatch_action(
            &api,
            &AccountLimitsAction::OpenAccount("claude:work".to_string())
        )
        .await
        .expect("open")
    );
}

/// A source that cannot be read is an error the page can show, not a panic
/// and not an empty table pretending there are no accounts.
#[tokio::test]
async fn an_unreachable_source_is_reported() {
    let api: Arc<dyn AccountLimitsApi> = Arc::new(MockAccountLimitsApi::failing(
        "the daemon refused the request",
    ));
    let error = dispatch_action(&api, &AccountLimitsAction::Refresh)
        .await
        .expect_err("the read failed");
    assert_eq!(error, "the daemon refused the request");
}

/// The render is pure and draws what the rows say: the account ids, the
/// provider, the shares, and the no-source sentence rather than dashes.
#[test]
fn the_page_draws_its_rows() {
    let view = rows_of(&list(), NOW_MS);
    let area = Rect::new(0, 0, 100, 8);
    let mut buffer = Buffer::empty(area);
    render_list(&view, 0, area, &mut buffer);

    let drawn: String = buffer
        .content()
        .iter()
        .map(ratatui::buffer::Cell::symbol)
        .collect::<Vec<_>>()
        .join("");
    assert!(drawn.contains("Account limits"), "{drawn}");
    assert!(drawn.contains("This device's data only"), "{drawn}");
    assert!(drawn.contains("claude:work"), "{drawn}");
    assert!(drawn.contains("40%"), "{drawn}");
    assert!(drawn.contains("86%"), "{drawn}");
    assert!(drawn.contains("opencode:kimi"), "{drawn}");
    assert!(
        drawn.contains("publishes no usage limits"),
        "the no-source row says why: {drawn}"
    );

    // An empty list draws the frame and no row, rather than panicking.
    let empty = rows_of(
        &AccountLimitsList {
            now_ms: NOW_MS,
            accounts: Vec::new(),
            sync_status: None,
            view: None,
        },
        NOW_MS,
    );
    let mut buffer = Buffer::empty(area);
    render_list(&empty, 0, area, &mut buffer);
}
