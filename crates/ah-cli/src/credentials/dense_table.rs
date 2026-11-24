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
//! The rules themselves (the order, the bar's reading of the marker, the
//! reset, bankable-reset and freshness cells) are
//! [`ah_account_limits_hub::dense`]'s, which the `ah tui` limits page reads
//! too (milestone AL43), so both terminal surfaces say the same thing about
//! the same account; this module lays them out as text columns.
//!
//! On a terminal the table is fitted to its width in the WebUI's collapse
//! order: DATA's source goes first, then DATA, then the plan; the windows,
//! the reset times and the reset count stay. Off a terminal every column is
//! printed whole.

use ah_account_limits::WindowKind;
use ah_account_limits_hub::dense::{self, BarCell, DenseOrder};
use ah_rest_api_contract::{AccountLimits, AccountLimitsList};

use super::status::{
    LimitsSort, NO_DATA_CELL, awaits_first_observation, friendly_local_clock, local_clock,
};

pub use ah_account_limits_hub::dense::{data_cell, pace_phrase, resets_in_cell};

/// The headers, in the WebUI's column order.
pub const HEADERS: [&str; 6] = ["ACCOUNT", "5H", "WEEKLY", "RESETS IN", "RESETS", "DATA"];

impl From<LimitsSort> for DenseOrder {
    fn from(sort: LimitsSort) -> Self {
        match sort {
            LimitsSort::Underutilization => DenseOrder::Underutilization,
            LimitsSort::NearestReset => DenseOrder::NearestReset,
            LimitsSort::Alphabetical => DenseOrder::Alphabetical,
            LimitsSort::Age => DenseOrder::Age,
            LimitsSort::Availability => DenseOrder::Availability,
            LimitsSort::Provider => DenseOrder::Provider,
        }
    }
}

/// Put `list`'s accounts in `sort`'s order at `now_ms`. `availability` is
/// the server's order and is kept as served; the others are evaluated here
/// ([`dense::sort_accounts`]). `provider` is asked of the server too, and
/// evaluated again here since milestone AL45: its order within a provider
/// reads the windows (the depleted groups by their reset, then the weekly
/// remaining share), so a watched table re-orders as windows change, and a
/// hub that predates AL45 (by provider, then id) reads as a current one
/// does. Ties fall to the account id in every order.
pub fn sort_accounts(list: &mut AccountLimitsList, sort: LimitsSort, now_ms: i64) {
    match sort {
        LimitsSort::Availability => {}
        evaluated => dense::sort_accounts(&mut list.accounts, evaluated.into(), now_ms),
    }
}

/// A 5H or WEEKLY cell: the used share and how it compares with the
/// ideal-burn marker, in words. `—` no data yet, `-` a window the account
/// does not have, and `reset at 14:05` (its reset time only, in the local
/// zone) once it rolled over (milestone AL51).
pub fn bar_cell(account: &AccountLimits, kind: WindowKind, now_ms: i64) -> String {
    let bar = match dense::bar_of(account, kind, now_ms) {
        BarCell::Absent => return "-".to_string(),
        BarCell::NoData => return NO_DATA_CELL.to_string(),
        // Milestone AL48: a verified account with no 5-hour limit.
        BarCell::NoFiveHourCap => return dense::NO_FIVE_HOUR_CAP.to_string(),
        BarCell::RolledOver { reset_at_ms } => {
            return dense::rolled_over_cell(reset_at_ms, now_ms, &friendly_local_clock);
        }
        BarCell::Bar(bar) => bar,
    };
    let Some(used) = bar.used_percent else {
        return if bar.depleted {
            "full".to_string()
        } else {
            "?".to_string()
        };
    };
    match bar.pace.word() {
        // The marker unknown (no reset or no length): the share alone.
        Some(word) => format!("{used:.0}% {word}"),
        None => format!("{used:.0}%"),
    }
}

/// RESETS: [`dense::resets_cell`] with the command's local clock times.
pub fn resets_cell(account: &AccountLimits, now_ms: i64) -> String {
    dense::resets_cell(account, now_ms, &local_clock)
}

/// ACCOUNT: `<agent>:<name>`, then (with `plan`) the plan when one is known
/// ([`dense::plan_label`]).
pub fn account_cell(account: &AccountLimits, plan: bool) -> String {
    match dense::plan_label(account) {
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

/// The placeholder line of a list without accounts, under the headers.
pub const NO_ACCOUNTS_LINE: &str = "No accounts.";

/// The dense table of `list` at `now_ms`, fitted to `width` columns when
/// given (a terminal), else whole. A table that does not fit even in the
/// narrowest layout is printed in it and wraps as the terminal wraps it.
///
/// One adaptive layout (`specs/Account-Limits-Dashboard.md` § WebUI
/// dashboard, "One adaptive layout"; the operator's principle of
/// 2026-11-02): a list without accounts is the same table, its header line
/// printed and [`NO_ACCOUNTS_LINE`] in the rows' place, as the WebUI and the
/// `ah tui` page draw it; never a different output.
pub fn render(list: &AccountLimitsList, now_ms: i64, width: Option<usize>) -> String {
    let mut text = fitted(list, now_ms, width);
    if list.accounts.is_empty() {
        text.push_str(NO_ACCOUNTS_LINE);
        text.push('\n');
    }
    text
}

/// The table in the widest layout that fits `width` (see [`render`]).
fn fitted(list: &AccountLimitsList, now_ms: i64, width: Option<usize>) -> String {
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
    use ah_rest_api_contract::{AccountAvailability, AccountLimitWindow};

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
            runway: None,
            five_hour_limit: None,
            plan: None,
            created_at_ms: None,
            vault_credentials: Vec::new(),
            view: None,
            latest_binding: None,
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
            // Since AL45 weekly-depleted before 5-hour-depleted: each vector
            // has one depleted window, so `depleted_window` names the group.
            let rank = match (
                vector["expected"]["state"].as_str().expect("state"),
                vector["expected"]["depleted_window"].as_str(),
            ) {
                ("paced", _) => 0,
                ("unknown", _) => 1,
                (_, Some("weekly")) => 2,
                _ => 3,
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
        // Milestone AL51: the reset time only, no presumed share.
        assert_eq!(
            bar_cell(&rolled, WindowKind::Rolling5h, NOW),
            format!("reset at {}", friendly_local_clock(NOW - HOUR, NOW))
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

    /// One adaptive layout (AL44 addendum): a list without accounts keeps
    /// the header line, at every width, with the placeholder under it.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al44_an_empty_list_keeps_the_header_line() {
        let empty = list(Vec::new());
        assert_eq!(
            render(&empty, NOW, None),
            "ACCOUNT  5H  WEEKLY  RESETS IN  RESETS  DATA\nNo accounts.\n"
        );
        let narrow = render(&empty, NOW, Some(40));
        assert_eq!(
            narrow,
            "ACCOUNT  5H  WEEKLY  RESETS IN  RESETS\nNo accounts.\n"
        );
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

    /// AL45: `provider` is evaluated here too, so a list a hub served by
    /// provider and then id (before AL45) prints with each provider's
    /// weekly-depleted accounts first, by their weekly reset.
    #[test]
    #[serial_test::parallel(env)]
    fn test_al45_the_provider_order_is_evaluated_at_the_commands_clock() {
        let weekly_out = |reset| vec![window("weekly", Some(100.0), "limited", Some(reset))];
        // As an older hub serves them: by provider, then id.
        let mut listed = list(vec![
            account("claude:a-late", "anthropic", weekly_out(NOW + 50 * HOUR)),
            account(
                "claude:b-fresh",
                "anthropic",
                vec![window("weekly", Some(10.0), "ok", Some(NOW + 9 * HOUR))],
            ),
            account("claude:c-soon", "anthropic", weekly_out(NOW + 2 * HOUR)),
            account(
                "codex:a",
                "openai-chatgpt",
                vec![window("weekly", Some(60.0), "ok", None)],
            ),
            account(
                "codex:b",
                "openai-chatgpt",
                vec![window("weekly", Some(20.0), "ok", None)],
            ),
        ]);
        sort_accounts(&mut listed, LimitsSort::Provider, NOW);
        let ids: Vec<&str> = listed.accounts.iter().map(|a| a.account_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "claude:c-soon",
                "claude:a-late",
                "claude:b-fresh",
                "codex:b",
                "codex:a"
            ]
        );
        // `availability` stays the server's order.
        let mut served = list(vec![
            account("codex:z", "openai-chatgpt", Vec::new()),
            account("claude:a", "anthropic", Vec::new()),
        ]);
        sort_accounts(&mut served, LimitsSort::Availability, NOW);
        assert_eq!(served.accounts[0].account_id, "codex:z");
    }
}
