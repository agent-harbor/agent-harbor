// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud resets`: Claude's banked resets read and claimed
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` CLD-AREQ17 and § "Design:
//! banked resets (CLD-M10, CLD-M11)"; milestones CLD-M10 and CLD-M11).
//!
//! * `read` sends `GET /api/oauth/usage?cedar_ember=1&skip_spend=1` (or the
//!   `plain` / `at_wall` variant) with each account's full login, prints its
//!   grants, records the account's `five_hour` / `seven_day` windows as a
//!   usage reading of the registry, and records the body's windows (the
//!   banked-reset and banked-expiry rows among them) in `ah account-limits`
//!   under the account's `limits-account`.
//! * `claim` decides one account's claim through
//!   `ah_credentials::claude_reset_claim::claim_gate` (cloud work queued, the
//!   account can launch, at its limit, not resetting by itself within 4
//!   hours, a grant usable now that clears the window) and, when it passes,
//!   claims through `ResetClaimer`: the request id is committed to the claim
//!   log before the send, and the send runs under the login's held-login
//!   lock. `--dry-run` prints the decision and sends nothing.
//! * `claim-due` (the supervisor's trigger) runs the same decision for every
//!   configured account; `ah cloud launch --account auto` runs it for the
//!   accounts waiting on their limit when no account is usable.
//! * `log` prints the claim log; `clear` clears a frozen account.

use std::time::Duration;

use ah_account_limits::{
    ClaudeLimitResets, LimitProvider, LimitSource, ObservedAccount, UsageEndpoint, WindowKind,
    WindowStatus, parse_anthropic_limit_resets, read_usage_reading,
};
use ah_claude_cloud::CloudClient;
use ah_claude_cloud::login::AccountLogin;
use ah_claude_cloud::preflight::launch_gate;
use ah_claude_cloud::resets::{ClaimResult, ClaimSend, ResetClaimRequest, UsageRead};
use ah_credentials::claude_reset_claim::{
    ClaimContext, ClaimInput, ClaimSendOutcome, ClaimSkip, LimitWindowState, ResetClaimError,
    ResetClaimSend, ResetClaimTransport, ResetClaimer, claim_gate,
};
use ah_domain_types::cloud_account::{
    CloudAccountRecord, CloudAccountUsageRecord, CloudUsageWindow, is_account_label,
};
use ah_local_db::{ResetClaimRow, ResetClaimStore, ResetClaimTrigger};
use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::json;

use super::commands::{CloudCommandFailed, CmdResult, Ctx, warn_unshared};
use super::launch::{Settings, client_of, now_ms as launcher_now_ms, settings};
use super::registry::Registry;

/// `ah cloud resets`.
#[derive(Subcommand, Clone, Debug)]
pub enum ResetsCommands {
    /// Read each account's banked resets with its full login
    ///
    /// Prints every grant (kind, resets left, what it clears, whether it is
    /// usable now, when it expires), records the usage windows as a reading
    /// of the registry and the body's windows in `ah account-limits` (under
    /// the account's `limits-account`).
    Read(ReadArgs),
    /// Claim one banked reset of one account, when CLD-AREQ17 allows it
    ///
    /// The claim is made only while cloud work is queued (`--queued`), the
    /// account can launch, a window is at its limit and would not reset by
    /// itself within 4 hours, and a grant usable now clears it. The request
    /// id is logged before the request is sent; an unknown outcome freezes
    /// the account. Exit 15 when the claim was not made, 16 when its
    /// outcome is unknown.
    Claim(ClaimArgs),
    /// Claim for every configured account that CLD-AREQ17 allows (the
    /// supervisor's trigger)
    ClaimDue(ClaimDueArgs),
    /// Print the claim log, newest first
    Log(LogArgs),
    /// Clear an account frozen by a claim whose outcome is unknown
    Clear(ClearArgs),
}

/// `ah cloud resets read`.
#[derive(Args, Clone, Debug)]
pub struct ReadArgs {
    /// An account label (repeatable); default: every configured account
    #[arg(long = "account", value_name = "LABEL")]
    pub accounts: Vec<String>,
    /// The request variant: `cedar_ember` (default), `at_wall` or `plain`
    #[arg(long, value_name = "VARIANT", default_value = "cedar_ember")]
    pub read: String,
}

/// `ah cloud resets claim`.
#[derive(Args, Clone, Debug)]
pub struct ClaimArgs {
    /// The account label
    #[arg(long, value_name = "LABEL")]
    pub account: String,
    /// The cloud work queued now (sessions waiting to launch)
    #[arg(long, value_name = "N")]
    pub queued: u32,
    /// Print the decision and send nothing
    #[arg(long)]
    pub dry_run: bool,
}

/// `ah cloud resets claim-due`.
#[derive(Args, Clone, Debug)]
pub struct ClaimDueArgs {
    /// The cloud work queued now (sessions waiting to launch)
    #[arg(long, value_name = "N")]
    pub queued: u32,
    /// Print the decisions and send nothing
    #[arg(long)]
    pub dry_run: bool,
}

/// `ah cloud resets log`.
#[derive(Args, Clone, Debug)]
pub struct LogArgs {
    /// Only this account
    #[arg(long, value_name = "LABEL")]
    pub account: Option<String>,
    /// At most this many claims
    #[arg(long, value_name = "N", default_value_t = 50,
          value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub limit: u32,
}

/// `ah cloud resets clear`.
#[derive(Args, Clone, Debug)]
pub struct ClearArgs {
    /// The account label
    #[arg(long, value_name = "LABEL")]
    pub account: String,
    /// What the operator found (for example: "resets_left fell, it was spent")
    #[arg(long, value_name = "TEXT")]
    pub detail: String,
}

/// Run `ah cloud resets <subcommand>`.
pub(super) async fn run(ctx: &Ctx, command: &ResetsCommands) -> CmdResult<()> {
    match command {
        ResetsCommands::Read(args) => read(ctx, args).await,
        ResetsCommands::Claim(args) => {
            check_label(ctx, &args.account)?;
            let s = settings(ctx)?;
            let registry = ctx.registry().await?;
            let report = claim_for(
                ctx,
                &s,
                &registry,
                &args.account,
                ResetClaimTrigger::Operator,
                args.queued,
                args.dry_run,
            )
            .await;
            print_claims(ctx, std::slice::from_ref(&report))?;
            report.into_result(ctx)
        }
        ResetsCommands::ClaimDue(args) => {
            let s = settings(ctx)?;
            let registry = ctx.registry().await?;
            let mut reports = Vec::new();
            for label in s.account_labels() {
                reports.push(
                    claim_for(
                        ctx,
                        &s,
                        &registry,
                        &label,
                        ResetClaimTrigger::Supervisor,
                        args.queued,
                        args.dry_run,
                    )
                    .await,
                );
            }
            print_claims(ctx, &reports)?;
            // An unknown outcome is the one failure a supervisor must see.
            match reports.into_iter().find(|r| r.outcome == "claim_outcome_unknown") {
                Some(report) => report.into_result(ctx),
                None => Ok(()),
            }
        }
        ResetsCommands::Log(args) => {
            let registry = ctx.registry().await?;
            let rows = ResetClaimStore::new(registry.database().pool())
                .list(registry.org_id(), args.account.as_deref(), args.limit)
                .await
                .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), ctx.json))?;
            print_log(ctx, &rows)
        }
        ResetsCommands::Clear(args) => {
            check_label(ctx, &args.account)?;
            let registry = ctx.registry().await?;
            let claimer = ResetClaimer::new(
                registry.database().pool().clone(),
                registry.org_id(),
                &super::watch::host_name(),
                NoSend,
            );
            let cleared = claimer
                .clear(&args.account, &args.detail)
                .await
                .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), ctx.json))?;
            if ctx.json {
                ctx.print_json(&json!({"account": args.account, "cleared": cleared}))
            } else {
                ctx.print_line(match cleared {
                    Some(id) => format!("{}\tcleared claim {}", args.account, &id[..8]),
                    None => format!("{}\tnothing to clear", args.account),
                })
            }
        }
    }
}

fn check_label(ctx: &Ctx, label: &str) -> CmdResult<()> {
    if is_account_label(label) {
        Ok(())
    } else {
        Err(CloudCommandFailed::new(
            "usage",
            format!("{label:?} is not an account label"),
            ctx.json,
        ))
    }
}

// ---------------------------------------------------------------------------
// Reading

/// One account's banked resets, as one usage request read them.
pub(super) struct AccountResets {
    pub(super) account: String,
    pub(super) observed_at_ms: i64,
    pub(super) resets: Option<ClaudeLimitResets>,
    pub(super) windows: Vec<LimitWindowState>,
    /// Optional members whose shape drifted (the paths, never values).
    pub(super) drifts: Vec<String>,
}

/// The windows the gate and the reading look at, by `clears` name.
const READ_WINDOWS: [(WindowKind, &str); 2] = [
    (WindowKind::Rolling5h, "five_hour"),
    (WindowKind::Weekly, "seven_day"),
];

/// Read `login`'s banked resets with `read`, and record what the body says
/// (module docs).
pub(super) async fn read_account(
    ctx: &Ctx,
    s: &Settings,
    registry: &Registry,
    login: &AccountLogin,
    read: UsageRead,
) -> Result<AccountResets, String> {
    let client = client_of(ctx, login).map_err(|e| e.to_string())?;
    let body = client.oauth_usage(read, &login.scopes).await.map_err(|e| e.to_string())?;
    let observed_at_ms = launcher_now_ms();
    let reading = read_usage_reading(
        UsageEndpoint::AnthropicOauthUsage,
        body.as_bytes(),
        observed_at_ms,
    )
    .map_err(|e| format!("the usage body does not read: {e}"))?;
    let resets = parse_anthropic_limit_resets(body.as_bytes()).ok().flatten();
    let drifts = reading.field_drifts.iter().map(ToString::to_string).collect();
    let mut windows = Vec::new();
    for (kind, name) in READ_WINDOWS {
        if let Some(window) =
            reading.windows.iter().find(|w| w.window_kind == kind && w.scope.is_empty())
        {
            windows.push(LimitWindowState {
                name: name.to_owned(),
                utilization: window.used_percent.unwrap_or(0.0) / 100.0,
                rejected: window.status == WindowStatus::Limited,
                resets_at_ms: window.reset_at_ms,
            });
        }
    }
    // The registry's reading of the account (spec § Usage readings).
    let window_of = |name: &str| {
        windows.iter().find(|w| w.name == name).map(|w| CloudUsageWindow {
            utilization: w.utilization.clamp(0.0, 10.0),
            resets_at_ms: w.resets_at_ms,
            status: if w.at_limit() { "rejected" } else { "allowed" }.to_owned(),
        })
    };
    let record = CloudAccountUsageRecord {
        account: login.account.clone(),
        host: s.host().to_owned(),
        observed_at_ms,
        source: format!("oauth-usage:{}", read.name()),
        five_hour: window_of("five_hour"),
        seven_day: window_of("seven_day"),
    };
    if record.validate().is_ok() && (record.five_hour.is_some() || record.seven_day.is_some()) {
        match registry.record_account(&[CloudAccountRecord::Usage(record)]).await {
            Ok(sharing) => warn_unshared(&sharing),
            Err(error) => tracing::warn!(%error, "cloud resets: the reading was not recorded"),
        }
    }
    // The body's windows in `ah account-limits`, under the configured id.
    if let Some(limits_account) = s.limits_account_of(&login.account) {
        if let Err(error) = record_limits(limits_account, reading.windows, observed_at_ms).await {
            tracing::warn!(%error, "cloud resets: the account-limits rows were not recorded");
        }
    }
    Ok(AccountResets {
        account: login.account.clone(),
        observed_at_ms,
        resets,
        windows,
        drifts,
    })
}

async fn record_limits(
    limits_account: &str,
    windows: Vec<ah_account_limits::BodyWindow>,
    observed_at_ms: i64,
) -> anyhow::Result<()> {
    let name = limits_account.strip_prefix("claude:").unwrap_or(limits_account);
    let account = ObservedAccount {
        account_id: format!("claude:{name}"),
        agent: "claude".to_owned(),
        limit_provider: LimitProvider::Anthropic,
    };
    let device_id = crate::daemon::account_limits_import::daemon_device_id()?;
    let observations: Vec<_> = windows
        .into_iter()
        .map(|w| {
            w.into_observation(
                &account,
                &device_id,
                observed_at_ms,
                LimitSource::ProviderApi,
            )
        })
        .collect();
    crate::limit_write::record_observations(
        &ah_local_db::Database::default_daemon_path()?,
        ah_local_db::DEFAULT_TENANT_ID,
        &observations,
    )
    .await
}

#[derive(Serialize)]
struct GrantView {
    kind: Option<&'static str>,
    resets_left: u32,
    clears: Vec<&'static str>,
    usable_now: bool,
    use_requires_limit: bool,
    paused: bool,
    ends_at_ms: Option<i64>,
    next: bool,
}

fn grants_view(resets: &ClaudeLimitResets) -> Vec<GrantView> {
    resets
        .grants
        .iter()
        .map(|g| GrantView {
            kind: g.kind,
            resets_left: g.resets_left,
            clears: g.clears.clone(),
            usable_now: g.usable_now,
            use_requires_limit: g.use_requires_limit,
            paused: g.paused,
            ends_at_ms: g.ends_at_ms,
            next: resets.next_grant_id.as_deref() == Some(g.id.as_str()),
        })
        .collect()
}

async fn read(ctx: &Ctx, args: &ReadArgs) -> CmdResult<()> {
    let read = UsageRead::parse(&args.read).ok_or_else(|| {
        CloudCommandFailed::new(
            "usage",
            "--read must be cedar_ember, at_wall or plain",
            ctx.json,
        )
    })?;
    let s = settings(ctx)?;
    let registry = ctx.registry().await?;
    let labels = if args.accounts.is_empty() {
        s.account_labels()
    } else {
        args.accounts.clone()
    };
    let logins = s.logins();
    let mut answers = Vec::new();
    let mut failed = false;
    for label in labels {
        check_label(ctx, &label)?;
        let result = match logins.login(&label).await {
            Ok(login) => read_account(ctx, &s, &registry, &login, read).await,
            Err(e) => Err(e.to_string()),
        };
        match result {
            Ok(r) => {
                let banked = r.resets.as_ref().and_then(ClaudeLimitResets::banked_count);
                let expires =
                    r.resets.as_ref().and_then(|x| x.soonest_expiring()).and_then(|g| g.ends_at_ms);
                if !ctx.json {
                    let windows: Vec<String> = r
                        .windows
                        .iter()
                        .map(|w| format!("{} {:.0}%", w.name, w.utilization * 100.0))
                        .collect();
                    ctx.print_line(format!(
                        "{}\t{}\t{} banked{}\t{}",
                        r.account,
                        windows.join(", "),
                        banked.map_or_else(|| "no".to_owned(), |b| b.to_string()),
                        expires.map(|e| format!(" · expires {}", rfc3339(e))).unwrap_or_default(),
                        if r.drifts.is_empty() {
                            ""
                        } else {
                            "drift: a member changed shape"
                        },
                    ))?;
                    if let Some(resets) = &r.resets {
                        for g in grants_view(resets) {
                            ctx.print_line(format!(
                                "  {}\t{} left\tclears {}\t{}{}\tends {}",
                                g.kind.unwrap_or("?"),
                                g.resets_left,
                                g.clears.join(","),
                                if g.usable_now {
                                    "usable now"
                                } else {
                                    "not usable now"
                                },
                                if g.use_requires_limit {
                                    ", needs the limit"
                                } else {
                                    ""
                                },
                                g.ends_at_ms.map_or_else(|| "-".to_owned(), rfc3339),
                            ))?;
                        }
                    }
                }
                answers.push(json!({
                    "account": r.account,
                    "read": read.name(),
                    "observed_at_ms": r.observed_at_ms,
                    "windows": r.windows.iter().map(|w| json!({
                        "name": w.name, "utilization": w.utilization,
                        "at_limit": w.at_limit(), "resets_at_ms": w.resets_at_ms,
                    })).collect::<Vec<_>>(),
                    "banked": banked,
                    "expires_at_ms": expires,
                    "at_limit": r.resets.as_ref().and_then(|x| x.at_limit),
                    "cooldown_until_ms": r.resets.as_ref().and_then(|x| x.cooldown_until_ms),
                    "grants": r.resets.as_ref().map(grants_view),
                    "drifts": r.drifts,
                }));
            }
            Err(error) => {
                failed = true;
                if !ctx.json {
                    ctx.print_line(format!("{label}\terror: {error}"))?;
                }
                answers.push(json!({"account": label, "error": error}));
            }
        }
    }
    if ctx.json {
        ctx.print_json(&json!({"accounts": answers}))?;
    }
    if failed {
        let mut failure =
            CloudCommandFailed::new("read_failed", "an account's resets were not read", ctx.json);
        failure.answered = true;
        return Err(failure);
    }
    Ok(())
}

fn rfc3339(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map_or_else(
        || ms.to_string(),
        |t| t.format("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

// ---------------------------------------------------------------------------
// Claiming

/// The transport of a claim: the login's holder on this host. Each send
/// takes the login's held-login lock (`ah_credentials::claude_full_login::
/// lock_cloud_login`, the lock the held login's materialization and refresh
/// hold; for a login only the operator's config dir holds, the lock of its
/// `.credentials.json`), so it never races a refresh of the same login, and
/// sends `POST …/reset_rate_limits` once.
struct HolderTransport {
    client: CloudClient,
    login: AccountLogin,
}

impl ResetClaimTransport for HolderTransport {
    async fn send(&self, request: &ResetClaimSend) -> ClaimSendOutcome {
        let Some(org) = self.login.organization_uuid.as_deref() else {
            return ClaimSendOutcome::Refused {
                status: 0,
                message: "the login names no organization".to_owned(),
            };
        };
        let Some(claim) = ResetClaimRequest::new(org, &request.grant_id, &request.request_id)
        else {
            return ClaimSendOutcome::Refused {
                status: 0,
                message: "a malformed grant or request id".to_owned(),
            };
        };
        // The held-login lock (CLD-M6): the registry account's lock when the
        // login is held, else the lock of the operator's own login file.
        let held = match crate::agent::repo_llm_policy::process_credentials_config() {
            Ok(credentials) => ah_credentials::claude_full_login::lock_cloud_login(
                &credentials,
                &self.login.account,
            )
            .await
            .map_err(|e| e.to_string()),
            Err(e) => Err(format!("{e:#}")),
        };
        let _held = match held {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                let path = self.login.config_dir.join(ah_claude_cloud::token::CREDENTIALS_FILE);
                match ah_credentials::storage::lock_login_file(&path).await {
                    Ok(lock) => lock,
                    Err(error) => {
                        // Not sent: nothing can have been spent.
                        return ClaimSendOutcome::Refused {
                            status: 0,
                            message: format!("the held-login lock was not taken: {error}"),
                        };
                    }
                }
            }
            Err(error) => {
                return ClaimSendOutcome::Refused {
                    status: 0,
                    message: format!("the held-login lock was not taken: {error}"),
                };
            }
        };
        match self.client.reset_rate_limits(&claim).await {
            ClaimSend::Answered(answer) => ClaimSendOutcome::Answered {
                result: match &answer.result {
                    ClaimResult::Unrecognized(value) => value.clone(),
                    known => known.as_str().to_owned(),
                },
                reason: answer.reason,
                resets_left: answer.resets_left,
                cleared: answer.cleared,
            },
            ClaimSend::Refused { status, message } => ClaimSendOutcome::Refused { status, message },
            ClaimSend::Unknown { detail } => ClaimSendOutcome::Unknown { detail },
        }
    }
}

/// The transport of a claimer that never sends (`clear`).
struct NoSend;

impl ResetClaimTransport for NoSend {
    async fn send(&self, _request: &ResetClaimSend) -> ClaimSendOutcome {
        ClaimSendOutcome::Refused {
            status: 0,
            message: "this claimer does not send".to_owned(),
        }
    }
}

/// What one account's claim decision came to.
#[derive(Debug, Serialize)]
pub(super) struct ClaimReport {
    pub(super) account: String,
    /// `would_claim` (dry run), the provider's `result`, `refused`, or a
    /// skip code (`no_queued_work`, `cannot_launch`, `not_at_limit`,
    /// `resets_soon`, `no_usable_grant`, `claim_already_open`,
    /// `account_frozen`, `claim_outcome_unknown`, `read_failed`, `no_login`).
    pub(super) outcome: String,
    /// Whether a request was sent.
    pub(super) sent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) claim: Option<ClaimView>,
}

#[derive(Debug, Serialize)]
pub(super) struct ClaimView {
    request_id_prefix: String,
    grant_kind: Option<String>,
    grant_ends_at_ms: Option<i64>,
    limited_window: Option<String>,
    natural_reset_at_ms: Option<i64>,
    queue_depth: u32,
    trigger: &'static str,
    resets_left: Option<u32>,
    cleared: Option<String>,
    reason: Option<String>,
}

impl ClaimView {
    fn of(row: &ResetClaimRow) -> Self {
        Self {
            request_id_prefix: row.request_id.chars().take(8).collect(),
            grant_kind: row.grant_kind.clone(),
            grant_ends_at_ms: row.grant_ends_at_ms,
            limited_window: row.limited_window.clone(),
            natural_reset_at_ms: row.natural_reset_at_ms,
            queue_depth: row.queue_depth,
            trigger: row.trigger.as_str(),
            resets_left: row.resets_left,
            cleared: row.cleared.clone(),
            reason: row.reason.clone(),
        }
    }
}

impl ClaimReport {
    fn skipped(account: &str, outcome: &str, detail: Option<String>) -> Self {
        Self {
            account: account.to_owned(),
            outcome: outcome.to_owned(),
            sent: false,
            detail,
            claim: None,
        }
    }

    /// Whether a reset was claimed (the provider answered `reset`).
    pub(super) fn reset(&self) -> bool {
        self.outcome == "reset"
    }

    fn into_result(self, ctx: &Ctx) -> CmdResult<()> {
        let code = match self.outcome.as_str() {
            "would_claim" | "reset" | "already_used" => return Ok(()),
            "claim_outcome_unknown" => "reset_claim_unknown",
            _ => "reset_not_claimed",
        };
        let mut failure = CloudCommandFailed::new(
            code,
            format!("{}: {}", self.account, self.outcome),
            ctx.json,
        );
        failure.answered = true;
        Err(failure)
    }
}

/// Decide one account's claim and make it when CLD-AREQ17 allows (module
/// docs). Never fails: every way it ends is a [`ClaimReport`].
pub(super) async fn claim_for(
    ctx: &Ctx,
    s: &Settings,
    registry: &Registry,
    account: &str,
    trigger: ResetClaimTrigger,
    queued: u32,
    dry_run: bool,
) -> ClaimReport {
    if queued == 0 {
        // The gate's first condition, checked before any request is made.
        return ClaimReport::skipped(account, "no_queued_work", None);
    }
    let login = match s.logins().login(account).await {
        Ok(login) => login,
        Err(e) => return ClaimReport::skipped(account, "no_login", Some(e.to_string())),
    };
    let preflights = registry.preflights(account).await.unwrap_or_default();
    let can_launch = launch_gate(
        &preflights,
        &[],
        launcher_now_ms(),
        s.preflight_max_age_ms(),
    )
    .is_ok();
    // A claim-time reading: the grants and the windows as they are now.
    let resets = match read_account(ctx, s, registry, &login, UsageRead::CedarEmber).await {
        Ok(resets) => resets,
        Err(e) => return ClaimReport::skipped(account, "read_failed", Some(e)),
    };
    let input = ClaimInput {
        account: account.to_owned(),
        trigger,
        context: ClaimContext {
            queued_work: queued,
            can_launch,
            windows: resets.windows,
            grants: resets.resets.map(|r| r.grants).unwrap_or_default(),
            now_ms: launcher_now_ms(),
        },
    };
    if dry_run {
        return match claim_gate(&input.context) {
            Ok(choice) => ClaimReport {
                account: account.to_owned(),
                outcome: "would_claim".to_owned(),
                sent: false,
                detail: Some(format!(
                    "a {} grant (ends {}) for {} (resets by itself {})",
                    choice.grant.kind.unwrap_or("?"),
                    choice.grant.ends_at_ms.map_or_else(|| "-".to_owned(), rfc3339),
                    choice.limited_window,
                    choice.natural_reset_at_ms.map_or_else(|| "-".to_owned(), rfc3339),
                )),
                claim: None,
            },
            Err(reason) => ClaimReport::skipped(account, reason.code(), None),
        };
    }
    let client = match client_of(ctx, &login) {
        Ok(client) => client,
        Err(e) => return ClaimReport::skipped(account, "no_login", Some(e.to_string())),
    };
    let claimer = ResetClaimer::new(
        registry.database().pool().clone(),
        registry.org_id(),
        s.host(),
        HolderTransport { client, login },
    )
    .with_retries(3, Duration::from_secs(5));
    let claimed = claimer.claim(&input).await;
    if let Ok(row) = &claimed {
        if row.result.as_deref() == Some("reset") {
            // A post-claim reading, so that the account's registry reading
            // shows the cleared window and the launcher may use it at once.
            if let Ok(login) = s.logins().login(account).await {
                if let Err(error) =
                    read_account(ctx, s, registry, &login, UsageRead::CedarEmber).await
                {
                    tracing::warn!(%error, account, "cloud resets: no post-claim reading");
                }
            }
        }
    }
    match claimed {
        Ok(row) => ClaimReport {
            account: account.to_owned(),
            outcome: row.result.clone().unwrap_or_else(|| "unknown".to_owned()),
            sent: true,
            detail: row.detail.clone(),
            claim: Some(ClaimView::of(&row)),
        },
        Err(ResetClaimError::Skipped(skip)) => ClaimReport {
            account: account.to_owned(),
            outcome: skip.code().to_owned(),
            sent: matches!(skip, ClaimSkip::OutcomeUnknown { .. }),
            detail: None,
            claim: None,
        },
        Err(ResetClaimError::Store(e)) => {
            ClaimReport::skipped(account, "registry", Some(e.to_string()))
        }
    }
}

fn print_claims(ctx: &Ctx, reports: &[ClaimReport]) -> CmdResult<()> {
    if ctx.json {
        return ctx.print_json(&json!({"claims": reports}));
    }
    for r in reports {
        ctx.print_line(format!(
            "{}\t{}{}",
            r.account,
            r.outcome,
            r.detail.as_deref().map(|d| format!("\t{d}")).unwrap_or_default()
        ))?;
    }
    Ok(())
}

fn print_log(ctx: &Ctx, rows: &[ResetClaimRow]) -> CmdResult<()> {
    if ctx.json {
        let claims: Vec<_> = rows
            .iter()
            .map(|r| {
                json!({
                    "request_id_prefix": r.request_id.chars().take(8).collect::<String>(),
                    "account": r.account,
                    "grant_kind": r.grant_kind,
                    "grant_ends_at_ms": r.grant_ends_at_ms,
                    "trigger": r.trigger.as_str(),
                    "queue_depth": r.queue_depth,
                    "limited_window": r.limited_window,
                    "natural_reset_at_ms": r.natural_reset_at_ms,
                    "host": r.host,
                    "state": r.state.as_str(),
                    "send_attempts": r.send_attempts,
                    "result": r.result,
                    "reason": r.reason,
                    "resets_left": r.resets_left,
                    "cleared": r.cleared,
                    "detail": r.detail,
                    "created_at_ms": r.created_at_ms,
                    "updated_at_ms": r.updated_at_ms,
                })
            })
            .collect();
        return ctx.print_json(&json!({"claims": claims}));
    }
    for r in rows {
        ctx.print_line(format!(
            "{}\t{}\t{}\t{}\tqueue {}\t{} {}\t{}",
            rfc3339(r.created_at_ms),
            r.account,
            r.trigger.as_str(),
            r.grant_kind.as_deref().unwrap_or("?"),
            r.queue_depth,
            r.state.as_str(),
            r.result.as_deref().unwrap_or("-"),
            r.detail.as_deref().unwrap_or(""),
        ))?;
    }
    Ok(())
}
