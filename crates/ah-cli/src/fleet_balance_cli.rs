// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah fleet balance` (`specs/CLI/fleet.md` § `ah fleet balance`, and its
//! choices of 2026-12-13; milestone FBAL-M4): the balance of each capacity
//! pool from `GET /api/v1/fleet/balance`
//! ([`ah_rest_api_contract::fleet_balance`]).
//!
//! Without `--server` or `AH_API_BASE_URL` (which `ah` sets from
//! `--api-base-url`) it asks this machine's daemon, which computes the
//! balance, whatever hub the configuration or the other variables name
//! ([`FleetBalanceArgs::target`]). The route is a data endpoint of the
//! `account-limits` source, so the command presents a GUI token minted over
//! the daemon's control socket (`crate::data_access_cmd::DaemonUiClient`), as
//! `ah audit data-sources` does. With a server it asks that server, with the
//! credential `--server` resolves to everywhere, or `--api-key` /
//! `--bearer-token`.
//!
//! Exit status ([`FleetBalanceExit`]): 0 on success, 2 for usage errors
//! (conflicting credential flags, a server that is neither an http(s) URL nor
//! a catalog name, a `--pool` the snapshot does not know), 3 when the server does not compute the balance (`501`),
//! 4 when it cannot be reached (the connection failed), 5 when it refuses the
//! caller (`401`, `403`, or its credential cannot be renewed), and 1 for any
//! other failure.

use std::fmt::Write as _;

use ah_rest_api_contract::fleet_balance::{
    ANY_POOL, BalanceDetail, DETAIL_ACCOUNTS, DETAIL_EXECUTORS, DETAIL_QUERY, FLEET_BALANCE_PATH,
    FleetBalanceSnapshot, OperatorBlock, PerishableSurplus, PoolBalance,
};
use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::Value;

use crate::config::ConfigResult;
use crate::rest_cli::{CredentialRenewalFailed, RestTarget, RestTargetArgs};
use crate::server_access::ServerAccessContext;

/// Success.
pub const EXIT_OK: i32 = 0;
/// A failure that is none of the below.
pub const EXIT_FAILED: i32 = 1;
/// A usage error.
pub const EXIT_USAGE: i32 = 2;
/// The server does not compute the balance (`501`).
pub const EXIT_NOT_COMPUTED: i32 = 3;
/// The server cannot be reached.
pub const EXIT_UNREACHABLE: i32 = 4;
/// The server refuses the caller (`401`, `403`).
pub const EXIT_REFUSED: i32 = 5;

/// How `ah fleet balance` ended, when not with success: the exit status and
/// what to say on stderr.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct FleetBalanceExit {
    /// The exit status.
    pub code: i32,
    /// The message.
    pub message: String,
}

impl FleetBalanceExit {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Where `ah fleet balance` sends its request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BalanceTarget {
    /// This machine's daemon, which computes the balance, asked with a GUI
    /// token minted over its control socket.
    LocalDaemon,
    /// The server `AH_API_BASE_URL` (`--api-base-url`), `--server` or its
    /// synonym `--remote-server` names: a `[servers.<name>]` catalog name or
    /// an http(s) URL.
    Server(String),
}

/// `ah fleet`.
#[derive(Args, Clone, Debug)]
pub struct FleetArgs {
    #[command(subcommand)]
    pub command: FleetCommands,
}

/// Subcommands under `ah fleet`.
#[derive(Subcommand, Clone, Debug)]
pub enum FleetCommands {
    /// The balance of inference, compute, backlog and operator capacity per
    /// capacity pool (`specs/CLI/fleet.md` § `ah fleet balance`).
    Balance(FleetBalanceArgs),
}

impl FleetArgs {
    /// Runs the subcommand.
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        match self.command {
            FleetCommands::Balance(args) => args.run(config).await,
        }
    }
}

/// `ah fleet balance`.
#[derive(Args, Clone, Debug, Default)]
pub struct FleetBalanceArgs {
    #[command(flatten)]
    pub rest: RestTargetArgs,
    /// Only this pool (e.g. any, macos-arm64).
    #[arg(long, value_name = "POOL")]
    pub pool: Option<String>,
    /// Add one row per account (its sustainable sessions).
    #[arg(long)]
    pub accounts: bool,
    /// Add one row per executor (its sustainable sessions).
    #[arg(long)]
    pub executors: bool,
    /// Add the operator block: verdict, basis, attention per session-hour,
    /// attention available, median present latency against the target,
    /// oldest wait.
    #[arg(long)]
    pub operator: bool,
    /// Machine-readable output: the REST resource's JSON.
    #[arg(long)]
    pub json: bool,
    /// Samples and waste events over RANGE (not served yet).
    #[arg(long, value_name = "RANGE")]
    pub history: Option<String>,
    /// Sample step for --history (not served yet).
    #[arg(long, value_name = "DURATION")]
    pub step: Option<String>,
    /// Stay attached and reprint on every balance event (not served yet).
    #[arg(long)]
    pub watch: bool,
}

/// What the table shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenderOptions {
    /// Only this pool.
    pub pool: Option<String>,
    /// Account rows.
    pub accounts: bool,
    /// Executor rows.
    pub executors: bool,
    /// The operator block.
    pub operator: bool,
}

impl FleetBalanceArgs {
    /// Refuses what is not served yet: `--history`, `--step` and `--watch`.
    pub fn check_usage(&self) -> Result<(), FleetBalanceExit> {
        if self.history.is_some() || self.step.is_some() {
            return Err(FleetBalanceExit::new(
                EXIT_USAGE,
                "--history and --step are not served yet (specs/CLI/fleet.md)",
            ));
        }
        if self.watch {
            return Err(FleetBalanceExit::new(
                EXIT_USAGE,
                "--watch is not served yet (specs/CLI/fleet.md)",
            ));
        }
        Ok(())
    }

    /// Where the request goes (the choices of 2026-12-13 and 2026-12-16): the
    /// server the Direct API base URL names (`AH_API_BASE_URL`, which `ah`
    /// sets from `--api-base-url`; first, as in every command,
    /// `specs/Remote-Mode.md` §4), else the one `--server` or
    /// `--remote-server` names, else this machine's daemon.
    ///
    /// A configured `remote-server` and the `AH_REMOTE_SERVER`,
    /// `AH_REST_BASE_URL`, `AH_API_KEY`, `AH_JWT`, `AH_BEARER`,
    /// `AH_REST_TOKEN` and `AH_REST_BEARER` variables are what a hub user
    /// keeps for their other commands; they must not turn the default away
    /// from the daemon (the verifier's B1), so this reads neither the
    /// configuration nor those variables. A credential from the environment
    /// still applies on the server path.
    ///
    /// Usage errors: `--api-key` with `--bearer-token`, and either of them
    /// without a server, which the daemon path would silently drop (it
    /// presents its own GUI token).
    pub fn target(&self) -> Result<BalanceTarget, FleetBalanceExit> {
        let rest = &self.rest;
        if rest.api_key.is_some() && rest.bearer_token.is_some() {
            return Err(FleetBalanceExit::new(
                EXIT_USAGE,
                "cannot specify both --api-key and --bearer-token",
            ));
        }
        let server = crate::rest_cli::direct_api_base_url_for(rest)
            .or_else(|| rest.server.clone())
            .or_else(|| rest.remote_server.clone());
        match server {
            Some(server) => Ok(BalanceTarget::Server(server)),
            None if rest.api_key.is_some() || rest.bearer_token.is_some() => {
                Err(FleetBalanceExit::new(
                    EXIT_USAGE,
                    "--api-key and --bearer-token need a server (--server or --api-base-url): \
                     without one this machine's daemon is asked, with its own GUI token",
                ))
            }
            None => Ok(BalanceTarget::LocalDaemon),
        }
    }

    /// The request path: the snapshot, with the detail arrays the flags ask
    /// for.
    pub fn path(&self) -> String {
        let detail = BalanceDetail {
            accounts: self.accounts,
            executors: self.executors,
        };
        let mut names = Vec::new();
        if detail.accounts {
            names.push(DETAIL_ACCOUNTS);
        }
        if detail.executors {
            names.push(DETAIL_EXECUTORS);
        }
        if names.is_empty() {
            FLEET_BALANCE_PATH.to_string()
        } else {
            format!("{FLEET_BALANCE_PATH}?{DETAIL_QUERY}={}", names.join(","))
        }
    }

    fn render_options(&self) -> RenderOptions {
        RenderOptions {
            pool: self.pool.clone(),
            accounts: self.accounts,
            executors: self.executors,
            operator: self.operator,
        }
    }

    /// Runs the command: prints the table (or the JSON) on stdout, or ends
    /// with a [`FleetBalanceExit`].
    pub async fn run(self, config: &ConfigResult) -> Result<()> {
        self.check_usage()?;
        let (status, body) = self.fetch(config).await?;
        let snapshot = snapshot_from(status, &body)?;
        let out = self.output(&snapshot, &body)?;
        crate::rest_cli::write_stdout(&out)?;
        Ok(())
    }

    /// What the command prints for `snapshot` and its REST `body`: the JSON
    /// with `--json`, else the table; a `--pool` the snapshot does not know
    /// ends with exit 2 in either mode ([`check_pool`]).
    pub fn output(
        &self,
        snapshot: &FleetBalanceSnapshot,
        body: &Value,
    ) -> Result<String, FleetBalanceExit> {
        check_pool(snapshot, self.pool.as_deref())?;
        if self.json {
            let json = json_output(body, self.pool.as_deref());
            let mut out = serde_json::to_string_pretty(&json).unwrap_or_default();
            out.push('\n');
            Ok(out)
        } else {
            Ok(render_table(snapshot, &self.render_options()))
        }
    }

    /// `GET` the snapshot from [`Self::target`]: the status and the JSON
    /// body.
    async fn fetch(&self, config: &ConfigResult) -> Result<(u16, Value), FleetBalanceExit> {
        let path = self.path();
        match self.target()? {
            BalanceTarget::LocalDaemon => {
                // Not split further: the daemon not answering and the daemon
                // refusing to mint a GUI token come back as one error.
                let unreachable = |error: anyhow::Error| {
                    FleetBalanceExit::new(
                        EXIT_UNREACHABLE,
                        format!("this machine's daemon cannot be reached: {error:#}"),
                    )
                };
                let client =
                    crate::data_access_cmd::DaemonUiClient::connect().await.map_err(unreachable)?;
                let (status, body) =
                    client.request(reqwest::Method::GET, &path, None).await.map_err(unreachable)?;
                Ok((status.as_u16(), body))
            }
            BalanceTarget::Server(server) => {
                let ctx = ServerAccessContext::for_config(&config.config);
                let target = self.server_target(&server, &ctx)?;
                let document =
                    target.get_raw_with_status(&path).await.map_err(|e| request_failure(&e))?;
                let body = serde_json::from_slice(&document.bytes).unwrap_or(Value::Null);
                Ok((document.status.as_u16(), body))
            }
        }
    }

    /// A client for `server`, resolved and authenticated as `--server` is by
    /// every command ([`crate::server_access`]). Nothing has been sent yet,
    /// so a failure is in how the server was named (neither an http(s) URL
    /// nor a catalog entry, a URL that does not parse, a catalog entry that
    /// does not read): a usage error.
    fn server_target(
        &self,
        server: &str,
        ctx: &ServerAccessContext,
    ) -> Result<RestTarget, FleetBalanceExit> {
        self.rest.client_for_server_in(server, ctx).map_err(|error| {
            FleetBalanceExit::new(
                EXIT_USAGE,
                format!("the server '{server}' cannot be used: {error:#}"),
            )
        })
    }
}

/// How a request to a server that got no response ends: [`EXIT_REFUSED`]
/// when its credential could not be renewed (before the request, or after a
/// `401`), [`EXIT_UNREACHABLE`] when the connection failed (an HTTP transport
/// error in the chain), and [`EXIT_FAILED`] otherwise.
pub fn request_failure(error: &anyhow::Error) -> FleetBalanceExit {
    if error.chain().any(|cause| cause.is::<CredentialRenewalFailed>()) {
        return FleetBalanceExit::new(EXIT_REFUSED, format!("refused: {error:#}"));
    }
    if error.chain().any(|cause| cause.is::<reqwest::Error>()) {
        return FleetBalanceExit::new(
            EXIT_UNREACHABLE,
            format!("the server cannot be reached: {error:#}"),
        );
    }
    FleetBalanceExit::new(EXIT_FAILED, format!("{error:#}"))
}

/// The pools `snapshot` knows, in its order: each pool it has a row for,
/// and `any`, which every server knows before it has data for it.
pub fn known_pools(snapshot: &FleetBalanceSnapshot) -> Vec<&str> {
    let mut names: Vec<&str> = snapshot.pools.iter().map(|pool| pool.pool.as_str()).collect();
    if !names.contains(&ANY_POOL) {
        names.insert(0, ANY_POOL);
    }
    names
}

/// Refuses a `--pool` the snapshot does not know (the choice of
/// 2026-12-15): a typo is a usage error, exit 2, naming the known pools. A
/// known pool without data yet is not an error.
pub fn check_pool(
    snapshot: &FleetBalanceSnapshot,
    pool: Option<&str>,
) -> Result<(), FleetBalanceExit> {
    let Some(name) = pool else {
        return Ok(());
    };
    let known = known_pools(snapshot);
    if known.contains(&name) {
        return Ok(());
    }
    Err(FleetBalanceExit::new(
        EXIT_USAGE,
        format!("unknown pool {name}; known pools: {}", known.join(", ")),
    ))
}

/// The members of a pool's object in the REST snapshot
/// ([`PoolBalance`]), for the object of a known pool without data.
pub const POOL_FIELDS: [&str; 11] = [
    "pool",
    "label",
    "compute",
    "inference",
    "backlog",
    "operator",
    "throughput",
    "waiting_on_operator",
    "unknown",
    "state",
    "deficit_sessions",
];

/// What `--json` prints (the choices of 2026-12-15): the REST body, or with
/// `--pool` that pool's object of the body's `pools`. A known pool the
/// snapshot has no row for yet prints an object naming the pool, every
/// other member `null`. [`check_pool`] has refused an unknown pool before.
pub fn json_output(body: &Value, pool: Option<&str>) -> Value {
    let Some(name) = pool else {
        return body.clone();
    };
    body.get("pools")
        .and_then(Value::as_array)
        .and_then(|pools| {
            pools
                .iter()
                .find(|entry| entry.get("pool").and_then(Value::as_str) == Some(name))
        })
        .cloned()
        .unwrap_or_else(|| {
            let mut object = serde_json::Map::new();
            for field in POOL_FIELDS {
                object.insert(field.to_string(), Value::Null);
            }
            object.insert("pool".to_string(), Value::String(name.to_string()));
            Value::Object(object)
        })
}

/// The snapshot of a response, or how the command ends.
pub fn snapshot_from(status: u16, body: &Value) -> Result<FleetBalanceSnapshot, FleetBalanceExit> {
    let detail = body
        .get("detail")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("the server answered {status}"));
    match status {
        200 => serde_json::from_value(body.clone()).map_err(|error| {
            FleetBalanceExit::new(
                EXIT_FAILED,
                format!("the server's snapshot does not read: {error}"),
            )
        }),
        501 => Err(FleetBalanceExit::new(
            EXIT_NOT_COMPUTED,
            format!("the fleet balance is not computed: {detail}"),
        )),
        401 | 403 => Err(FleetBalanceExit::new(
            EXIT_REFUSED,
            format!("refused: {detail}"),
        )),
        _ => Err(FleetBalanceExit::new(EXIT_FAILED, detail)),
    }
}

/// The table's header, the columns of `specs/CLI/fleet.md` § `ah fleet balance`.
pub const HEADER: [&str; 9] = [
    "POOL",
    "INFERENCE",
    "COMPUTE",
    "BACKLOG",
    "OPERATOR",
    "THROUGHPUT",
    "STATE",
    "DEFICIT",
    "ON YOU",
];

/// A whole number of sessions, or `-` for an unknown one.
fn whole(value: Option<f64>) -> String {
    value.map_or_else(|| "-".to_string(), |value| format!("{:.0}", value.round()))
}

/// The cells of one pool's row.
fn row(pool: &PoolBalance) -> [String; 9] {
    let waiting = &pool.waiting_on_operator;
    let on_you =
        waiting.specs + waiting.plans + waiting.initiatives + waiting.inbox + waiting.issues;
    [
        pool.pool.clone(),
        whole(Some(pool.inference)),
        whole(Some(pool.compute)),
        whole(pool.backlog),
        whole(pool.operator),
        whole(Some(pool.throughput)),
        pool.state.as_str().to_string(),
        whole(pool.deficit_sessions),
        on_you.to_string(),
    ]
}

/// A duration in seconds as `6m50s`, `21m`, `2h05m`.
fn duration(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let (hours, minutes, secs) = (total / 3600, (total % 3600) / 60, total % 60);
    match (hours, minutes, secs) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m{s:02}s"),
        (h, m, _) => format!("{h}h{m:02}m"),
    }
}

/// The `Operator:` line.
fn operator_line(block: &OperatorBlock) -> String {
    let verdict = serde_json::to_value(block.verdict)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    let latency = block.present_latency_p50_seconds.map_or_else(|| "-".to_string(), duration);
    let oldest = block.oldest_wait_seconds.map_or_else(|| "-".to_string(), duration);
    format!(
        "Operator: {verdict} · answers in {latency} (median, present; target {}) · oldest wait {oldest}",
        duration(block.target_response_seconds)
    )
}

/// The operator block of `--operator`.
fn operator_block(block: &OperatorBlock) -> String {
    let basis = serde_json::to_value(block.basis)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    format!(
        "  basis {basis} · attention {:.1} min per session-hour · {:.1} min available per hour{}\n",
        block.attention_per_session_minutes,
        block.attention_available_minutes_per_hour,
        if block.capped { " · capped" } else { "" }
    )
}

/// The `Perishable:` line, of the first (largest) entry.
fn perishable_line(entry: &PerishableSurplus) -> String {
    match entry {
        PerishableSurplus::QuotaResettingUnused {
            account,
            session_hours,
            resets_at,
            ..
        } => format!(
            "Perishable: {session_hours:.1} session-hours of quota on {account} reset unused at {}",
            resets_at.format("%Y-%m-%d %H:%M")
        ),
        PerishableSurplus::RentedComputeIdling {
            executor,
            idle_hours,
            ..
        } => format!("Perishable: rented {executor} idle {idle_hours:.1} h"),
    }
}

/// Lays `rows` out in columns: the first and the seventh (`STATE`) left
/// aligned, the numbers right aligned, the last left aligned.
fn columns(rows: &[[String; 9]]) -> String {
    let mut widths = [0usize; 9];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        for (index, (cell, width)) in row.iter().zip(widths).enumerate() {
            if index > 0 {
                line.push_str("  ");
            }
            match index {
                0 | 6 | 8 => {
                    let _ = write!(line, "{cell:<width$}");
                }
                _ => {
                    let _ = write!(line, "{cell:>width$}");
                }
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// The default output of `ah fleet balance` for `snapshot`.
pub fn render_table(snapshot: &FleetBalanceSnapshot, options: &RenderOptions) -> String {
    let mut rows = vec![HEADER.map(str::to_string)];
    rows.extend(
        snapshot
            .pools
            .iter()
            .filter(|pool| options.pool.as_deref().is_none_or(|name| name == pool.pool))
            .map(row),
    );
    let mut out = columns(&rows);
    if options.accounts {
        if let Some(accounts) = &snapshot.accounts {
            out.push('\n');
            for account in accounts {
                let _ = writeln!(
                    out,
                    "Account {}: {} sessions",
                    account.account,
                    whole(Some(account.sessions))
                );
            }
        }
    }
    if options.executors {
        if let Some(executors) = &snapshot.executors {
            out.push('\n');
            for executor in executors {
                let _ = writeln!(
                    out,
                    "Executor {}: {} sessions",
                    executor.executor,
                    whole(Some(executor.sessions))
                );
            }
        }
    }
    let mut lines = Vec::new();
    if let Some(block) = &snapshot.operator {
        lines.push(operator_line(block));
        if options.operator {
            lines.push(operator_block(block).trim_end().to_string());
        }
    }
    if let Some(first) = snapshot.perishable.first() {
        lines.push(perishable_line(first));
    }
    if !lines.is_empty() {
        out.push('\n');
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ah_rest_client::AuthMethod;

    use super::*;
    use crate::server_catalog::CatalogRead;

    fn fixture(name: &str) -> FleetBalanceSnapshot {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/fleet-balance/snapshots")
            .join(name);
        serde_json::from_str(&std::fs::read_to_string(path).expect("read fixture"))
            .expect("a snapshot")
    }

    /// The table has the spec's columns, one row per pool, whole numbers in
    /// the header's order, `-` for an unknown supply or no deficit, `ON YOU`
    /// the sum of the pool's five waiting kinds (each non-zero in `any`), and
    /// the `Operator:` line from the block.
    #[test]
    fn test_the_table_has_the_specs_columns_and_rows() {
        let mut snapshot = fixture("backlog-binding.json");
        let waiting = &mut snapshot.pools[0].waiting_on_operator;
        (waiting.initiatives, waiting.issues) = (4, 5);
        let table = render_table(&snapshot, &RenderOptions::default());
        let lines: Vec<&str> = table.lines().collect();
        let header: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(
            header,
            vec![
                "POOL",
                "INFERENCE",
                "COMPUTE",
                "BACKLOG",
                "OPERATOR",
                "THROUGHPUT",
                "STATE",
                "DEFICIT",
                "ON",
                "YOU"
            ]
        );
        // Every supply of a row differs from its neighbours, so a column
        // printed in the wrong place is seen; ON YOU is 1 + 2 + 4 + 3 + 5.
        let any: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(
            any,
            vec!["any", "22", "14", "6", "14", "6", "backlog", "8", "15"],
            "{table}"
        );
        let mac: Vec<&str> = lines[2].split_whitespace().collect();
        assert_eq!(
            mac,
            vec![
                "macos-arm64",
                "18",
                "2",
                "5",
                "12",
                "2",
                "compute",
                "3",
                "0"
            ],
            "inference 18.33 and operator 11.67 round to whole numbers: {table}"
        );
        assert!(table.contains("\nOperator: ok · answers in "), "{table}");
        let only_mac = render_table(
            &snapshot,
            &RenderOptions {
                pool: Some("macos-arm64".to_string()),
                ..RenderOptions::default()
            },
        );
        assert_eq!(
            only_mac.lines().take_while(|l| !l.is_empty()).count(),
            2,
            "{only_mac}"
        );
    }

    /// An unknown backlog and operator print `-`, as does a pool with no
    /// deficit; a snapshot with no operator block has no `Operator:` line.
    #[test]
    fn test_unknown_supplies_and_no_deficit_print_a_dash() {
        let mut snapshot = fixture("backlog-unknown.json");
        snapshot.operator = None;
        for pool in &mut snapshot.pools {
            pool.operator = None;
        }
        let table = render_table(&snapshot, &RenderOptions::default());
        let any: Vec<&str> = table.lines().nth(1).expect("a row").split_whitespace().collect();
        assert_eq!((any[3], any[4], any[7]), ("-", "-", "-"), "{table}");
        assert!(!table.contains("Operator:"), "{table}");
    }

    /// `--operator` adds the line of the 2026-12-14 choice right under
    /// `Operator:`, ending in `capped` when `O` was capped; without the flag
    /// there is no such line.
    #[test]
    fn test_the_operator_flag_adds_the_basis_and_attention_line() {
        let mut snapshot = fixture("backlog-binding.json");
        let operator = RenderOptions {
            operator: true,
            ..RenderOptions::default()
        };
        let expected = "  basis measured · attention 1.2 min per session-hour · \
                        30.8 min available per hour";
        let after_operator = |table: &str| -> Option<String> {
            let mut lines = table.lines().skip_while(|l| !l.starts_with("Operator: "));
            lines.next()?;
            lines.next().map(str::to_string)
        };
        let table = render_table(&snapshot, &operator);
        assert_eq!(after_operator(&table).as_deref(), Some(expected), "{table}");
        let plain = render_table(&snapshot, &RenderOptions::default());
        assert!(!plain.contains("  basis "), "{plain}");
        snapshot.operator.as_mut().expect("an operator block").capped = true;
        let table = render_table(&snapshot, &operator);
        assert_eq!(
            after_operator(&table),
            Some(format!("{expected} · capped")),
            "{table}"
        );
    }

    /// `--accounts` and `--executors` print `Account <id>: <n> sessions` and
    /// `Executor <id>: <n> sessions` under the table, in whole sessions, and
    /// only when asked.
    #[test]
    fn test_the_detail_flags_print_one_line_per_account_and_executor() {
        let mut snapshot = fixture("backlog-binding.json");
        snapshot.accounts = Some(
            serde_json::from_value(serde_json::json!([
                {"account": "claude:work-a", "sessions": 6.4, "verdict": "ok"},
                {"account": "codex:work-b", "sessions": 0.0, "verdict": "exhausted"}
            ]))
            .expect("account rows"),
        );
        snapshot.executors = Some(
            serde_json::from_value(serde_json::json!([
                {"executor": "mac-1", "sessions": 2.0, "verdict": "room", "ownership": "owned"}
            ]))
            .expect("executor rows"),
        );
        let table = render_table(
            &snapshot,
            &RenderOptions {
                accounts: true,
                executors: true,
                ..RenderOptions::default()
            },
        );
        let detail: Vec<&str> = table
            .lines()
            .filter(|l| l.starts_with("Account ") || l.starts_with("Executor "))
            .collect();
        assert_eq!(
            detail,
            vec![
                "Account claude:work-a: 6 sessions",
                "Account codex:work-b: 0 sessions",
                "Executor mac-1: 2 sessions",
            ],
            "{table}"
        );
        let plain = render_table(&snapshot, &RenderOptions::default());
        assert!(
            !plain.contains("Account ") && !plain.contains("Executor "),
            "{plain}"
        );
    }

    /// `--json` prints the REST body; with `--pool` it prints that pool's
    /// object (the choice of 2026-12-15).
    #[test]
    fn test_json_with_a_pool_prints_that_pools_object() {
        let snapshot = fixture("backlog-binding.json");
        let body = serde_json::to_value(&snapshot).expect("value");
        let json = |pool: Option<&str>| -> Value {
            let args = FleetBalanceArgs {
                json: true,
                pool: pool.map(str::to_string),
                ..FleetBalanceArgs::default()
            };
            serde_json::from_str(&args.output(&snapshot, &body).expect("printed")).expect("JSON")
        };
        assert_eq!(json(None), body);
        assert_eq!(json(Some("macos-arm64")), body["pools"][1]);
        assert_eq!(json(Some("any")), body["pools"][0]);
    }

    /// The four cases of the choice of 2026-12-15. A pool the snapshot does
    /// not know is a typo: exit 2, `unknown pool <name>` and the known
    /// pools, in table and `--json` mode alike. A known pool without data
    /// yet (`any`, before the server has a row for it) prints the header,
    /// or an object naming it with every other member `null`, and exits 0.
    #[test]
    fn test_an_unknown_pool_exits_2_and_a_known_pool_without_data_prints_empty() {
        let snapshot = fixture("backlog-binding.json");
        let body = serde_json::to_value(&snapshot).expect("value");
        let args = |pool: &str, json: bool| FleetBalanceArgs {
            pool: Some(pool.to_string()),
            json,
            ..FleetBalanceArgs::default()
        };
        for json in [false, true] {
            let exit = args("macos-amr64", json)
                .output(&snapshot, &body)
                .expect_err("a typo is refused");
            assert_eq!(exit.code, EXIT_USAGE, "json {json}");
            assert_eq!(
                exit.message, "unknown pool macos-amr64; known pools: any, macos-arm64",
                "json {json}"
            );
        }

        let mut without_any = snapshot.clone();
        without_any.pools.retain(|pool| pool.pool != ANY_POOL);
        let body = serde_json::to_value(&without_any).expect("value");
        let table = args("any", false).output(&without_any, &body).expect("a known pool");
        let rows: Vec<&str> = table.lines().take_while(|l| !l.is_empty()).collect();
        assert_eq!(rows.len(), 1, "only the header: {table}");
        assert!(rows[0].starts_with("POOL "), "{table}");
        let printed: Value =
            serde_json::from_str(&args("any", true).output(&without_any, &body).expect("printed"))
                .expect("JSON");
        let object = printed.as_object().expect("an object");
        assert_eq!(object["pool"], "any");
        assert!(
            object.iter().all(|(key, value)| key == "pool" || value.is_null()),
            "{printed}"
        );
        // The object has the members of a real pool's object.
        let mut members: Vec<&String> = object.keys().collect();
        let real = serde_json::to_value(&snapshot.pools[0]).expect("value");
        let mut expected: Vec<&String> = real.as_object().expect("an object").keys().collect();
        members.sort();
        expected.sort();
        assert_eq!(members, expected);
    }

    /// Without `AH_API_BASE_URL`, the target is this machine's daemon unless
    /// `--server` (or its synonym `--remote-server`) names one (the choice of
    /// 2026-12-13).
    #[test]
    #[serial_test::serial(env)]
    fn test_only_the_server_flags_choose_a_server() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::remove_var("AH_API_BASE_URL");
        let target = |rest: RestTargetArgs| {
            FleetBalanceArgs {
                rest,
                ..FleetBalanceArgs::default()
            }
            .target()
        };
        assert_eq!(
            target(RestTargetArgs::default()),
            Ok(BalanceTarget::LocalDaemon)
        );
        assert_eq!(
            target(RestTargetArgs {
                server: Some("hub".to_string()),
                api_key: Some("key".to_string()),
                ..RestTargetArgs::default()
            }),
            Ok(BalanceTarget::Server("hub".to_string()))
        );
        assert_eq!(
            target(RestTargetArgs {
                remote_server: Some("http://127.0.0.1:9".to_string()),
                ..RestTargetArgs::default()
            }),
            Ok(BalanceTarget::Server("http://127.0.0.1:9".to_string()))
        );
    }

    /// The choice of 2026-12-16 (Remote-Mode.md §4): `AH_API_BASE_URL`, from
    /// the environment or set by `ah` from `--api-base-url`, names the
    /// server, as in every command; the `api_base_url` field, which a caller
    /// may set instead, does too.
    #[test]
    #[serial_test::serial(env)]
    fn test_the_direct_api_base_url_names_the_server() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::remove_var("AH_API_BASE_URL");
        let url = "http://127.0.0.1:9";
        let field = FleetBalanceArgs {
            rest: RestTargetArgs {
                api_base_url: Some(url.to_string()),
                ..RestTargetArgs::default()
            },
            ..FleetBalanceArgs::default()
        };
        assert_eq!(field.target(), Ok(BalanceTarget::Server(url.to_string())));
        std::env::set_var("AH_API_BASE_URL", url);
        assert_eq!(
            FleetBalanceArgs::default().target(),
            Ok(BalanceTarget::Server(url.to_string()))
        );
        // A key with it names a server, so it is no usage error.
        let keyed = FleetBalanceArgs {
            rest: RestTargetArgs {
                api_key: Some("key".to_string()),
                ..RestTargetArgs::default()
            },
            ..FleetBalanceArgs::default()
        };
        assert_eq!(keyed.target(), Ok(BalanceTarget::Server(url.to_string())));
    }

    /// The verifier's B1: a hub and a hub credential in the environment, as
    /// a hub user keeps them for other commands, leave this machine's daemon
    /// the default (the choices of 2026-12-13 and 2026-12-16). Only
    /// `AH_API_BASE_URL` would name a server; it is unset here.
    #[test]
    #[serial_test::serial(env)]
    fn test_ambient_hub_settings_leave_the_local_daemon_the_default() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::remove_var("AH_API_BASE_URL");
        for (name, value) in [
            ("AH_REMOTE_SERVER", "http://127.0.0.1:9"),
            ("AH_REST_BASE_URL", "http://127.0.0.1:9"),
            ("AH_API_KEY", "ambient-key"),
            ("AH_JWT", "ambient-jwt"),
            ("AH_BEARER", "ambient-bearer"),
            ("AH_REST_TOKEN", "ambient-token"),
            ("AH_REST_BEARER", "ambient-rest-bearer"),
        ] {
            std::env::set_var(name, value);
        }
        assert_eq!(
            FleetBalanceArgs::default().target(),
            Ok(BalanceTarget::LocalDaemon)
        );
    }

    /// Usage errors exit 2: both credential flags, a credential flag without
    /// a server, and a server that is neither an http(s) URL nor a catalog
    /// entry, or whose URL does not parse.
    #[test]
    #[serial_test::serial(env)]
    fn test_credential_flags_and_unusable_servers_are_usage_errors() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::remove_var("AH_API_BASE_URL");
        let code = |rest: RestTargetArgs| {
            FleetBalanceArgs {
                rest,
                ..FleetBalanceArgs::default()
            }
            .target()
            .map_err(|e| e.code)
        };
        assert_eq!(
            code(RestTargetArgs {
                server: Some("http://127.0.0.1:9".to_string()),
                api_key: Some("key".to_string()),
                bearer_token: Some("token".to_string()),
                ..RestTargetArgs::default()
            }),
            Err(EXIT_USAGE)
        );
        for rest in [
            RestTargetArgs {
                api_key: Some("key".to_string()),
                ..RestTargetArgs::default()
            },
            RestTargetArgs {
                bearer_token: Some("token".to_string()),
                ..RestTargetArgs::default()
            },
        ] {
            assert_eq!(code(rest), Err(EXIT_USAGE));
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ServerAccessContext {
            user_config_path: dir.path().join("config.toml"),
            credentials_dir: None,
            catalog_read: CatalogRead::ReadOnly,
        };
        for server in ["no-such-server", "ftp://127.0.0.1/", "http://bad host/", ""] {
            let exit = FleetBalanceArgs::default()
                .server_target(server, &ctx)
                .map(|_| ())
                .expect_err(server);
            assert_eq!(exit.code, EXIT_USAGE, "{server}: {}", exit.message);
        }
    }

    /// A renewal that always fails: a stored session that has ended.
    struct RefusingRenewal;

    #[async_trait::async_trait]
    impl ah_rest_client::CredentialRenewal for RefusingRenewal {
        async fn renew(&self, _rejected: &AuthMethod) -> Result<AuthMethod, String> {
            Err("the session has ended: run ah login".to_string())
        }
    }

    /// A loopback server that answers every request `401`, as a server does
    /// to an expired credential. A stub rather than a real server: the test
    /// is about how the client's renewal failure is classified, and no real
    /// server lets a test choose to refuse every credential.
    async fn always_unauthorized() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\n\
                              connection: close\r\n\r\n",
                        )
                        .await;
                });
            }
        });
        format!("http://{addr}/")
    }

    /// A request with no response exits 5 when its credential cannot be
    /// renewed, 4 only when the connection fails, and 1 otherwise.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_request_failures_map_to_refused_unreachable_and_failed() {
        let base = always_unauthorized().await;
        let target = RestTarget::with_recording_credential(
            &base,
            AuthMethod::bearer("expired"),
            Arc::new(RefusingRenewal),
        )
        .expect("a target");
        let error = target
            .get_raw_with_status(FLEET_BALANCE_PATH)
            .await
            .expect_err("the renewal is refused");
        assert_eq!(request_failure(&error).code, EXIT_REFUSED, "{error:#}");

        // A port nothing listens on: bound, then released.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind")
            .local_addr()
            .expect("address");
        let target = RestTargetArgs::default()
            .client_for_base_url(&format!("http://{closed}/"))
            .expect("a target");
        let error = target
            .get_raw_with_status(FLEET_BALANCE_PATH)
            .await
            .expect_err("nothing listens");
        assert_eq!(request_failure(&error).code, EXIT_UNREACHABLE, "{error:#}");

        let other = anyhow::anyhow!("invalid REST path");
        assert_eq!(request_failure(&other).code, EXIT_FAILED);
    }

    /// The perishable line names the largest entry.
    #[test]
    fn test_the_perishable_line_names_the_first_entry() {
        let snapshot = fixture("perishable-surplus.json");
        let table = render_table(&snapshot, &RenderOptions::default());
        let line = table
            .lines()
            .find(|l| l.starts_with("Perishable: "))
            .expect("a perishable line");
        assert!(
            line.contains("session-hours of quota on") || line.contains("rented"),
            "{line}"
        );
    }

    /// The exit statuses of the choices of 2026-12-13.
    #[test]
    fn test_responses_map_to_the_specs_exit_statuses() {
        let problem = serde_json::json!({"detail": "why"});
        let code = |status| snapshot_from(status, &problem).map(|_| 0).unwrap_or_else(|e| e.code);
        assert_eq!(code(501), EXIT_NOT_COMPUTED);
        assert_eq!(code(401), EXIT_REFUSED);
        assert_eq!(code(403), EXIT_REFUSED);
        assert_eq!(code(500), EXIT_FAILED);
        let ok = serde_json::to_value(fixture("balanced.json")).expect("value");
        assert!(snapshot_from(200, &ok).is_ok());
        // Exit 1 (2026-12-14): every failure says why; `main` prints the
        // message on stderr.
        let failed = snapshot_from(500, &problem).expect_err("a server error");
        assert_eq!((failed.code, failed.message.as_str()), (EXIT_FAILED, "why"));
        let unread = snapshot_from(200, &serde_json::json!({"pools": "no"}))
            .expect_err("a snapshot that does not read");
        assert_eq!(unread.code, EXIT_FAILED);
        assert!(
            unread.message.contains("does not read"),
            "{}",
            unread.message
        );
        let bare = snapshot_from(502, &Value::Null).expect_err("no problem document");
        assert_eq!(bare.message, "the server answered 502");
        for args in [
            FleetBalanceArgs {
                history: Some("7d".to_string()),
                ..FleetBalanceArgs::default()
            },
            FleetBalanceArgs {
                step: Some("1h".to_string()),
                ..FleetBalanceArgs::default()
            },
            FleetBalanceArgs {
                watch: true,
                ..FleetBalanceArgs::default()
            },
        ] {
            assert_eq!(args.check_usage().map_err(|e| e.code), Err(EXIT_USAGE));
        }
        assert!(FleetBalanceArgs::default().check_usage().is_ok());
    }

    /// The detail flags ask for the detail arrays.
    #[test]
    fn test_the_detail_flags_ask_for_the_detail_arrays() {
        assert_eq!(FleetBalanceArgs::default().path(), "/api/v1/fleet/balance");
        let both = FleetBalanceArgs {
            accounts: true,
            executors: true,
            ..FleetBalanceArgs::default()
        };
        assert_eq!(
            both.path(),
            "/api/v1/fleet/balance?detail=accounts,executors"
        );
    }
}
