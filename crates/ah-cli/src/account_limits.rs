// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah account-limits`: the account limits dashboard on the command line
//! (milestones AL34 and AL42 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/CLI/account-limits.md`; `specs/Account-Limits-Dashboard.md` § CLI,
//! "`ah account-limits`").
//!
//! **The form is AL34's.** `ah account-limits [ACCOUNT] [OPTIONS]`: no
//! ACCOUNT prints the table, an ACCOUNT the one-account detail, and
//! `ACCOUNT --history <WINDOW>` one window's history. The verb owns no
//! reader: it maps its arguments onto [`StatusOptions`] and calls
//! [`run_status`], the entry point `ah credentials status` calls, so the
//! reading path, the `--json` shape (the REST list with `view`), `--watch`,
//! `--refresh`, the history and the exit statuses are one implementation.
//!
//! **Milestone AL42.** Every form reads the **hub** through the hub-view
//! reader (`credentials::hub_view`, the hub implementation of the seam AL34
//! kept), with `--hub <NAME>`, `--local`, `--no-fallback` and
//! `--hub-timeout`; the local copy, marked on stderr and in `view`, with exit
//! status 3, when the hub cannot be read. The table is the WebUI dashboard's
//! dense table (`credentials::dense_table`): its columns, its default
//! 5-hour underutilization order and its other orders. That is where this
//! verb's table stops being `ah credentials status`'s (Open Question 22);
//! the `--json` shape stays shared.
//!
//! The help text is the command surface of `specs/CLI/account-limits.md`; a
//! test below holds the two to the same synopsis and options.

use anyhow::Result;
use clap::Args;

use crate::config::ConfigResult;
use crate::credentials::hub_view::HubArgs;
use crate::credentials::status::{HistoryRequest, LimitsSort, StatusOptions, run_status};

/// The verb `ah account-limits plan-worth [--json]` (AL-AREQ12). It is read in
/// the account position, which no account id can take: account ids hold `:`.
pub const PLAN_WORTH_VERB: &str = "plan-worth";

/// `ah account-limits [ACCOUNT]`.
#[derive(Debug, Clone, Args)]
pub struct AccountLimitsArgs {
    /// <agent>:<name>, a registry name or an alias (a name several agents
    /// share selects each). No match is an error (exit 1).
    pub account: Option<String>,
    /// Only accounts of this limit provider.
    #[arg(long, value_name = "P")]
    pub provider: Option<String>,
    /// Only accounts of this agent.
    #[arg(long, value_name = "A")]
    pub agent: Option<String>,
    /// The order of the accounts: the WebUI dashboard's orders.
    #[arg(long, value_name = "ORDER", value_enum, default_value_t = LimitsSort::Underutilization)]
    pub sort: LimitsSort,
    /// Keep the view live over the hub's event stream until Ctrl-C; redrawn on
    /// every event and every second. Origin changes are shown as they happen.
    #[arg(long)]
    pub watch: bool,
    /// Machine-readable output: the list ({now_ms, accounts, view}), or one
    /// account in the REST shape with view; with --watch, NDJSON events
    /// {"event": <name>, "data": <payload>}, starting with "snapshot".
    #[arg(long)]
    pub json: bool,
    /// Ask the local daemon to refresh the listed accounts (starting it when
    /// it is not running), wait for each refresh to finish and to reach the
    /// hub (refresh_pushed), then print the hub's view.
    #[arg(long)]
    pub refresh: bool,
    /// The longest wait for --refresh, in seconds.
    #[arg(long, value_name = "N", default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub timeout_seconds: u64,
    /// The hub's stored history of one window of ACCOUNT (requires ACCOUNT; a
    /// name several agents share is refused): 5h (or rolling_5h), weekly,
    /// daily, monthly, per_minute, credits, overage, other.
    #[arg(
        long,
        value_name = "WINDOW",
        requires = "account",
        conflicts_with_all = ["watch", "refresh"]
    )]
    pub history: Option<String>,
    /// With --history: only readings observed since then (90m, 36h, 7d, 2w, or
    /// an RFC 3339 time).
    #[arg(long, value_name = "DURATION|RFC3339", requires = "history")]
    pub since: Option<String>,
    /// With --history: the window's scope (opus, sonnet, ...); the
    /// account-wide window when omitted.
    #[arg(long, value_name = "SCOPE", requires = "history")]
    pub scope: Option<String>,
    /// With --history: at most N rows, the newest.
    #[arg(
        long,
        value_name = "N",
        requires = "history",
        default_value_t = ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_DEFAULT_LIMIT,
        value_parser = clap::value_parser!(i64).range(1..=ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_MAX_LIMIT)
    )]
    pub limit: i64,
    /// The hub and the local copy.
    #[command(flatten)]
    pub hub: HubArgs,
}

impl AccountLimitsArgs {
    /// The options [`run_status`] is called with. Separate from [`Self::run`]
    /// so a test can read it without a hub or a daemon.
    pub fn options(self, now_ms: i64) -> Result<StatusOptions> {
        let history = self
            .history
            .map(|window| {
                HistoryRequest::parse(
                    &window,
                    self.scope,
                    self.since.as_deref(),
                    self.limit,
                    now_ms,
                )
            })
            .transpose()?;
        Ok(StatusOptions {
            account: self.account,
            provider: self.provider,
            agent: self.agent,
            sort: self.sort,
            hub: self.hub,
            dense: true,
            json: self.json,
            watch: self.watch,
            refresh: self.refresh,
            refresh_timeout: std::time::Duration::from_secs(self.timeout_seconds),
            history,
        })
    }

    /// Run the command.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        if self.account.as_deref() == Some(PLAN_WORTH_VERB) {
            return run_plan_worth(config, self.json).await;
        }
        let credentials = crate::credentials::commands::credentials_config_for(config)?;
        let options = self.options(chrono::Utc::now().timestamp_millis())?;
        run_status(&credentials, options).await
    }
}

/// `ah account-limits plan-worth [--json]` (`specs/CLI/account-limits.md`
/// § `ah account-limits plan-worth`): each priced plan's worth a month per
/// model class and speed mode, from the server's
/// `GET /api/v1/account-limits/plan-worth`. A row whose plan-tier mapping is
/// only assumed (a bare `max`, or a label mapped by the provider's own naming
/// of the plan) is marked `assumed tier`, and a prior-state row
/// `unrescaled`, in the table and in the JSON.
async fn run_plan_worth(config: &ConfigResult, json: bool) -> Result<()> {
    use ah_rest_api_contract::PlanWorthList;
    use std::io::Write as _;
    let target = crate::rest_cli::RestTargetArgs::default()
        .client_or_observe_local_daemon(&config.config)
        .await?;
    let list: PlanWorthList = target.get_json("/api/v1/account-limits/plan-worth").await?;
    let mut out = std::io::stdout();
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&list)?)?;
    } else {
        write!(out, "{}", plan_worth_table(&list))?;
    }
    out.flush()?;
    Ok(())
}

/// The plan-worth table's header (`specs/CLI/account-limits.md`
/// § `ah account-limits plan-worth`, "Output").
pub const PLAN_WORTH_HEADER: &str = "ACCOUNT                  PLAN                            CLASS       MODE      STATE                 K USD/WEEK   K 90% INTERVAL   WORTH/MONTH   PRICE/MO  WORTH/$  OBS";

/// The plan-worth listing as text: one line per row, in the server's order.
pub fn plan_worth_table(list: &ah_rest_api_contract::PlanWorthList) -> String {
    let mut out = format!("{PLAN_WORTH_HEADER}\n");
    if list.rows.is_empty() {
        out.push_str("(no priced plan: no account has a priced plan tier)\n");
    }
    for row in &list.rows {
        let plan = if row.assumed_tier {
            format!("{} (assumed tier)", row.plan)
        } else {
            row.plan.clone()
        };
        let state = if row.unrescaled {
            format!("{} (unrescaled)", row.state)
        } else {
            row.state.clone()
        };
        let per_dollar = row
            .worth_per_dollar
            .map_or_else(|| "-".to_string(), |value| format!("{value:.2}"));
        let interval = format!(
            "{:.0}-{:.0}",
            row.k_interval_90_usd.0, row.k_interval_90_usd.1
        );
        out.push_str(&format!(
            "{:<24} {:<31} {:<11} {:<9} {:<21} {:>10.0}   {:<16} {:>11.0}   {:>8.0}  {:>7}  {:>3}\n",
            row.account_id,
            plan,
            row.model_class,
            row.mode,
            state,
            row.k_usd,
            interval,
            row.worth_month_usd,
            row.plan_price_usd_month,
            per_dollar,
            row.observations,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory as _, Parser};

    #[derive(Debug, Parser)]
    #[command(name = "ah account-limits")]
    struct Cli {
        #[command(flatten)]
        limits: AccountLimitsArgs,
    }

    fn parse(args: &[&str]) -> AccountLimitsArgs {
        Cli::parse_from(std::iter::once("ah-account-limits").chain(args.iter().copied())).limits
    }

    const NOW_MS: i64 = 1_800_000_000_000;

    /// The bare verb asks for the whole view from the configured hub, in the
    /// WebUI's default order, in the dense form.
    #[test]
    #[serial_test::parallel(env)]
    fn the_bare_verb_asks_for_the_hubs_view_in_underutilization_order() {
        let options = parse(&[]).options(NOW_MS).expect("options");
        assert_eq!(options.account, None);
        assert_eq!(options.provider, None);
        assert_eq!(options.agent, None);
        assert_eq!(options.sort, LimitsSort::Underutilization);
        assert_eq!(options.hub, HubArgs::default());
        assert!(options.dense);
        assert!(!options.json && !options.watch && !options.refresh);
        assert_eq!(options.refresh_timeout, std::time::Duration::from_secs(120));
        assert!(options.history.is_none());
    }

    /// Every option reaches [`StatusOptions`]: a flag added here and not
    /// mapped shows up as a failure rather than as an ignored argument.
    #[test]
    #[serial_test::parallel(env)]
    fn every_option_is_carried_into_the_shared_options() {
        let options = parse(&[
            "opencode:kimi",
            "--provider",
            "kimi-code",
            "--agent",
            "opencode",
            "--sort",
            "nearest-reset",
            "--json",
            "--watch",
            "--timeout-seconds",
            "7",
            "--hub",
            "hub-b",
            "--no-fallback",
            "--hub-timeout",
            "5s",
        ])
        .options(NOW_MS)
        .expect("options");
        assert_eq!(options.account.as_deref(), Some("opencode:kimi"));
        assert_eq!(options.provider.as_deref(), Some("kimi-code"));
        assert_eq!(options.agent.as_deref(), Some("opencode"));
        assert_eq!(options.sort, LimitsSort::NearestReset);
        assert!(options.json && options.watch);
        assert_eq!(options.refresh_timeout, std::time::Duration::from_secs(7));
        assert_eq!(options.hub.hub.as_deref(), Some("hub-b"));
        assert!(options.hub.no_fallback && !options.hub.local);
        assert_eq!(
            options.hub.hub_timeout,
            Some(std::time::Duration::from_secs(5))
        );
        let local = parse(&["--local"]).options(NOW_MS).expect("options");
        assert!(local.hub.local);
    }

    /// `--history` is parsed by the same `HistoryRequest::parse` the other
    /// verb uses, so a window alias (`5h`) and a relative `--since` mean the
    /// same thing in both.
    #[test]
    #[serial_test::parallel(env)]
    fn history_options_parse_through_the_shared_request() {
        let options = parse(&[
            "claude:work",
            "--history",
            "5h",
            "--since",
            "7d",
            "--scope",
            "opus",
            "--limit",
            "50",
        ])
        .options(NOW_MS)
        .expect("options");
        let history = options.history.expect("a history request");
        assert_eq!(history.window_kind, "rolling_5h");
        assert_eq!(history.scope.as_deref(), Some("opus"));
        assert_eq!(history.limit, 50);
        assert_eq!(history.since_ms, Some(NOW_MS - 7 * 24 * 60 * 60 * 1000));
    }

    /// The guards: history needs an account and excludes the live views,
    /// `--since` without `--history` is refused rather than ignored,
    /// `--local` and `--no-fallback` exclude each other, and `--hub` takes a
    /// catalog name, never a URL (a usage error: exit status 2).
    #[test]
    #[serial_test::parallel(env)]
    fn the_argument_guards_refuse_what_the_spec_refuses() {
        for args in [
            vec!["--history", "weekly"],
            vec!["claude:work", "--history", "weekly", "--watch"],
            vec!["claude:work", "--history", "weekly", "--refresh"],
            vec!["claude:work", "--since", "7d"],
            vec!["claude:work", "--scope", "opus"],
            vec!["--timeout-seconds", "0"],
            vec!["--local", "--no-fallback"],
            vec!["--hub", "https://example.com"],
            vec!["--hub-timeout", "0s"],
            vec!["--sort", "bankable"],
        ] {
            let parsed = Cli::try_parse_from(
                std::iter::once("ah-account-limits").chain(args.iter().copied()),
            );
            let error = parsed.expect_err(&format!("{args:?} must be refused"));
            assert_eq!(error.exit_code(), 2, "{args:?}: a usage error");
        }
    }

    /// The fenced blocks of `specs/CLI/account-limits.md`: the synopsis line
    /// of "## ah account-limits" and every option entry (two leading spaces,
    /// then `--flag`, an optional `<VALUE>`) of that block and of the "Hub
    /// selection and the local copy" block, which every form takes.
    fn spec_blocks() -> (String, Vec<(String, Option<String>)>) {
        let spec = include_str!("../../../specs/CLI/account-limits.md");
        let block_after = |heading: &str| -> String {
            let start = spec.find(heading).unwrap_or_else(|| panic!("{heading} in the spec"));
            let rest = &spec[start..];
            let open = rest.find("```text\n").expect("a text block") + "```text\n".len();
            let close = rest[open..].find("```").expect("the block's end");
            rest[open..open + close].to_string()
        };
        let options = |block: &str| -> Vec<(String, Option<String>)> {
            block
                .lines()
                .filter(|line| line.starts_with("  --"))
                .map(|line| {
                    let mut words = line.split_whitespace();
                    let flag = words.next().expect("a flag").to_string();
                    let value = words
                        .next()
                        .filter(|word| word.starts_with('<') && word.ends_with('>'))
                        .map(|word| word.trim_matches(|c| c == '<' || c == '>').to_string());
                    (flag, value)
                })
                .collect()
        };
        let verb = block_after("\n## ah account-limits\n");
        let hub = block_after("\n## Hub selection and the local copy\n");
        let synopsis = verb.lines().next().expect("the synopsis").trim().to_string();
        let mut all = options(&verb);
        all.extend(options(&hub));
        all.sort();
        // `--json` is in both blocks.
        all.dedup();
        (synopsis, all)
    }

    /// Milestone AL42: the clap help's synopsis and options equal the blocks
    /// in `specs/CLI/account-limits.md`: the same flags, each with the same
    /// value name, the sort orders the spec lists and the defaults it states.
    /// Read from the real `ah` command tree, so the usage line is the one
    /// `ah account-limits --help` prints.
    #[test]
    #[serial_test::parallel(env)]
    fn the_account_limits_help_matches_the_cli_spec() {
        let (synopsis, spec_options) = spec_blocks();
        let (usage, mut help_options, orders, defaults) = crate::on_ah_main_stack(|| {
            let mut root = crate::Cli::command();
            root.build();
            let command = root
                .find_subcommand_mut("account-limits")
                .expect("the account-limits verb")
                .clone();
            let usage = command.clone().render_usage().to_string();
            let options: Vec<(String, Option<String>)> = command
                .get_arguments()
                // `ah`'s global flags are documented once, globally.
                .filter(|argument| !argument.is_global_set())
                .filter_map(|argument| {
                    let long = argument.get_long()?;
                    // Clap's own `--help` and `--version`, on every command.
                    if long == "help" || long == "version" {
                        return None;
                    }
                    let value = argument
                        .get_value_names()
                        .and_then(|names| names.first())
                        .map(|name| name.to_string())
                        .filter(|_| argument.get_action().takes_values());
                    Some((format!("--{long}"), value))
                })
                .collect();
            let orders: Vec<String> = command
                .get_arguments()
                .find(|argument| argument.get_long() == Some("sort"))
                .expect("--sort")
                .get_possible_values()
                .iter()
                .map(|value| value.get_name().to_string())
                .collect();
            let defaults: Vec<(String, String)> = ["sort", "timeout-seconds", "limit"]
                .into_iter()
                .map(|long| {
                    let value = command
                        .get_arguments()
                        .find(|argument| argument.get_long() == Some(long))
                        .and_then(|argument| argument.get_default_values().first())
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (long.to_string(), value)
                })
                .collect();
            (usage, options, orders, defaults)
        });
        // Clap's usage line, without its "Usage: " prefix, is the synopsis.
        let usage = usage.trim_start_matches("Usage:").trim();
        assert_eq!(usage, synopsis, "the synopsis");
        help_options.sort();
        assert_eq!(
            help_options, spec_options,
            "the options and their value names"
        );

        let spec = include_str!("../../../specs/CLI/account-limits.md");
        assert_eq!(
            orders,
            [
                "underutilization",
                "nearest-reset",
                "alphabetical",
                "age",
                "availability",
                "provider"
            ]
        );
        assert!(
            spec.contains(
                "underutilization (default), nearest-reset,\n                                alphabetical, age, availability, provider"
            ),
            "the spec lists the same orders, underutilization the default"
        );
        let defaults: std::collections::BTreeMap<String, String> = defaults.into_iter().collect();
        assert_eq!(defaults["sort"], "underutilization");
        assert_eq!(defaults["timeout-seconds"], "120");
        assert!(spec.contains("(default 120,\n                                1-3600)"));
        assert_eq!(defaults["limit"], "1000");
        assert!(spec.contains("(1-5000, default 1000)"));
    }

    #[test]
    fn plan_worth_is_the_account_position_verb_with_json() {
        let parsed = parse(&["plan-worth", "--json"]);
        assert_eq!(parsed.account.as_deref(), Some(PLAN_WORTH_VERB));
        assert!(parsed.json);
        assert!(!parse(&["claude:work"]).json);
    }

    #[test]
    fn plan_worth_table_marks_the_assumed_tier_and_says_when_no_plan_is_priced() {
        use ah_rest_api_contract::{PlanWorthList, PlanWorthRow};
        let empty = PlanWorthList {
            now_ms: NOW_MS,
            rows: Vec::new(),
        };
        let table = plan_worth_table(&empty);
        assert!(table.starts_with(PLAN_WORTH_HEADER), "{table}");
        assert!(table.contains("no priced plan"));

        let row = |assumed_tier: bool, class: &str, mode: &str, state: &str| PlanWorthRow {
            account_id: "claude:work".into(),
            account_name: "work".into(),
            provider: "anthropic".into(),
            plan: "claude-max".into(),
            assumed_tier,
            mapping_source: "operator decision, 2026-11-15".into(),
            model_class: class.into(),
            mode: mode.into(),
            window: "weekly".into(),
            plan_price_usd_month: 100.0,
            k_usd: 775.0,
            k_interval_90_usd: (520.0, 1316.0),
            state: state.into(),
            unrescaled: state == "prior",
            prior_derived: class == "sonnet",
            observations: 0,
            worth_month_usd: 775.0 * 30.45 / 7.0,
            worth_per_dollar: Some(33.7),
        };
        let listed = plan_worth_table(&PlanWorthList {
            now_ms: NOW_MS,
            rows: vec![
                row(true, "opus", "standard", "prior"),
                row(true, "sonnet", "standard", "prior"),
                row(false, "opus", "fast", "measured"),
            ],
        });
        let lines: Vec<&str> = listed.lines().collect();
        assert_eq!(lines.len(), 4, "{listed}");
        assert!(lines[1].contains("claude-max (assumed tier)"), "{listed}");
        assert!(
            lines[1].contains("opus") && lines[1].contains("standard"),
            "{listed}"
        );
        assert!(lines[1].contains("prior (unrescaled)"), "{listed}");
        assert!(lines[1].contains("520-1316"), "{listed}");
        assert!(lines[1].contains("33.70"), "{listed}");
        assert!(lines[2].contains("sonnet"), "{listed}");
        assert!(!lines[3].contains("assumed tier"), "{listed}");
        assert!(
            lines[3].contains("fast") && lines[3].contains("measured"),
            "{listed}"
        );
        assert!(!lines[3].contains("unrescaled"), "{listed}");
        // Each column starts where the header names it.
        for name in ["PLAN", "CLASS", "MODE", "STATE"] {
            let at = PLAN_WORTH_HEADER.find(name).unwrap();
            assert_ne!(
                &lines[1][at..at + 1],
                " ",
                "{name} starts at column {at}: {listed}"
            );
        }
    }

    /// A `prior` row whose prior was rescaled to the account's cache mix
    /// (milestone M6c) is shown as `prior`, without `(unrescaled)`; the label
    /// follows the row's field, not its state.
    #[test]
    fn a_rescaled_prior_row_has_no_unrescaled_label() {
        use ah_rest_api_contract::{PlanWorthList, PlanWorthRow};
        let row = |unrescaled: bool| PlanWorthRow {
            account_id: "claude:work".into(),
            account_name: "work".into(),
            provider: "anthropic".into(),
            plan: "claude-max".into(),
            assumed_tier: false,
            mapping_source: String::new(),
            model_class: "opus".into(),
            mode: "standard".into(),
            window: "weekly".into(),
            plan_price_usd_month: 100.0,
            k_usd: 900.0,
            k_interval_90_usd: (600.0, 1500.0),
            state: "prior".into(),
            unrescaled,
            prior_derived: false,
            observations: 0,
            worth_month_usd: 900.0 * 30.45 / 7.0,
            worth_per_dollar: Some(39.1),
        };
        let listed = plan_worth_table(&PlanWorthList {
            now_ms: NOW_MS,
            rows: vec![row(false), row(true)],
        });
        let lines: Vec<&str> = listed.lines().collect();
        assert!(
            lines[1].contains("prior") && !lines[1].contains("unrescaled"),
            "{listed}"
        );
        assert!(lines[2].contains("prior (unrescaled)"), "{listed}");
    }

    /// `specs/CLI/account-limits.md` § `ah account-limits plan-worth`: its
    /// synopsis, and its sample output is what the table prints for the row
    /// it shows (Claude Max's weekly prior on a bare `max`).
    #[test]
    fn the_plan_worth_section_of_the_cli_spec_matches_the_table() {
        use ah_rest_api_contract::{PlanWorthList, PlanWorthRow};
        let spec = include_str!("../../../specs/CLI/account-limits.md");
        let start = spec
            .find("\n## ah account-limits plan-worth\n")
            .expect("the plan-worth section");
        let blocks: Vec<&str> = spec[start..]
            .split("```text\n")
            .skip(1)
            .take(2)
            .map(|block| &block[..block.find("```").expect("the block's end")])
            .collect();
        assert_eq!(
            blocks[0].lines().next(),
            Some("ah account-limits plan-worth [--json]")
        );
        let worth = 775.0 * 30.45 / 7.0;
        let table = plan_worth_table(&PlanWorthList {
            now_ms: NOW_MS,
            rows: vec![PlanWorthRow {
                account_id: "claude:work".into(),
                account_name: "work".into(),
                provider: "anthropic".into(),
                plan: "claude-max".into(),
                assumed_tier: true,
                mapping_source: String::new(),
                model_class: "opus".into(),
                mode: "standard".into(),
                window: "weekly".into(),
                plan_price_usd_month: 100.0,
                k_usd: 775.0,
                k_interval_90_usd: (520.0, 1316.0),
                state: "prior".into(),
                unrescaled: true,
                prior_derived: false,
                observations: 0,
                worth_month_usd: worth,
                worth_per_dollar: Some(worth / 100.0),
            }],
        });
        assert_eq!(blocks[1], table, "the spec's sample is the table's output");
    }
}
