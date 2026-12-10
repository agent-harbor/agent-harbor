// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials relogin <ACCOUNT>` and `ah credentials materialize
//! <ACCOUNT> --claude-config-dir <DIR> [--relogin]`: the unattended re-login
//! and the launch materialization of a held Claude full login (Cloud Sessions
//! CLD-M1; `specs/Credential-Minting-and-Sync.md` § "Full-Login Consent Mint
//! and Custody (CLD-M1)", `specs/CLI/credentials.md`).
//!
//! The library steps are `ah_credentials::claude_full_relogin::relogin` and
//! `materialize_or_relogin`. This module supplies their browser work over the
//! account's managed Agent Browser Profile, one browser at a time, each
//! taking and releasing the profile lock:
//!
//! * the consent mint: the CDP consent transport of `mint --full-login`
//!   ([`ah_credentials::claude_full_login::CdpConsentTransport`]) on the
//!   profile's Chromium directory;
//! * the email sign-in: the CM5 email-login driver in its headed window over
//!   the same profile ([`super::email_login::run_login`]), taking the mail
//!   from the account's login channel (Apple Mail on a Mac whose Mail.app
//!   syncs the sign-in mail, else the login mailbox or the IMAP-read inbox),
//!   then recording the signed-in origin as
//!   `ah credentials email-forwarding login` does.
//!
//! Nothing here prints a token, a code, an address or a uuid.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use ah_credentials::claude_email_login::{ClaudeLoginError, ClaudeLoginReport, LoginOutcome};
use ah_credentials::claude_full_login::{
    CdpConsentTransport, DEFAULT_LAUNCH_MARGIN, FullLoginEndpoints, FullLoginError,
    FullLoginRequest, MintedFullLogin, StoreOutcome, mint_full_login,
};
use ah_credentials::claude_full_relogin::{
    ReloginDriver, ReloginError, ReloginReport, SignInFailure, SignInOutcome,
    materialize_or_relogin, relogin,
};
use ah_credentials::{AccountRegistry, AgentSoftware, CredentialsConfig};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::json;

use super::cdp_consent::{CdpMintSettings, ProfileSource, browser_executable, browser_launch};
use super::email_login::ClaudeLoginArgs;
use super::mint::FullLoginSettings;
use crate::config::ConfigResult;

/// The options of a re-login (`relogin`, and `materialize --relogin`).
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ReloginArgs {
    /// The email sign-in: the profile (default: the account's recorded one),
    /// the address, the channel and its limits.
    #[command(flatten)]
    pub sign_in: ClaudeLoginArgs,
    /// The Claude account the login must belong to, when the stored login
    /// records none (12 to 64 hex characters of the SHA-256 of its uuid).
    #[arg(long, value_name = "FINGERPRINT")]
    pub expect_account_fingerprint: Option<String>,
    /// The consent browser (`--browser-bin`, `--headless`, `--page-timeout`).
    #[command(flatten)]
    pub cdp: CdpMintSettings,
    /// The provider endpoints (test and diagnostic knobs).
    #[command(flatten)]
    pub endpoints: FullLoginSettings,
}

/// The email sign-in of a re-login, separated so a test can run the real
/// driver in another browser ([`ProfileReloginDriver::with_sign_in`]).
#[async_trait::async_trait]
pub trait EmailSignIn: Send {
    /// Sign the profile in through the email channel; `force`: even when it
    /// looks signed in ([`ReloginDriver::sign_in`]).
    async fn sign_in(
        &mut self,
        force: bool,
    ) -> Result<std::result::Result<ClaudeLoginReport, ClaudeLoginError>>;
}

/// The production [`EmailSignIn`]: the headed email-login window over the
/// managed profile, then the signed-in record of the profile.
struct WindowSignIn<'a> {
    config: &'a ConfigResult,
    credentials_config: CredentialsConfig,
    account: String,
    args: ClaudeLoginArgs,
}

#[async_trait::async_trait]
impl EmailSignIn for WindowSignIn<'_> {
    async fn sign_in(
        &mut self,
        force: bool,
    ) -> Result<std::result::Result<ClaudeLoginReport, ClaudeLoginError>> {
        let mut args = self.args.clone();
        args.force_sign_in |= force;
        let (_, outcome) = super::email_login::sign_in_account(
            self.config,
            &self.credentials_config,
            &self.account,
            &args,
        )
        .await?;
        Ok(outcome)
    }
}

/// The CLI's [`ReloginDriver`] over one managed profile (module
/// documentation).
pub struct ProfileReloginDriver<'a> {
    profile: String,
    cdp: CdpMintSettings,
    sign_in: Box<dyn EmailSignIn + 'a>,
}

impl<'a> ProfileReloginDriver<'a> {
    /// A driver whose email sign-in is `sign_in` (a test's, or
    /// [`WindowSignIn`]).
    pub fn with_sign_in(
        profile: String,
        cdp: CdpMintSettings,
        sign_in: Box<dyn EmailSignIn + 'a>,
    ) -> Self {
        Self {
            profile,
            cdp,
            sign_in,
        }
    }
}

#[async_trait::async_trait]
impl ReloginDriver for ProfileReloginDriver<'_> {
    async fn mint(
        &mut self,
        request: &FullLoginRequest,
    ) -> std::result::Result<MintedFullLogin, FullLoginError> {
        let browser = |e: anyhow::Error| FullLoginError::Browser(format!("{e:#}"));
        let executable = browser_executable(self.cdp.browser_bin.as_deref()).map_err(browser)?;
        let profile =
            super::cdp_consent::open_profile(&ProfileSource::Managed(self.profile.clone()))
                .map_err(browser)?;
        let launch = browser_launch(&self.cdp, executable, &profile).map_err(browser)?;
        let mut transport = CdpConsentTransport::new(launch);
        if let Some(secs) = self.cdp.page_timeout {
            transport.page_timeout = Duration::from_secs(secs);
            transport.callback_timeout = Duration::from_secs(secs);
        }
        transport.approver =
            super::cdp_consent::full_login_approver(&self.cdp, &self.profile, false)
                .map_err(browser)?;
        let minted = mint_full_login(&mut transport, request).await;
        // The browser has ended; the profile is free for the next step.
        drop(profile);
        minted
    }

    async fn sign_in(&mut self, force: bool) -> std::result::Result<SignInOutcome, SignInFailure> {
        match self.sign_in.sign_in(force).await {
            Ok(Ok(report)) => Ok(match report.outcome {
                LoginOutcome::SignedIn => SignInOutcome::SignedIn,
                LoginOutcome::AlreadySignedIn => SignInOutcome::AlreadySignedIn,
            }),
            Ok(Err(error)) => Err(SignInFailure {
                code: error.code().to_string(),
                message: error.to_string(),
            }),
            Err(error) => Err(SignInFailure {
                code: "window".to_string(),
                message: format!("{error:#}"),
            }),
        }
    }
}

/// The endpoints, the request and the driver of a re-login of `account`.
async fn plan_relogin<'a>(
    config: &'a ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    args: &ReloginArgs,
) -> Result<(
    FullLoginEndpoints,
    FullLoginRequest,
    ProfileReloginDriver<'a>,
)> {
    let endpoints = endpoints_of(&args.endpoints)?;
    let registry = AccountRegistry::new(credentials_config.clone());
    registry.load().await?;
    let local = registry
        .find_account(account)
        .await
        .filter(|a| a.agent == AgentSoftware::Claude)
        .ok_or_else(|| anyhow!("no Claude account '{account}' in the local credential registry"))?;
    let profile = args
        .sign_in
        .browser_profile
        .clone()
        .or_else(|| local.browser_profile.clone())
        .ok_or_else(|| {
            anyhow!(
                "account '{}' records no browser profile; pass --browser-profile <NAME> (the \
                 managed profile its full login was minted in)",
                local.name
            )
        })?;
    let mut sign_in = args.sign_in.clone();
    sign_in.browser_profile = Some(profile.clone());
    let mut request = FullLoginRequest::new(endpoints.clone());
    request.expected_account = args.expect_account_fingerprint.clone();
    let driver = ProfileReloginDriver::with_sign_in(
        profile,
        args.cdp.clone(),
        Box::new(WindowSignIn {
            config,
            credentials_config: credentials_config.clone(),
            account: local.name.clone(),
            args: sign_in,
        }),
    );
    Ok((endpoints, request, driver))
}

fn endpoints_of(settings: &FullLoginSettings) -> Result<FullLoginEndpoints> {
    FullLoginEndpoints::with_overrides(
        settings.authorize_url.as_deref(),
        settings.token_url.as_deref(),
        settings.profile_url.as_deref(),
    )
    .and_then(|e| e.with_claude_ai_origin(settings.claude_ai_origin.as_deref()))
    .map_err(|e| anyhow!("{e} [{}]", e.code()))
}

fn relogin_failure(error: &ReloginError) -> anyhow::Error {
    anyhow!("{error} [{}]", error.code())
}

fn report_json(report: &ReloginReport) -> serde_json::Value {
    json!({
        "account": report.account,
        "claudeAccount": report.account_fingerprint,
        "signedInByEmail": report.signed_in_by_email,
        "outcome": match report.outcome {
            StoreOutcome::NewCustody => "new-custody",
            StoreOutcome::Reauthenticated => "reauthenticated",
        },
        "scopes": report.scopes,
    })
}

fn print_report(report: &ReloginReport) -> Result<()> {
    let mut out = std::io::stdout().lock();
    writeln!(
        out,
        "✓ Re-logged in Claude account '{}' (Claude account {}){}; held on this device",
        report.account,
        report.account_fingerprint,
        if report.signed_in_by_email {
            ", after signing its browser profile in through the email channel"
        } else {
            ""
        },
    )?;
    writeln!(out, "  Scopes: {}", report.scopes.join(" "))?;
    Ok(())
}

/// `ah credentials relogin <ACCOUNT>`.
pub async fn run_relogin_command(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    args: ReloginArgs,
    reset_backoff: bool,
    json: bool,
) -> Result<()> {
    let (_, request, mut driver) = plan_relogin(config, credentials_config, account, &args).await?;
    if reset_backoff {
        let registry = AccountRegistry::new(credentials_config.clone());
        registry.load().await?;
        let held = registry
            .find_account(account)
            .await
            .filter(|a| a.agent == AgentSoftware::Claude)
            .ok_or_else(|| {
                anyhow!("no Claude account '{account}' in the local credential registry")
            })?;
        ah_credentials::claude_full_relogin::reset_relogin_backoff(credentials_config, &held)
            .await
            .map_err(|e| anyhow!("{e} [{}]", e.code()))?;
    }
    let report = relogin(credentials_config, account, &mut driver, &request)
        .await
        .map_err(|e| relogin_failure(&e))?;
    if json {
        let mut value = report_json(&report);
        value["action"] = json!("relogin");
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        print_report(&report)?;
    }
    Ok(())
}

/// `ah credentials materialize` options.
#[derive(Debug, Clone, clap::Args)]
pub struct MaterializeArgs {
    /// The account's own Claude Code configuration directory (never the
    /// default `~/.claude`).
    #[arg(long, value_name = "DIR")]
    pub claude_config_dir: PathBuf,
    /// Refresh first when the access token expires within this many minutes
    /// (at least 10: a smaller value is raised, so Claude Code never reaches
    /// its own five-minute refresh with the placeholder during a launch).
    #[arg(long, default_value_t = DEFAULT_LAUNCH_MARGIN.as_secs() / 60,
          value_parser = clap::value_parser!(u64).range(0..=24 * 60))]
    pub margin_minutes: u64,
    /// When the held login is dead (the provider refused its refresh token),
    /// re-login through the account's browser profile and email channel
    /// first. Without it the command fails and opens no browser.
    #[arg(long)]
    pub relogin: bool,
    /// The re-login's options.
    #[command(flatten)]
    pub relogin_args: ReloginArgs,
}

/// Refuse the default Claude Code configuration directory: a launch host
/// never uses it (CLD-AREQ6).
fn refuse_default_config_dir(dir: &std::path::Path) -> Result<()> {
    let Some(home) = dirs::home_dir() else {
        return Ok(());
    };
    let default = home.join(".claude");
    let same = |a: &std::path::Path, b: &std::path::Path| match (a.canonicalize(), b.canonicalize())
    {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    if same(dir, &default) || same(dir, &home) {
        bail!(
            "--claude-config-dir {} is the default Claude Code login; materialize into the \
             account's own directory",
            dir.display()
        );
    }
    Ok(())
}

/// `ah credentials materialize <ACCOUNT> --claude-config-dir <DIR>`.
pub async fn run_materialize_command(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    args: MaterializeArgs,
    json: bool,
) -> Result<()> {
    refuse_default_config_dir(&args.claude_config_dir)?;
    let registry = AccountRegistry::new(credentials_config.clone());
    registry.load().await?;
    let local = registry
        .find_account(account)
        .await
        .filter(|a| a.agent == AgentSoftware::Claude)
        .ok_or_else(|| anyhow!("no Claude account '{account}' in the local credential registry"))?;
    let margin = Duration::from_secs(args.margin_minutes * 60);
    let (endpoints, request, mut driver) = if args.relogin {
        let (endpoints, request, driver) =
            plan_relogin(config, credentials_config, &local.name, &args.relogin_args).await?;
        (endpoints, Some(request), Some(driver))
    } else {
        (endpoints_of(&args.relogin_args.endpoints)?, None, None)
    };
    let refresh = endpoints.refresh_endpoints(None).map_err(|e| anyhow!("{e} [{}]", e.code()))?;
    let pair = match (driver.as_mut(), request.as_ref()) {
        (Some(driver), Some(request)) => Some((driver as &mut dyn ReloginDriver, request)),
        _ => None,
    };
    let (materialized, report) = materialize_or_relogin(
        credentials_config,
        &local,
        &args.claude_config_dir,
        margin,
        &refresh,
        pair,
    )
    .await
    .map_err(|e| {
        let hint = match &e {
            ReloginError::FullLogin(inner)
                if ah_credentials::claude_full_relogin::needs_relogin(inner) && !args.relogin =>
            {
                format!(
                    "; run `ah credentials relogin {}` or pass --relogin",
                    local.name
                )
            }
            _ => String::new(),
        };
        anyhow!("{e} [{}]{hint}", e.code())
    })
    .context("materialize the Claude full login")?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "materialize",
                "account": local.name,
                "claudeConfigDir": args.claude_config_dir,
                "credentialsFile": materialized.credentials_file,
                "expiresAt": materialized.expires_at.to_rfc3339(),
                "refreshed": materialized.refreshed,
                "unsetEnv": materialized.env_removals(),
                "relogin": report.as_ref().map(report_json),
            }))?
        );
    } else {
        if let Some(report) = &report {
            print_report(report)?;
        }
        let mut out = std::io::stdout().lock();
        writeln!(
            out,
            "✓ Materialized Claude account '{}' into {} (access token valid until {}{})",
            local.name,
            args.claude_config_dir.display(),
            materialized.expires_at.to_rfc3339(),
            if materialized.refreshed {
                ", refreshed"
            } else {
                ""
            },
        )?;
        writeln!(
            out,
            "  Launch with CLAUDE_CONFIG_DIR={} and unset: {}",
            args.claude_config_dir.display(),
            materialized.env_removals().join(" ")
        )?;
    }
    Ok(())
}
