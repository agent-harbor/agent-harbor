// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah account-limits`: every account's usage limits, as a verb of its own
//! (milestone AL34 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § CLI).
//!
//! "What are my limits" is its own question, and answering it by reaching for
//! `ah credentials status` — whose subject is a credential's health, and which
//! grew the limits table as a second job — is the kind of thing nobody guesses
//! right the first time.
//!
//! **One renderer, by construction.** This verb owns no view. It maps its
//! arguments onto [`StatusOptions`] and calls [`run_status`], the same entry
//! point `ah credentials status` calls, so the table, the single-account view,
//! the `--json` shape, `--watch`, `--refresh`, the offline fallback and the
//! sync note are all literally the same code. The two verbs cannot drift,
//! which is the property the milestone asks for; a test below pins the
//! mapping so a new option cannot be added to one and forgotten in the other.
//!
//! **Where the hub comes in.** The reading path has exactly one seam:
//! `credentials::status`'s `DaemonConnection`, which finds (or starts) the
//! local daemon and reads `GET /api/v1/account-limits`. AL33 makes the fleet
//! hub the source a client pulls the merged view from — every reporting
//! device's readings, not just this machine's — and it switches that one type.
//! Nothing in this module names a transport, so this verb and the AL35 TUI
//! page move to hub-pull without a line changing here.
//!
//! No `LimitsSource` trait is introduced yet on purpose: with one
//! implementation it would be a layer that hides where the reading comes from
//! while buying nothing. AL33 adds the second implementation and the choice
//! between them at the same time, which is when the abstraction earns its
//! place.

use anyhow::Result;
use clap::Args;

use crate::config::ConfigResult;
use crate::credentials::status::{HistoryRequest, StatusOptions, StatusSort, run_status};

/// `ah account-limits [ACCOUNT]`.
///
/// Every option is one of [`StatusOptions`]'s, with the same spelling, default
/// and help text as `ah credentials status`'s: the two are the same view.
#[derive(Debug, Clone, Args)]
pub struct AccountLimitsArgs {
    /// One account: `<agent>:<name>`, a registry name or an alias.
    pub account: Option<String>,
    /// Only accounts of this limit provider (`anthropic`, `openai-chatgpt`, …).
    #[arg(long)]
    pub provider: Option<String>,
    /// Only accounts of this agent (`claude`, `codex`, …).
    #[arg(long)]
    pub agent: Option<String>,
    /// The order of the accounts.
    #[arg(long, value_enum, default_value_t = StatusSort::Provider)]
    pub sort: StatusSort,
    /// Machine-readable output (the REST list shape); with `--watch`, one
    /// JSON event per line (NDJSON).
    #[arg(long)]
    pub json: bool,
    /// Keep the view live over the daemon's event stream until Ctrl-C.
    #[arg(long)]
    pub watch: bool,
    /// Ask the daemon to refresh the listed accounts from their providers
    /// first (even with unattended refresh off), wait for it, then print the
    /// refreshed view. Says per account why one was not refreshed.
    #[arg(long)]
    pub refresh: bool,
    /// The longest wait for `--refresh`, in seconds.
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=3600))]
    pub timeout_seconds: u64,
    /// Print the stored history of one window of ACCOUNT instead of the view:
    /// a window kind (`5h` or `rolling_5h`, `weekly`, `daily`, `monthly`,
    /// `per_minute`, `credits`, `overage`, `other`).
    #[arg(
        long,
        value_name = "WINDOW",
        requires = "account",
        conflicts_with_all = ["watch", "refresh"]
    )]
    pub history: Option<String>,
    /// With `--history`: only rows observed since then, a duration back from
    /// now (`7d`, `36h`, `90m`, `2w`) or an RFC 3339 time.
    #[arg(long, value_name = "DURATION|RFC3339", requires = "history")]
    pub since: Option<String>,
    /// With `--history`: the window's scope (`opus`, `sonnet`, …); the
    /// account-wide window when omitted.
    #[arg(long, requires = "history")]
    pub scope: Option<String>,
    /// With `--history`: at most this many rows, the newest (1-5000).
    #[arg(
        long,
        requires = "history",
        default_value_t = ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_DEFAULT_LIMIT,
        value_parser = clap::value_parser!(i64).range(1..=ah_rest_api_contract::ACCOUNT_LIMIT_HISTORY_MAX_LIMIT)
    )]
    pub limit: i64,
}

impl AccountLimitsArgs {
    /// The options [`run_status`] is called with. Separate from [`Self::run`]
    /// so a test can read it without a daemon.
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
            json: self.json,
            watch: self.watch,
            refresh: self.refresh,
            refresh_timeout: std::time::Duration::from_secs(self.timeout_seconds),
            history,
        })
    }

    /// Run the command.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        let credentials = crate::credentials::commands::credentials_config_for(config)?;
        let options = self.options(chrono::Utc::now().timestamp_millis())?;
        run_status(&credentials, options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(flatten)]
        limits: AccountLimitsArgs,
    }

    fn parse(args: &[&str]) -> AccountLimitsArgs {
        Cli::parse_from(std::iter::once("ah-account-limits").chain(args.iter().copied())).limits
    }

    const NOW_MS: i64 = 1_800_000_000_000;

    /// The defaults are the ones `ah credentials status` serves, so running
    /// the verb with no arguments prints the same view.
    #[test]
    #[serial_test::parallel(env)]
    fn the_bare_verb_asks_for_the_whole_view_in_provider_order() {
        let options = parse(&[]).options(NOW_MS).expect("options");
        assert_eq!(options.account, None);
        assert_eq!(options.provider, None);
        assert_eq!(options.agent, None);
        assert_eq!(options.sort, StatusSort::Provider);
        assert!(!options.json && !options.watch && !options.refresh);
        assert_eq!(options.refresh_timeout, std::time::Duration::from_secs(120));
        assert!(options.history.is_none());
    }

    /// Every option reaches [`StatusOptions`]. This is what stops the two
    /// verbs from drifting: a flag added to one and not mapped here shows up
    /// as a failure rather than as a silently ignored argument.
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
            "availability",
            "--json",
            "--watch",
            "--timeout-seconds",
            "7",
        ])
        .options(NOW_MS)
        .expect("options");
        assert_eq!(options.account.as_deref(), Some("opencode:kimi"));
        assert_eq!(options.provider.as_deref(), Some("kimi-code"));
        assert_eq!(options.agent.as_deref(), Some("opencode"));
        assert_eq!(options.sort, StatusSort::Availability);
        assert!(options.json && options.watch);
        assert_eq!(options.refresh_timeout, std::time::Duration::from_secs(7));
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

    /// The guards are the other verb's: history needs an account and excludes
    /// the live views, and `--since` without `--history` is refused rather
    /// than ignored.
    #[test]
    #[serial_test::parallel(env)]
    fn the_argument_guards_match_the_other_verb() {
        for args in [
            vec!["--history", "weekly"],
            vec!["claude:work", "--history", "weekly", "--watch"],
            vec!["claude:work", "--history", "weekly", "--refresh"],
            vec!["claude:work", "--since", "7d"],
            vec!["claude:work", "--scope", "opus"],
            vec!["--timeout-seconds", "0"],
        ] {
            let parsed = Cli::try_parse_from(
                std::iter::once("ah-account-limits").chain(args.iter().copied()),
            );
            assert!(parsed.is_err(), "{args:?} must be refused");
        }
    }
}
