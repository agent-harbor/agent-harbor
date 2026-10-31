// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah account-limits`'s table: the WebUI dashboard's **dense table** on the
//! command line (milestone AL42; `specs/CLI/account-limits.md` § The table;
//! `specs/Account-Limits-Dashboard.md` § WebUI dashboard, "Dense table", and
//! § "Pacing and the underutilization score").
//!
//! The columns are the WebUI's, in its order: ACCOUNT, 5H, WEEKLY, RESETS IN
//! (the time to the 5-hour and the weekly reset), RESETS (the bankable
//! resets, the column the WebUI heads "Resets" since AL44) and DATA. The
//! ideal-burn marker is printed in words, never by colour alone: a 5H or
//! WEEKLY cell reads `42% under` or `61% over`, the used share against
//! `expected_pct` ([`ah_account_limits::expected_fraction`]), and `100% full`
//! for a depleted window.
//!
//! The order is the WebUI's ([`sort_accounts`]), evaluated at the command's
//! clock as the WebUI evaluates it at its render time: by default the 5-hour
//! underutilization score of [`ah_account_limits::pacing`], with the
//! presumed reset of a rolled-over window applied at that clock too, so a
//! watched table re-orders as windows roll over.
//!
//! On a terminal the table is fitted to its width in the WebUI's collapse
//! order: DATA's source goes first, then DATA, then the plan; the windows,
//! the reset times and the reset count stay. Off a terminal every column is
//! printed whole.

use std::cmp::Ordering;

use ah_account_limits::{PacingWindow, WindowKind, WindowStatus};
use ah_rest_api_contract::{AccountLimitWindow, AccountLimits, AccountLimitsList};

use super::status::{
    LimitsSort, NO_DATA_CELL, REFRESHING, awaits_first_observation, banked_resets, reset_phrase,
    short_duration, source_name,
};

/// The headers, in the WebUI's column order.
pub const HEADERS: [&str; 6] = ["ACCOUNT", "5H", "WEEKLY", "RESETS IN", "RESETS", "DATA"];

/// Put `list`'s accounts in `sort`'s order at `now_ms`. `availability` and
/// `provider` are the server's orders and are kept as served; the others
/// are evaluated here. Ties fall to the account id in every order.
pub fn sort_accounts(list: &mut AccountLimitsList, sort: LimitsSort, now_ms: i64) {
    match sort {
        LimitsSort::Availability | LimitsSort::Provider => {}
        LimitsSort::Underutilization => list.accounts.sort_by(|a, b| {
            let (pa, pb) = (pacing_at(a, now_ms), pacing_at(b, now_ms));
            ah_account_limits::pacing_order(&pa, &pb).then_with(|| a.account_id.cmp(&b.account_id))
        }),
        LimitsSort::NearestReset => list.accounts.sort_by(|a, b| {
            let (ra, rb) = (
                pacing_at(a, now_ms).nearest_reset_at_ms,
                pacing_at(b, now_ms).nearest_reset_at_ms,
            );
            none_last(ra, rb).then_with(|| a.account_id.cmp(&b.account_id))
        }),
        LimitsSort::Alphabetical => list.accounts.sort_by(|a, b| a.account_id.cmp(&b.account_id)),
        LimitsSort::Age => list.accounts.sort_by(|a, b| {
            none_last(a.created_at_ms, b.created_at_ms)
                .then_with(|| a.account_id.cmp(&b.account_id))
        }),
    }
}

/// Ascending, with `None` after every value.
fn none_last(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Whether `window` has rolled over at `now_ms`: the server said so, or its
/// reset has passed since it was observed (spec § Staleness and presumed
/// resets). Its share then reads a presumed 0 % with status `unknown`.
fn rolled_over(window: &AccountLimitWindow, now_ms: i64) -> bool {
    window.freshness == "rolled_over"
        || window
            .reset_at_ms
            .is_some_and(|reset| reset <= now_ms && window.observed_at_ms < reset)
}

/// The pacing rules' view of `account`'s windows at `now_ms`, the presumed
/// reset applied (a window this version cannot parse is left out, as the
/// server leaves it out).
fn pacing_windows(account: &AccountLimits, now_ms: i64) -> Vec<PacingWindow<'_>> {
    account
        .windows
        .iter()
        .filter_map(|window| {
            let rolled = rolled_over(window, now_ms);
            Some(PacingWindow {
                kind: WindowKind::parse(&window.window_kind).ok()?,
                scope: &window.scope,
                used_percent: if rolled {
                    Some(0.0)
                } else {
                    window.used_percent
                },
                status: if rolled {
                    WindowStatus::Unknown
                } else {
                    WindowStatus::parse(&window.status).ok()?
                },
                reset_at_ms: window.reset_at_ms,
                window_seconds: window.window_seconds,
            })
        })
        .collect()
}

/// `account`'s pacing at `now_ms` (`ah_account_limits::pacing`).
fn pacing_at(account: &AccountLimits, now_ms: i64) -> ah_account_limits::Pacing {
    ah_account_limits::pacing(&pacing_windows(account, now_ms), now_ms)
}

/// The row detail's 5-hour pace (spec § WebUI dashboard, "Row detail"):
/// `0.40× ideal pace`, `depleted (weekly)`; `None` without a 5-hour reading.
pub fn pace_phrase(account: &AccountLimits, now_ms: i64) -> Option<String> {
    let pacing = pacing_at(account, now_ms);
    match pacing.state {
        ah_account_limits::PacingState::Paced => {
            pacing.score.map(|score| format!("{score:.2}× ideal pace"))
        }
        ah_account_limits::PacingState::Depleted => Some(match pacing.depleted_window {
            Some(WindowKind::Weekly) => "depleted (weekly)".to_string(),
            _ => "depleted (5h)".to_string(),
        }),
        ah_account_limits::PacingState::Unknown => None,
    }
}

/// The account-wide window of `kind`.
fn account_wide<'a>(account: &'a AccountLimits, kind: &str) -> Option<&'a AccountLimitWindow> {
    account
        .windows
        .iter()
        .find(|window| window.window_kind == kind && window.scope.is_empty())
}

/// A 5H or WEEKLY cell: the used share and how it compares with the
/// ideal-burn marker, in words. `—` no data yet, `-` a window the account
/// does not have, `0% (reset, not observed since)` once it rolled over.
pub fn bar_cell(account: &AccountLimits, kind: WindowKind, now_ms: i64) -> String {
    if account.no_limit_source {
        return "-".to_string();
    }
    if awaits_first_observation(account) {
        return NO_DATA_CELL.to_string();
    }
    let Some(window) = account_wide(account, kind.as_str()) else {
        return "-".to_string();
    };
    if rolled_over(window, now_ms) {
        return "0% (reset, not observed since)".to_string();
    }
    let depleted = window.status == "limited"
        || window.used_percent.is_some_and(|used| used.is_finite() && used >= 100.0);
    let Some(used) = window.used_percent.filter(|used| used.is_finite()) else {
        return if depleted {
            "full".to_string()
        } else {
            "?".to_string()
        };
    };
    let used = used.max(0.0);
    if depleted {
        return format!("{used:.0}% full");
    }
    // The ideal-burn marker: the elapsed share, unfloored (spec § Pacing,
    // "The ideal-burn marker"); none without a reset or a length.
    match ah_account_limits::expected_fraction(
        kind,
        window.reset_at_ms,
        window.window_seconds,
        now_ms,
    ) {
        Some(expected) if used <= expected * 100.0 => format!("{used:.0}% under"),
        Some(_) => format!("{used:.0}% over"),
        None => format!("{used:.0}%"),
    }
}

/// RESETS IN: the time to the 5-hour reset, then to the weekly one
/// (`4h40m · 3d6h`); `-` for a side with no reset ahead.
pub fn resets_in_cell(account: &AccountLimits, now_ms: i64) -> String {
    if account.no_limit_source {
        return "-".to_string();
    }
    if awaits_first_observation(account) {
        return NO_DATA_CELL.to_string();
    }
    let ahead = |kind: &str| {
        account_wide(account, kind)
            .and_then(|window| window.reset_at_ms)
            .filter(|reset| *reset > now_ms)
            .map(|reset| short_duration(reset - now_ms))
    };
    match (ahead("rolling_5h"), ahead("weekly")) {
        (None, None) => "-".to_string(),
        (five, weekly) => format!(
            "{} · {}",
            five.unwrap_or_else(|| "-".to_string()),
            weekly.unwrap_or_else(|| "-".to_string())
        ),
    }
}

/// RESETS: the bankable resets by their label (`3 banked`, `1 available`,
/// `next: 18:00`), `?` after an unconfirmed reading (Claude's mapping) and
/// `stale` after a stale one; `—` for a Claude or Codex account whose count
/// was not observed yet and `-` for a provider without the feature.
pub fn resets_cell(account: &AccountLimits, now_ms: i64) -> String {
    match banked_resets(account) {
        Some(banked) => {
            let mut cell = reset_phrase(&banked, &account.limit_provider, now_ms);
            if !banked.confirmed {
                cell.push('?');
            }
            if banked.freshness == "stale" {
                cell.push_str(" stale");
            }
            cell
        }
        None if matches!(
            account.limit_provider.as_str(),
            "anthropic" | "openai-chatgpt"
        ) =>
        {
            NO_DATA_CELL.to_string()
        }
        None => "-".to_string(),
    }
}

/// DATA: the freshness, age and (with `source`) source of the newest
/// reading (`fresh · 2m · api`), `refreshing…` while some device refreshes
/// the account, `no data yet`, or `no limit source`.
pub fn data_cell(account: &AccountLimits, now_ms: i64, source: bool) -> String {
    if account.refreshing.is_some() {
        return REFRESHING.to_string();
    }
    if account.no_limit_source {
        return "no limit source".to_string();
    }
    let Some(newest) = account.windows.iter().max_by_key(|window| window.observed_at_ms) else {
        return super::status::NO_DATA_AVAILABLE.to_string();
    };
    let freshness = if rolled_over(newest, now_ms) {
        "reset since"
    } else {
        match newest.freshness.as_str() {
            "fresh" => "fresh",
            "stale" => "stale",
            "held" => "held",
            _ => "unknown",
        }
    };
    let age = short_duration(now_ms.saturating_sub(newest.observed_at_ms));
    if source {
        format!("{freshness} · {age} · {}", source_name(&newest.source))
    } else {
        format!("{freshness} · {age}")
    }
}

/// ACCOUNT: `<agent>:<name>`, then (with `plan`) the plan when one is known:
/// the subscription's `family · tier` when served, else the plan tier.
pub fn account_cell(account: &AccountLimits, plan: bool) -> String {
    let known = account
        .subscription
        .as_ref()
        .and_then(|subscription| {
            subscription
                .tier
                .as_deref()
                .or(subscription.raw_tier.as_deref())
                .map(|tier| format!("{} · {tier}", subscription.family))
        })
        .or_else(|| account.plan_tier.clone());
    match known {
        Some(known) if plan => format!("{}  {known}", account.account_id),
        _ => account.account_id.clone(),
    }
}

/// What a fitted table keeps, from widest to narrowest (the WebUI's
/// collapse order: DATA's source, then DATA, then the plan).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    plan: bool,
    data: bool,
    source: bool,
}

const LAYOUTS: [Layout; 4] = [
    Layout {
        plan: true,
        data: true,
        source: true,
    },
    Layout {
        plan: true,
        data: true,
        source: false,
    },
    Layout {
        plan: true,
        data: false,
        source: false,
    },
    Layout {
        plan: false,
        data: false,
        source: false,
    },
];

/// The dense table of `list` at `now_ms`, fitted to `width` columns when
/// given (a terminal), else whole. A table that does not fit even in the
/// narrowest layout is printed in it and wraps as the terminal wraps it.
pub fn render(list: &AccountLimitsList, now_ms: i64, width: Option<usize>) -> String {
    if list.accounts.is_empty() {
        return "No accounts.\n".to_string();
    }
    let Some(width) = width else {
        return render_layout(list, now_ms, LAYOUTS[0]);
    };
    for layout in LAYOUTS {
        let text = render_layout(list, now_ms, layout);
        if text.lines().all(|line| line.chars().count() <= width) {
            return text;
        }
    }
    render_layout(list, now_ms, LAYOUTS[LAYOUTS.len() - 1])
}

/// The table in `layout`, columns padded to their widest cell and separated
/// by two spaces, with no trailing blanks.
fn render_layout(list: &AccountLimitsList, now_ms: i64, layout: Layout) -> String {
    let columns = if layout.data {
        HEADERS.len()
    } else {
        HEADERS.len() - 1
    };
    let mut rows: Vec<Vec<String>> =
        vec![HEADERS[..columns].iter().map(|h| h.to_string()).collect()];
    for account in &list.accounts {
        let mut row = vec![
            account_cell(account, layout.plan),
            bar_cell(account, WindowKind::Rolling5h, now_ms),
            bar_cell(account, WindowKind::Weekly, now_ms),
            resets_in_cell(account, now_ms),
            resets_cell(account, now_ms),
        ];
        if layout.data {
            row.push(data_cell(account, now_ms, layout.source));
        }
        rows.push(row);
    }
    let widths: Vec<usize> = (0..columns)
        .map(|column| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0))
        .collect();
    let mut text = String::new();
    for row in rows {
        let mut line = String::new();
        for (column, cell) in row.iter().enumerate() {
            if column > 0 {
                line.push_str("  ");
            }
            line.push_str(cell);
            let pad = widths[column].saturating_sub(cell.chars().count());
            line.extend(std::iter::repeat_n(' ', pad));
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    if list.accounts.iter().any(awaits_first_observation) {
        text.push_str(NO_DATA_FOOTER);
        text.push('\n');
    }
    text
}

/// The footer under a table with an account that has no reading yet (as
/// `ah credentials status`'s, naming this verb's refresh).
pub const NO_DATA_FOOTER: &str = "— no data yet: run a prompt with the account to populate it, \
                                  or `ah account-limits --refresh`";

#[cfg(test)]
mod tests {
    //! The dense table's cells, its order over the shared pacing vectors
    //! (`crates/ah-account-limits/tests/fixtures/pacing/vectors.json`, the
    //! server's and the WebUI view model's), and the collapse order. Pure
    //! functions over contract values: no mock.

    use super::*;
    use ah_rest_api_contract::AccountAvailability;

    /// 2026-10-21T12:00:00Z, the shared vectors' clock.
    const NOW: i64 = 1_792_584_000_000;
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;

    fn window(
        kind: &str,
        used: Option<f64>,
        status: &str,
        reset: Option<i64>,
    ) -> AccountLimitWindow {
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
            window_seconds: None,
            observed_at_ms: NOW - 2 * MINUTE,
            freshness: "fresh".into(),
            source: "provider_api".into(),
            source_detail: None,
            device_id: "dev-al42-invented".into(),
        }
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
            created_at_ms: None,
            vault_credentials: Vec::new(),
            view: None,
        }
    }

    fn list(accounts: Vec<AccountLimits>) -> AccountLimitsList {
        AccountLimitsList {
            now_ms: NOW,
            accounts,
            sync_status: None,
            view: None,
        }
    }

    /// The shared vectors' windows as served windows.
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
                limit_value: None,
                unit: None,
                status: w["status"].as_str().expect("status").into(),
                reset_at_ms: w["reset_at_ms"].as_i64(),
                window_seconds: w["window_seconds"].as_i64(),
                observed_at_ms: w["observed_at_ms"].as_i64().expect("observed"),
                freshness: w["freshness"].as_str().expect("freshness").into(),
                source: "proxy_header".into(),
                source_detail: None,
                device_id: "dev-al42-invented".into(),
            })
            .collect()
    }

    /// The table's default order is the underutilization order of the
    /// shared pacing vectors: the expected states and scores, ascending,
    /// unknown after every score, depleted last, ties by account id.
    #[test]
    #[serial_test::parallel(env)]
    fn the_default_order_is_the_shared_vectors_underutilization_order() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../ah-account-limits/tests/fixtures/pacing/vectors.json"
        ))
        .expect("the shared vectors");
        let now = fixture["now_ms"].as_i64().expect("now_ms");
        let vectors = fixture["vectors"].as_array().expect("vectors");
        let mut accounts = Vec::new();
        let mut expected: Vec<(u8, f64, String)> = Vec::new();
        for (index, vector) in vectors.iter().enumerate() {
            let id = format!("claude:vector-{index:02}");
            let rank = match vector["expected"]["state"].as_str().expect("state") {
                "paced" => 0,
                "unknown" => 1,
                _ => 2,
            };
            let score = vector["expected"]["score"].as_f64().unwrap_or(0.0);
            expected.push((rank, score, id.clone()));
            accounts.push(account(&id, "anthropic", vector_windows(vector)));
        }
        expected
            .sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
        // Reversed, so the server's order cannot pass for the result.
        accounts.reverse();
        let mut listed = list(accounts);
        sort_accounts(&mut listed, LimitsSort::Underutilization, now);
        let order: Vec<&str> = listed.accounts.iter().map(|a| a.account_id.as_str()).collect();
        let want: Vec<&str> = expected.iter().map(|(_, _, id)| id.as_str()).collect();
        assert_eq!(order, want);
    }

    /// The marker in words: at or below the ideal burn `under`, above it
    /// `over`, a depleted window `full`; and the no-data and absent cells.
    #[test]
    #[serial_test::parallel(env)]
    fn the_bars_say_under_over_and_full_in_words() {
        // Two and a half hours into a five-hour window: the marker at 50 %.
        let reset = Some(NOW + 150 * MINUTE);
        let under = account(
            "claude:a",
            "anthropic",
            vec![window("rolling_5h", Some(42.0), "ok", reset)],
        );
        assert_eq!(bar_cell(&under, WindowKind::Rolling5h, NOW), "42% under");
        let at = account(
            "claude:a",
            "anthropic",
            vec![window("rolling_5h", Some(50.0), "ok", reset)],
        );
        assert_eq!(bar_cell(&at, WindowKind::Rolling5h, NOW), "50% under");
        let over = account(
            "claude:a",
            "anthropic",
            vec![window("rolling_5h", Some(61.0), "ok", reset)],
        );
        assert_eq!(bar_cell(&over, WindowKind::Rolling5h, NOW), "61% over");
        let full = account(
            "claude:a",
            "anthropic",
            vec![window("rolling_5h", Some(100.0), "limited", reset)],
        );
        assert_eq!(bar_cell(&full, WindowKind::Rolling5h, NOW), "100% full");
        assert_eq!(bar_cell(&full, WindowKind::Weekly, NOW), "-");
        let none = account("claude:fresh-b", "anthropic", Vec::new());
        assert_eq!(bar_cell(&none, WindowKind::Rolling5h, NOW), NO_DATA_CELL);
        assert_eq!(resets_cell(&none, NOW), NO_DATA_CELL);
        assert_eq!(data_cell(&none, NOW, true), "no data yet");
        let mut rolled = window("rolling_5h", Some(80.0), "ok", Some(NOW - HOUR));
        rolled.observed_at_ms = NOW - 2 * HOUR;
        let rolled = account("claude:a", "anthropic", vec![rolled]);
        assert_eq!(
            bar_cell(&rolled, WindowKind::Rolling5h, NOW),
            "0% (reset, not observed since)"
        );
        assert_eq!(data_cell(&rolled, NOW, true), "reset since · 2h · api");
        let amp = AccountLimits {
            no_limit_source: true,
            ..account("amp:main", "amp", Vec::new())
        };
        assert_eq!(bar_cell(&amp, WindowKind::Rolling5h, NOW), "-");
        assert_eq!(resets_cell(&amp, NOW), "-");
        assert_eq!(data_cell(&amp, NOW, true), "no limit source");
    }

    /// RESETS IN names the 5-hour then the weekly reset; on a narrow
    /// terminal DATA's source goes first, then DATA, then the plan, and the
    /// windows, resets and reset count stay.
    #[test]
    #[serial_test::parallel(env)]
    fn the_table_collapses_in_the_webui_order() {
        let mut work = account(
            "claude:work-a",
            "anthropic",
            vec![
                window(
                    "rolling_5h",
                    Some(5.0),
                    "ok",
                    Some(NOW + 4 * HOUR + 40 * MINUTE),
                ),
                window("weekly", Some(40.0), "ok", Some(NOW + 78 * HOUR)),
            ],
        );
        work.plan_tier = Some("max".into());
        assert_eq!(resets_in_cell(&work, NOW), "4h40m · 3d6h");
        let listed = list(vec![work]);
        let whole = render(&listed, NOW, None);
        assert!(whole.starts_with("ACCOUNT"), "{whole}");
        assert!(whole.contains("claude:work-a  max"), "{whole}");
        assert!(whole.contains("fresh · 2m · api"), "{whole}");
        let widest = whole.lines().map(|line| line.chars().count()).max().expect("lines");
        let no_source = render(&listed, NOW, Some(widest - 1));
        assert!(
            no_source.contains("fresh · 2m") && !no_source.contains("· api"),
            "{no_source}"
        );
        let no_data = render(&listed, NOW, Some(64));
        assert!(
            !no_data.contains("DATA") && no_data.contains("max"),
            "{no_data}"
        );
        let narrowest = render(&listed, NOW, Some(10));
        assert!(!narrowest.contains("max"), "{narrowest}");
        for kept in ["5% under", "40% under", "4h40m · 3d6h", NO_DATA_CELL] {
            assert!(narrowest.contains(kept), "{kept}: {narrowest}");
        }
    }

    /// The other orders: nearest reset (none last), alphabetical, age
    /// (unknown last).
    #[test]
    #[serial_test::parallel(env)]
    fn the_other_orders_follow_the_webui() {
        let soon = account(
            "codex:b",
            "openai-chatgpt",
            vec![window("rolling_5h", Some(10.0), "ok", Some(NOW + HOUR))],
        );
        let later = account(
            "claude:a",
            "anthropic",
            vec![window("weekly", Some(10.0), "ok", Some(NOW + 9 * HOUR))],
        );
        let mut none = account("amp:c", "amp", Vec::new());
        none.created_at_ms = Some(NOW - 100 * HOUR);
        let mut by_reset = list(vec![none.clone(), later.clone(), soon.clone()]);
        sort_accounts(&mut by_reset, LimitsSort::NearestReset, NOW);
        let ids = |l: &AccountLimitsList| {
            l.accounts.iter().map(|a| a.account_id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(ids(&by_reset), ["codex:b", "claude:a", "amp:c"]);
        sort_accounts(&mut by_reset, LimitsSort::Alphabetical, NOW);
        assert_eq!(ids(&by_reset), ["amp:c", "claude:a", "codex:b"]);
        sort_accounts(&mut by_reset, LimitsSort::Age, NOW);
        assert_eq!(ids(&by_reset), ["amp:c", "claude:a", "codex:b"]);
    }
}
