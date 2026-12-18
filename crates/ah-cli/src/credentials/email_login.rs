// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials email-forwarding login <ACCOUNT>`: the live Claude
//! email-login driver at the command line, and the pieces of it the Tier-2
//! probe trigger and the login-acquisition orchestrator reuse
//! (`specs/Email-Login-Link-Forwarding.md` § "Claude Email-Login Driver
//! (CM5)"; Credential-Automation M23 / CM5).
//!
//! The library driver is `ah_credentials::claude_email_login`. This module
//! decides *where* it runs:
//!
//! * [`plan_claude_login`] — validate the options and resolve, before
//!   anything opens: the account's Agent Browser Profile (`--browser-profile`,
//!   else the account's recorded one; a throw-away profile is refused,
//!   because the session must outlive the window), the address Claude mails
//!   (`--account-email`, else the profile's login expectation for the sign-in
//!   origin), the email channel (`--channel`: the login mailbox the account
//!   was set up on, or the IMAP-read inbox), and the site (`https://claude.ai`
//!   unless `--sign-in-url` names another https origin);
//! * [`open_channel`] — the [`LoginMailChannel`] of that choice
//!   (`RestLoginMailChannel` or `ImapLoginLinkInbox`);
//! * [`run_login`] — the window (a headed real Chromium over the managed
//!   profile on the operator's display, [`ElectronSetupBrowser`]), the run,
//!   then [`record_signed_in`] (the profile's `authenticatedOrigins` and login
//!   expectation, and the account's `browser_profile`). The session itself
//!   stays in the profile's cookie store; nothing here reads it.
//! * [`ElectronSignInMailRequester`] — `--probe-trigger driver`: request the
//!   sign-in mail in a visible window over a throw-away profile.
//!
//! Nothing here prints or logs the account's address, the login address, the
//! link, the code or a cookie.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::sync::Arc;
use std::time::Duration;

use agent_browser_profiles::{AuthMethod, AuthenticatedOrigin, LoginExpectation, ProfileMetadata};
use ah_credentials::claude_email_login::{
    ClaudeLoginError, ClaudeLoginOptions, ClaudeLoginReport, ClaudeSignInSite, LoginOutcome,
    MAX_ATTEMPTS, SignInMailRequester, drive_claude_email_login, request_sign_in_mail,
};
use ah_credentials::forwarding_setup::{OperatorPrompter, SetupCancel};
use ah_credentials::two_factor::VaultTwoFactorStore;
use ah_credentials::{Account, AccountRegistry, CredentialsConfig, LoginMailChannel};
use anyhow::{Context, Result, anyhow, bail};
use clap::ValueEnum;
use serde_json::json;
use zeroize::Zeroizing;

use super::email_forwarding::{RestLoginMailChannel, resolve_client};
use super::email_forwarding_agent::TerminalOperator;
use super::email_forwarding_apple_mail::{
    AppleMailLoginLinkInbox, AppleMailStore, LOCAL_MAIL_HOST, LocalMailHost, MailHost,
    OsascriptMailApp, RemoteMailHost,
};
use super::email_forwarding_imap::{
    FileImapReadAudit, IMAP_FACTOR_LABEL, ImapLoginLinkInbox, ImapTlsArg, load_factor,
    production_tls,
};
use super::setup_browser::{
    AgentSetupBrowserOptions, ElectronSetupBrowser, SetupDisplay, SetupProfile,
};
use super::vault_unlock::resolve_vault_passphrase;
use crate::config::ConfigResult;

/// The bounds of `--window-seconds` (the server caps a pending login's window
/// at 900 seconds and opens none shorter than 60).
pub const WINDOW_RANGE: std::ops::RangeInclusive<u64> = 60..=900;
/// The bounds of `--step-up-timeout-seconds`.
pub const STEP_UP_RANGE: std::ops::RangeInclusive<u64> = 30..=3600;

/// `--channel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum LoginChannelArg {
    /// The login mailbox when the account has one, else the IMAP-read
    /// inbox when it has that factor.
    #[default]
    Auto,
    /// The login mailbox on the account's server (forwarded mail).
    LoginMailbox,
    /// The opt-in IMAP-read inbox (`setup --mode imap-read`).
    ImapRead,
    /// Apple Mail's store on this Mac (the sign-in mail Mail.app already
    /// syncs; needs Full Disk Access).
    AppleMail,
}

/// The `login` options.
#[derive(Debug, Clone, Default, clap::Args)]
pub struct ClaudeLoginArgs {
    /// The Agent Browser Profile to sign in (default: the account's recorded
    /// profile). A throw-away profile is not offered: the session must
    /// outlive the window.
    #[arg(long)]
    pub browser_profile: Option<String>,
    /// The address Claude mails (default: the profile's login expectation
    /// for the sign-in origin).
    #[arg(long)]
    pub account_email: Option<String>,
    /// Which email channel the sign-in mail is taken from.
    #[arg(long, value_enum, default_value_t = LoginChannelArg::Auto)]
    pub channel: LoginChannelArg,
    /// Each pending login's window (60-900 seconds; default 300).
    #[arg(long)]
    pub window_seconds: Option<u64>,
    /// How many sign-in mails may be requested (1-3; default 2, one resend).
    #[arg(long)]
    pub attempts: Option<u32>,
    /// How long to wait for you at a human check (30-3600 seconds; default
    /// 600). Agent Harbor never solves one.
    #[arg(long)]
    pub step_up_timeout_seconds: Option<u64>,
    /// Another https sign-in origin than https://claude.ai (its origin is the
    /// only one the window loads and the only one a mailed link may be on).
    #[arg(long)]
    pub sign_in_url: Option<String>,
    /// `--channel imap-read`: the vault passphrase (flag →
    /// AH_VAULT_PASSPHRASE → prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
    /// `--channel login-mailbox`: the server (NAME or URL); defaults to the
    /// account's recorded server.
    #[arg(long)]
    pub server: Option<String>,
    /// `--channel apple-mail`: the Macs whose Mail.app holds the account's
    /// sign-in mail: `local` (this host, read by this process) and ssh
    /// hosts, polled together (default: `local`).
    #[arg(
        long = "mail-host",
        value_name = "HOST",
        env = "AH_APPLE_MAIL_HOSTS",
        value_delimiter = ','
    )]
    pub mail_hosts: Vec<String>,
    /// Request the sign-in mail even when the profile looks signed in, on
    /// Claude's re-authentication page (`/login?reauth=1`): what a re-login
    /// does when the consent page asks the profile to sign in again.
    #[arg(long)]
    pub force_sign_in: bool,
}

/// Which channel a run takes its mail from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelChoice {
    /// The login mailbox on `server` (`None`: `ah login`'s default).
    LoginMailbox {
        /// The server.
        server: Option<String>,
    },
    /// The IMAP-read inbox.
    ImapRead,
    /// Apple Mail's stores on the listed hosts (`local` and ssh hosts).
    AppleMail,
}

impl ChannelChoice {
    /// The stable name used in reports.
    pub fn name(&self) -> &'static str {
        match self {
            Self::LoginMailbox { .. } => "login-mailbox",
            Self::ImapRead => "imap-read",
            Self::AppleMail => "apple-mail",
        }
    }
}

/// A validated `login` request: everything a run needs, nothing opened yet.
#[derive(Debug, Clone)]
pub struct ClaudeLoginPlan {
    /// The Agent Browser Profile to sign in.
    pub browser_profile: String,
    /// The channel.
    pub channel: ChannelChoice,
    /// The site.
    pub site: ClaudeSignInSite,
    /// The driver's options (the account and its address inside).
    pub options: ClaudeLoginOptions,
}

/// What [`plan_claude_login`] knows about the account's surroundings (the
/// production lookups, or a test's).
pub struct LoginContext<'a> {
    /// The profile's metadata, by name (`None`: no such profile).
    pub profile: &'a dyn Fn(&str) -> Option<ProfileMetadata>,
    /// Whether the account has the IMAP-read factor.
    pub has_imap_factor: bool,
    /// Whether this host has an Apple Mail store (macOS, `~/Library/Mail`).
    pub has_apple_mail: bool,
}

/// The username a profile expects on `origin`, if one is recorded.
fn expected_username(metadata: &ProfileMetadata, origin: &str) -> Option<String> {
    metadata
        .login_expectations
        .iter()
        .find(|e| e.origins.iter().any(|o| o.trim_end_matches('/') == origin))
        .and_then(|e| e.username.clone())
        .filter(|u| !u.trim().is_empty())
}

/// Validate `args` for `account` (module documentation). Every refusal comes
/// before a window opens or a login is opened.
pub fn plan_claude_login(
    account: &Account,
    args: &ClaudeLoginArgs,
    context: &LoginContext<'_>,
) -> Result<ClaudeLoginPlan> {
    if account.agent != ah_credentials::AgentSoftware::Claude {
        bail!(
            "account '{}' is a {} account; the email-login driver signs in to Claude only",
            account.name,
            account.agent.cli_arg()
        );
    }
    let site = match &args.sign_in_url {
        Some(url) => ClaudeSignInSite::with_origin(url).map_err(|e| anyhow!("{e}"))?,
        None => ClaudeSignInSite::production(),
    };
    let browser_profile = args
        .browser_profile
        .clone()
        .or_else(|| account.browser_profile.clone())
        .ok_or_else(|| {
            anyhow!(
                "account '{}' has no browser profile; pass --browser-profile <NAME> (an \
                     existing Agent Browser Profile, which keeps the session) (no-browser-profile)",
                account.name
            )
        })?;
    agent_browser_profiles::validate_profile_name(&browser_profile)
        .map_err(|e| anyhow!("--browser-profile: {e}"))?;
    let metadata = (context.profile)(&browser_profile).ok_or_else(|| {
        anyhow!(
            "browser profile '{browser_profile}' does not exist; create it with `ah \
             browser-profiles create {browser_profile}` (no-browser-profile)"
        )
    })?;
    let account_email = args
        .account_email
        .clone()
        .or_else(|| expected_username(&metadata, site.origin()))
        .ok_or_else(|| {
            anyhow!(
                "no sign-in address for account '{}': pass --account-email, or record it as the \
                 profile's login expectation for {} (no-account-email)",
                account.name,
                site.origin()
            )
        })?;
    let channel = match args.channel {
        LoginChannelArg::LoginMailbox => ChannelChoice::LoginMailbox {
            server: args.server.clone().or_else(|| account.login_mailbox_server.clone()),
        },
        LoginChannelArg::ImapRead => ChannelChoice::ImapRead,
        LoginChannelArg::AppleMail => ChannelChoice::AppleMail,
        LoginChannelArg::Auto => {
            // Where Mail.app holds every account's sign-in mail, it is the
            // channel (CLD-AREQ6); a named server still selects the login
            // mailbox.
            if (context.has_apple_mail || !args.mail_hosts.is_empty()) && args.server.is_none() {
                ChannelChoice::AppleMail
            } else if args.server.is_some() || account.login_mailbox_server.is_some() {
                ChannelChoice::LoginMailbox {
                    server: args.server.clone().or_else(|| account.login_mailbox_server.clone()),
                }
            } else if context.has_imap_factor {
                ChannelChoice::ImapRead
            } else {
                bail!(
                    "account '{}' has no email channel: set one up with `ah credentials \
                     email-forwarding setup {}` (no-email-channel)",
                    account.name,
                    account.name
                )
            }
        }
    };
    if matches!(channel, ChannelChoice::ImapRead | ChannelChoice::AppleMail)
        && args.server.is_some()
    {
        bail!(
            "--server needs --channel login-mailbox ({} uses no server)",
            channel.name()
        );
    }
    if channel != ChannelChoice::AppleMail && !args.mail_hosts.is_empty() {
        bail!("--mail-host needs --channel apple-mail");
    }
    if channel != ChannelChoice::ImapRead && args.vault_passphrase.is_some() {
        bail!("--vault-passphrase needs --channel imap-read");
    }
    let mut options = ClaudeLoginOptions::new(&account.name, account_email);
    let window = args.window_seconds.unwrap_or(300);
    if !WINDOW_RANGE.contains(&window) {
        bail!("--window-seconds must be between 60 and 900");
    }
    options.window = Some(Duration::from_secs(window));
    options.attempts = args.attempts.unwrap_or(2);
    if !(1..=MAX_ATTEMPTS).contains(&options.attempts) {
        bail!("--attempts must be between 1 and {MAX_ATTEMPTS}");
    }
    let step_up = args.step_up_timeout_seconds.unwrap_or(600);
    if !STEP_UP_RANGE.contains(&step_up) {
        bail!("--step-up-timeout-seconds must be between 30 and 3600");
    }
    options.step_up_timeout = Some(Duration::from_secs(step_up));
    options.force_sign_in = args.force_sign_in;
    Ok(ClaudeLoginPlan {
        browser_profile,
        channel,
        site,
        options,
    })
}

/// Whether `account` has the IMAP-read factor (its metadata is read without
/// the vault passphrase).
pub async fn has_imap_factor(credentials_config: &CredentialsConfig, account: &str) -> bool {
    let store = VaultTwoFactorStore::new(credentials_config.clone(), String::new());
    matches!(
        store.metadata(account, IMAP_FACTOR_LABEL).await,
        Ok(Some(_))
    )
}

/// Whether this host has an Apple Mail store: macOS with a
/// `~/Library/Mail` directory (whose existence is visible without Full Disk
/// Access; reading it is not).
pub fn has_apple_mail() -> bool {
    cfg!(target_os = "macos") && AppleMailStore::user_mail_dir().is_some_and(|dir| dir.is_dir())
}

/// A profile's metadata by name, from the Agent Browser Profiles directory.
pub fn read_profile(name: &str) -> Option<ProfileMetadata> {
    let dir = agent_browser_profiles::resolve_profile_dir(Some(name)).ok()?;
    agent_browser_profiles::load_profile(&dir).ok().map(|p| p.metadata)
}

/// The Apple Mail hosts of `names` (`local` and ssh hosts; `local` alone
/// when empty), each proven readable. A host that is not is reported by its
/// named failure (`full-disk-access-missing`, `mail-host-unreachable`, …)
/// and left out; with none left, this fails before a window opens.
pub async fn apple_mail_hosts(names: &[String]) -> Result<Vec<Arc<dyn MailHost>>> {
    let names: Vec<String> = if names.is_empty() {
        vec![LOCAL_MAIL_HOST.to_string()]
    } else {
        names.iter().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).collect()
    };
    let mut hosts: Vec<Arc<dyn MailHost>> = Vec::new();
    let mut failures = Vec::new();
    for name in names {
        let host: Arc<dyn MailHost> = if name == LOCAL_MAIL_HOST {
            let store = AppleMailStore::user_mail_dir()
                .ok_or_else(|| anyhow!("no home directory (no-apple-mail-store)"))
                .and_then(|dir| AppleMailStore::discover(&dir).map_err(|e| anyhow!("{e}")));
            match store {
                Ok(store) => Arc::new(LocalMailHost::new(
                    store,
                    Arc::new(OsascriptMailApp::default()),
                )),
                Err(error) => {
                    failures.push(format!("{name}: {error}"));
                    continue;
                }
            }
        } else {
            match RemoteMailHost::ssh(&name) {
                Ok(host) => Arc::new(host),
                Err(error) => {
                    failures.push(format!("{name}: {error}"));
                    continue;
                }
            }
        };
        match host.check_readable().await {
            Ok(()) => hosts.push(host),
            Err(error) => {
                eprintln!("warning: Apple Mail host {name}: {error}");
                failures.push(format!("{name}: {error}"));
            }
        }
    }
    if hosts.is_empty() {
        bail!("no Apple Mail host can be read: {}", failures.join("; "));
    }
    Ok(hosts)
}

/// The channel of `choice` for `account`, whose sign-in mail is addressed
/// to `account_email` (the IMAP and Apple Mail reads take only mail to it).
/// The IMAP-read factor is unlocked with `vault_passphrase` (flag →
/// `AH_VAULT_PASSPHRASE` → prompt).
pub async fn open_channel(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    account_email: &str,
    choice: &ChannelChoice,
    vault_passphrase: Option<String>,
    mail_hosts: &[String],
) -> Result<Box<dyn LoginMailChannel>> {
    match choice {
        ChannelChoice::AppleMail => {
            let hosts = apple_mail_hosts(mail_hosts).await?;
            let authenticator =
                ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator::with_system_dns()
                    .map_err(|e| anyhow!("DNS for the DKIM check: {e}"))?;
            Ok(Box::new(AppleMailLoginLinkInbox::new(
                account,
                account_email,
                hosts,
                authenticator,
            )))
        }
        ChannelChoice::LoginMailbox { server } => {
            let client = resolve_client(server.as_deref(), config, credentials_config)?;
            Ok(Box::new(RestLoginMailChannel::new(client, account)))
        }
        ChannelChoice::ImapRead => {
            let passphrase = resolve_vault_passphrase(vault_passphrase)?;
            let store = VaultTwoFactorStore::new(credentials_config.clone(), passphrase);
            let (factor, verified) = load_factor(&store, account).await?;
            if !verified {
                bail!(
                    "the IMAP read channel of account '{account}' is pending verification: run \
                     `ah credentials email-forwarding verify {account} --imap-read` first \
                     (channel-refused)"
                );
            }
            let tls = (factor.settings.tls == ImapTlsArg::Implicit).then(production_tls);
            let authenticator =
                ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator::with_system_dns()
                    .map_err(|e| anyhow!("DNS for the DKIM check: {e}"))?;
            let credentials_dir = credentials_config
                .storage_dir()
                .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
            let audit = Arc::new(FileImapReadAudit::in_dir(&credentials_dir));
            Ok(Box::new(
                ImapLoginLinkInbox::new(account, factor, tls, authenticator, audit, true)
                    .with_recipient(account_email),
            ))
        }
    }
}

/// After a signed-in run: record in the profile's `metadata.json` that
/// `origin` was authenticated now by cookie session, and the login
/// expectation (origin and username) when none names this username yet
/// (`specs/Agent-Browsers/Agent-Browser-Profiles.md`, schema v2
/// `authenticatedOrigins`).
pub fn record_signed_in(profile_dir: &std::path::Path, origin: &str, username: &str) -> Result<()> {
    let mut profile = agent_browser_profiles::load_profile(profile_dir)
        .map_err(|e| anyhow!("read the browser profile: {e}"))?;
    let metadata = &mut profile.metadata;
    let now = chrono::Utc::now();
    metadata.authenticated_origins.insert(
        origin.to_string(),
        AuthenticatedOrigin {
            last_authenticated_at: now,
            method: AuthMethod::CookieSession,
            expires_hint: None,
        },
    );
    let known = metadata.login_expectations.iter().any(|e| {
        e.origins.iter().any(|o| o.trim_end_matches('/') == origin)
            && e.username.as_deref() == Some(username)
    });
    if !known {
        metadata.login_expectations.push(LoginExpectation {
            origins: vec![origin.to_string()],
            username: Some(username.to_string()),
        });
    }
    metadata.updated_at = now;
    metadata
        .write_to(profile_dir.join(agent_browser_profiles::METADATA_FILE_NAME))
        .map_err(|e| anyhow!("write the browser profile's metadata: {e}"))
}

/// Open the sign-in window over `plan`'s managed profile, run the driver,
/// and close the window. Ctrl-C cancels (the open login is closed).
pub async fn run_login(
    plan: &ClaudeLoginPlan,
    channel: &dyn LoginMailChannel,
    prompter: &dyn OperatorPrompter,
) -> Result<std::result::Result<ClaudeLoginReport, ClaudeLoginError>> {
    let browser = ElectronSetupBrowser::open_for_origins(AgentSetupBrowserOptions {
        settings_origins: vec![plan.site.origin().to_string()],
        target: plan.site.target().clone(),
        start_url: plan.site.signed_in_url(),
        profile: SetupProfile::Managed(plan.browser_profile.clone()),
        display: SetupDisplay::Operator,
    })
    .await
    .context("open the sign-in window")?;
    let cancel = SetupCancel::new();
    let interrupt = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        })
    };
    let outcome = drive_claude_email_login(
        channel,
        &browser,
        prompter,
        &cancel,
        &plan.site,
        &plan.options,
    )
    .await;
    interrupt.abort();
    let closed = browser.close().await;
    if let Some(warning) = closed.cleanup_warning {
        eprintln!("warning: {warning}");
    }
    Ok(outcome)
}

/// Sign `account`'s managed profile in to Claude through its email channel:
/// plan, open the channel, run the window, and on success record the
/// signed-in origin in the profile and the profile on the account. Returns
/// the plan with the driver's outcome (a failed sign-in records nothing).
/// Shared by `email-forwarding login` and the full-login re-login
/// ([`super::full_login`]).
pub async fn sign_in_account(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    args: &ClaudeLoginArgs,
) -> Result<(
    ClaudeLoginPlan,
    std::result::Result<ClaudeLoginReport, ClaudeLoginError>,
)> {
    let registry = AccountRegistry::new(credentials_config.clone());
    registry.load().await?;
    let local = registry
        .find_account(account)
        .await
        .ok_or_else(|| anyhow!("Account '{account}' not found in the local credential registry"))?;
    let has_imap_factor = has_imap_factor(credentials_config, &local.name).await;
    let plan = plan_claude_login(
        &local,
        args,
        &LoginContext {
            profile: &read_profile,
            has_imap_factor,
            has_apple_mail: has_apple_mail(),
        },
    )?;
    let channel = open_channel(
        config,
        credentials_config,
        &local.name,
        &plan.options.account_email,
        &plan.channel,
        args.vault_passphrase.clone(),
        &args.mail_hosts,
    )
    .await?;
    let operator = TerminalOperator::default();
    let outcome = run_login(&plan, channel.as_ref(), &operator).await?;
    if outcome.is_err() {
        return Ok((plan, outcome));
    }
    let profile_dir = agent_browser_profiles::resolve_profile_dir(Some(&plan.browser_profile))
        .map_err(|e| anyhow!("resolve the browser profile: {e}"))?;
    record_signed_in(
        &profile_dir,
        plan.site.origin(),
        &plan.options.account_email,
    )?;
    if local.browser_profile.as_deref() != Some(plan.browser_profile.as_str()) {
        // One key, edited under the registry lock: `local` was read before a
        // sign-in that can take minutes, and writing that copy back would
        // undo what changed meanwhile (a held refresh's recorded outcome).
        ah_credentials::storage::record_browser_profile(
            credentials_config,
            &local.name,
            &local.agent,
            &plan.browser_profile,
        )
        .await?;
    }
    Ok((plan, outcome))
}

/// `ah credentials email-forwarding login <ACCOUNT>`.
pub async fn run_login_command(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    args: ClaudeLoginArgs,
    json: bool,
) -> Result<()> {
    let (plan, outcome) = sign_in_account(config, credentials_config, account, &args).await?;
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "login-failed",
                        "account": plan.options.account,
                        "channel": plan.channel.name(),
                        "error": error.code(),
                        "message": error.to_string(),
                    }))?
                );
            }
            bail!("{error} ({})", error.code());
        }
    };
    if json {
        let mut value = serde_json::to_value(&report)?;
        value["action"] = json!("login");
        value["channel"] = json!(plan.channel.name());
        value["browserProfile"] = json!(plan.browser_profile);
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        match report.outcome {
            LoginOutcome::AlreadySignedIn => println!(
                "Browser profile '{}' is already signed in to Claude; nothing was requested.",
                plan.browser_profile
            ),
            LoginOutcome::SignedIn => println!(
                "Signed browser profile '{}' in to Claude for account '{}' through the {} \
                 channel.",
                plan.browser_profile,
                plan.options.account,
                plan.channel.name()
            ),
        }
    }
    Ok(())
}

/// The outcome of [`apple_mail_check`] (no link, no address).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppleMailCheckReport {
    /// Whether a sign-in mail for the address was found and accepted.
    pub found: bool,
    /// The mail host it was found on.
    pub host: Option<String>,
    /// Its authenticated sender domain.
    pub sender_domain: Option<String>,
    /// Whether it carried a sign-in link of the sender's shape.
    pub link_found: bool,
    /// The hosts that were read.
    pub hosts: Vec<String>,
    /// How long the check waited, in seconds.
    pub waited_seconds: u64,
}

/// Find the Claude sign-in mail of `account_email` received since `since`
/// on `hosts`, through the Apple Mail reader with every rule a sign-in
/// applies (DKIM, the signed `To:`, the window, the link shape), polling
/// every 2 seconds for at most `wait`. The link is wiped unread: nothing is
/// printed or opened, so the sign-in is not spent.
pub async fn apple_mail_check(
    account_email: &str,
    hosts: Vec<Arc<dyn MailHost>>,
    since: chrono::DateTime<chrono::Utc>,
    wait: Duration,
) -> Result<AppleMailCheckReport> {
    let names: Vec<String> = hosts.iter().map(|h| h.name().to_string()).collect();
    let authenticator =
        ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator::with_system_dns(
        )
        .map_err(|e| anyhow!("DNS for the DKIM check: {e}"))?;
    let inbox =
        AppleMailLoginLinkInbox::new("apple-mail-check", account_email, hosts, authenticator);
    check_with_inbox(&inbox, names, since, wait).await
}

/// [`apple_mail_check`] over a built `inbox` (tests supply their own
/// authenticator).
pub async fn check_with_inbox(
    inbox: &AppleMailLoginLinkInbox,
    hosts: Vec<String>,
    since: chrono::DateTime<chrono::Utc>,
    wait: Duration,
) -> Result<AppleMailCheckReport> {
    use ah_credentials::LoginMailChannelError;
    use ah_credentials::claude_email_login::CLAUDE_SENDER_PROFILE;
    let started = std::time::Instant::now();
    let expires_at = chrono::Utc::now()
        + chrono::Duration::from_std(wait).unwrap_or_else(|_| chrono::Duration::minutes(15));
    let pending = inbox
        .open_window(
            CLAUDE_SENDER_PROFILE,
            since,
            expires_at,
            super::email_forwarding_apple_mail::Baseline::Skip,
        )
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let mut report = AppleMailCheckReport {
        found: false,
        host: None,
        sender_domain: None,
        link_found: false,
        hosts,
        waited_seconds: 0,
    };
    loop {
        match inbox.take(pending.nonce).await {
            Ok(Some(mut resolved)) => {
                report.found = true;
                report.link_found = resolved.url.is_some();
                report.sender_domain = Some(resolved.sender_domain.clone());
                report.host = inbox.taken_from().await;
                // The link is a bearer secret: wiped here, never shown.
                if let Some(url) = resolved.url.as_mut() {
                    zeroize::Zeroize::zeroize(url);
                }
                break;
            }
            Ok(None) | Err(LoginMailChannelError::Unavailable(_)) => {}
            Err(LoginMailChannelError::Gone { .. }) => break,
            Err(error) => bail!("{error}"),
        }
        if started.elapsed() >= wait {
            let _ = inbox.close(pending.nonce).await;
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    report.waited_seconds = started.elapsed().as_secs();
    Ok(report)
}

/// `ah credentials email-forwarding apple-mail-check`.
pub async fn run_apple_mail_check(
    account_email: &str,
    mail_hosts: &[String],
    since: Option<&str>,
    wait_seconds: u64,
    json: bool,
) -> Result<()> {
    if !(1..=900).contains(&wait_seconds) {
        bail!("--wait-seconds must be between 1 and 900");
    }
    let now = chrono::Utc::now();
    let since = match since {
        Some(text) => chrono::DateTime::parse_from_rfc3339(text)
            .map_err(|e| anyhow!("--since {text:?} is not an RFC 3339 time: {e}"))?
            .with_timezone(&chrono::Utc),
        None => now - chrono::Duration::minutes(10),
    };
    if since > now || now - since > chrono::Duration::hours(24) {
        bail!("--since must be within the last 24 hours");
    }
    let hosts = apple_mail_hosts(mail_hosts).await?;
    let report = apple_mail_check(
        account_email,
        hosts,
        since,
        Duration::from_secs(wait_seconds),
    )
    .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if report.found {
        println!(
            "Found the sign-in mail on {} (sender {}, link {}).",
            report.host.as_deref().unwrap_or("?"),
            report.sender_domain.as_deref().unwrap_or("?"),
            if report.link_found {
                "present"
            } else {
                "absent"
            }
        );
    } else {
        println!(
            "No sign-in mail for the address on {} within {} s (no-login-mail).",
            report.hosts.join(", "),
            report.waited_seconds
        );
    }
    if !report.found {
        bail!("no sign-in mail found (no-login-mail)");
    }
    Ok(())
}

/// `--probe-trigger driver`: request the sign-in mail of `account_email` in
/// a visible window over a throw-away profile (a mail request needs no
/// session, and the web-mail window may hold the account's managed profile),
/// with the operator at the terminal for a human check.
pub struct ElectronSignInMailRequester {
    site: ClaudeSignInSite,
    account_email: Zeroizing<String>,
    operator: TerminalOperator,
    step_up_timeout: Duration,
}

impl ElectronSignInMailRequester {
    /// The requester for `account_email` at claude.ai.
    pub fn production(account_email: &str, operator: TerminalOperator) -> Self {
        Self {
            site: ClaudeSignInSite::production(),
            account_email: Zeroizing::new(account_email.to_string()),
            operator,
            step_up_timeout: Duration::from_secs(600),
        }
    }
}

#[async_trait::async_trait]
impl SignInMailRequester for ElectronSignInMailRequester {
    async fn request_sign_in_mail(&self) -> std::result::Result<(), ClaudeLoginError> {
        let browser = ElectronSetupBrowser::open_for_origins(AgentSetupBrowserOptions {
            settings_origins: vec![self.site.origin().to_string()],
            target: self.site.target().clone(),
            start_url: self.site.sign_in_url(),
            profile: SetupProfile::Throwaway,
            display: SetupDisplay::Operator,
        })
        .await
        .map_err(|e| ClaudeLoginError::Browser {
            step: "open-window",
            detail: e.to_string(),
        })?;
        let outcome = request_sign_in_mail(
            &browser,
            &self.operator,
            &SetupCancel::new(),
            &self.site,
            &self.account_email,
            Some(self.step_up_timeout),
        )
        .await;
        let _ = browser.close().await;
        outcome
    }
}

/// The orchestrator's unattended email sign-in
/// ([`crate::login_acquisition::UnattendedEmailLogin`]): for a Claude
/// profile, the one Claude account bound to it (`browser_profile`), planned
/// with the defaults and run in a visible window. Unattended
/// (`non_interactive`) a human check ends the attempt, and the IMAP-read
/// factor is opened only with `AH_VAULT_PASSPHRASE` (nothing prompts).
pub struct ProfileEmailLogin {
    config: Arc<ConfigResult>,
    credentials_config: CredentialsConfig,
}

impl ProfileEmailLogin {
    /// The step over the CLI's configuration.
    pub fn new(config: Arc<ConfigResult>, credentials_config: CredentialsConfig) -> Self {
        Self {
            config,
            credentials_config,
        }
    }
}

#[async_trait::async_trait]
impl crate::login_acquisition::UnattendedEmailLogin for ProfileEmailLogin {
    async fn attempt(
        &self,
        service: crate::cloud_coding::ChatService,
        profile_path: &std::path::Path,
        non_interactive: bool,
    ) -> Result<crate::login_acquisition::EmailLoginAttempt> {
        use crate::login_acquisition::EmailLoginAttempt;
        if service != crate::cloud_coding::ChatService::Claude {
            return Ok(EmailLoginAttempt::NotApplicable(
                "the email sign-in signs in to Claude only".to_string(),
            ));
        }
        let Some(profile) = profile_path.file_name().and_then(|n| n.to_str()) else {
            return Ok(EmailLoginAttempt::NotApplicable(
                "the browser profile has no name".to_string(),
            ));
        };
        let registry = AccountRegistry::new(self.credentials_config.clone());
        registry.load().await?;
        let bound: Vec<Account> = registry
            .accounts_for_agent(&ah_credentials::AgentSoftware::Claude)
            .await
            .into_iter()
            .filter(|a| a.browser_profile.as_deref() == Some(profile))
            .collect();
        let [account] = bound.as_slice() else {
            return Ok(EmailLoginAttempt::NotApplicable(format!(
                "{} Claude accounts are bound to browser profile '{profile}' (exactly one is \
                 needed)",
                bound.len()
            )));
        };
        let has_imap = has_imap_factor(&self.credentials_config, &account.name).await;
        let args = ClaudeLoginArgs {
            browser_profile: Some(profile.to_string()),
            // No command line here: the hosts come from the environment.
            mail_hosts: std::env::var("AH_APPLE_MAIL_HOSTS")
                .map(|hosts| hosts.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            ..ClaudeLoginArgs::default()
        };
        let mut plan = match plan_claude_login(
            account,
            &args,
            &LoginContext {
                profile: &read_profile,
                has_imap_factor: has_imap,
                has_apple_mail: has_apple_mail(),
            },
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(EmailLoginAttempt::NotApplicable(error.to_string())),
        };
        if non_interactive {
            plan.options.step_up_timeout = None;
        }
        let passphrase = ah_proc_contain::server_secrets::var("AH_VAULT_PASSPHRASE").ok();
        if plan.channel == ChannelChoice::ImapRead && passphrase.is_none() {
            return Ok(EmailLoginAttempt::NotApplicable(
                "the IMAP read channel needs AH_VAULT_PASSPHRASE for an unattended sign-in"
                    .to_string(),
            ));
        }
        let channel = match open_channel(
            &self.config,
            &self.credentials_config,
            &account.name,
            &plan.options.account_email,
            &plan.channel,
            passphrase,
            &args.mail_hosts,
        )
        .await
        {
            Ok(channel) => channel,
            Err(error) => {
                return Ok(EmailLoginAttempt::Failed {
                    code: "channel-unavailable".to_string(),
                    detail: error.to_string(),
                });
            }
        };
        let silent = ah_credentials::forwarding_setup::SilentPrompter;
        let operator = TerminalOperator::default();
        let prompter: &dyn OperatorPrompter = if non_interactive { &silent } else { &operator };
        let outcome = match run_login(&plan, channel.as_ref(), prompter).await {
            Ok(outcome) => outcome,
            Err(error) => {
                return Ok(EmailLoginAttempt::Failed {
                    code: "window-unavailable".to_string(),
                    detail: error.to_string(),
                });
            }
        };
        Ok(match outcome {
            Ok(report) => {
                let dir = profile_path.to_path_buf();
                record_signed_in(&dir, plan.site.origin(), &plan.options.account_email)?;
                EmailLoginAttempt::Completed {
                    detail: format!(
                        "account '{}' signed in through the {} channel ({:?})",
                        account.name,
                        plan.channel.name(),
                        report.outcome
                    ),
                }
            }
            Err(error) => EmailLoginAttempt::Failed {
                code: error.code().to_string(),
                detail: error.to_string(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    //! The planning refusals, against invented accounts and profiles (no
    //! window, channel or network: these run before anything opens).

    use super::*;

    fn claude_account() -> Account {
        let mut account = Account::new("work".to_string(), ah_credentials::AgentSoftware::Claude);
        account.browser_profile = Some("work-claude".to_string());
        account.login_mailbox_server = Some("https://hub.example.test".to_string());
        account
    }

    fn profile_with_user(name: &str) -> Option<ProfileMetadata> {
        (name == "work-claude").then(|| ProfileMetadata {
            profile_name: name.to_string(),
            login_expectations: vec![LoginExpectation {
                origins: vec!["https://claude.ai".to_string()],
                username: Some("alice@mail.example.test".to_string()),
            }],
            ..ProfileMetadata::default()
        })
    }

    fn context(imap: bool) -> LoginContext<'static> {
        LoginContext {
            profile: &profile_with_user,
            has_imap_factor: imap,
            has_apple_mail: false,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn plans_resolve_profile_address_and_channel() {
        let plan = plan_claude_login(
            &claude_account(),
            &ClaudeLoginArgs::default(),
            &context(false),
        )
        .expect("plan");
        assert_eq!(plan.browser_profile, "work-claude");
        assert_eq!(
            plan.channel,
            ChannelChoice::LoginMailbox {
                server: Some("https://hub.example.test".into())
            }
        );
        assert_eq!(&*plan.options.account_email, "alice@mail.example.test");
        assert_eq!(plan.site.origin(), "https://claude.ai");
        assert_eq!(plan.options.attempts, 2);
        assert_eq!(plan.options.window, Some(Duration::from_secs(300)));

        // Auto falls back to IMAP read when there is no login mailbox.
        let mut imap_only = claude_account();
        imap_only.login_mailbox_server = None;
        let plan = plan_claude_login(&imap_only, &ClaudeLoginArgs::default(), &context(true))
            .expect("plan");
        assert_eq!(plan.channel, ChannelChoice::ImapRead);
        assert!(!plan.options.force_sign_in);
    }

    /// CLD-AREQ6: where Mail.app holds every account's sign-in mail, `auto`
    /// reads it there, ahead of the login mailbox and the IMAP read; a named
    /// `--server` still selects the login mailbox, and `--server` is refused
    /// with `--channel apple-mail`.
    #[test]
    #[serial_test::parallel(env)]
    fn auto_prefers_apple_mail_where_mail_app_holds_the_mail() {
        let mac = LoginContext {
            profile: &profile_with_user,
            has_imap_factor: true,
            has_apple_mail: true,
        };
        let plan =
            plan_claude_login(&claude_account(), &ClaudeLoginArgs::default(), &mac).expect("plan");
        assert_eq!(plan.channel, ChannelChoice::AppleMail);
        assert_eq!(plan.channel.name(), "apple-mail");

        let named_server = ClaudeLoginArgs {
            server: Some("hub".into()),
            ..ClaudeLoginArgs::default()
        };
        let plan = plan_claude_login(&claude_account(), &named_server, &mac).expect("plan");
        assert!(matches!(plan.channel, ChannelChoice::LoginMailbox { .. }));

        let refused = plan_claude_login(
            &claude_account(),
            &ClaudeLoginArgs {
                channel: LoginChannelArg::AppleMail,
                ..named_server
            },
            &mac,
        )
        .unwrap_err()
        .to_string();
        assert!(refused.contains("apple-mail uses no server"), "{refused}");

        let forced = ClaudeLoginArgs {
            force_sign_in: true,
            ..ClaudeLoginArgs::default()
        };
        let plan = plan_claude_login(&claude_account(), &forced, &mac).expect("plan");
        assert!(plan.options.force_sign_in);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn plans_refuse_before_anything_opens() {
        let refused = |account: Account, args: ClaudeLoginArgs, imap: bool| {
            plan_claude_login(&account, &args, &context(imap)).unwrap_err().to_string()
        };
        let mut no_profile = claude_account();
        no_profile.browser_profile = None;
        assert!(
            refused(no_profile, ClaudeLoginArgs::default(), false).contains("no-browser-profile")
        );
        assert!(
            refused(
                claude_account(),
                ClaudeLoginArgs {
                    browser_profile: Some("missing".into()),
                    ..ClaudeLoginArgs::default()
                },
                false
            )
            .contains("no-browser-profile")
        );
        let mut no_channel = claude_account();
        no_channel.login_mailbox_server = None;
        assert!(
            refused(no_channel, ClaudeLoginArgs::default(), false).contains("no-email-channel")
        );
        let codex = Account::new("codex".to_string(), ah_credentials::AgentSoftware::Codex);
        assert!(refused(codex, ClaudeLoginArgs::default(), false).contains("Claude only"));
        for (args, needle) in [
            (
                ClaudeLoginArgs {
                    sign_in_url: Some("http://127.0.0.1:9/login".into()),
                    ..ClaudeLoginArgs::default()
                },
                "https",
            ),
            (
                ClaudeLoginArgs {
                    window_seconds: Some(30),
                    ..ClaudeLoginArgs::default()
                },
                "--window-seconds",
            ),
            (
                ClaudeLoginArgs {
                    attempts: Some(4),
                    ..ClaudeLoginArgs::default()
                },
                "--attempts",
            ),
            (
                ClaudeLoginArgs {
                    step_up_timeout_seconds: Some(5),
                    ..ClaudeLoginArgs::default()
                },
                "--step-up-timeout-seconds",
            ),
            (
                ClaudeLoginArgs {
                    channel: LoginChannelArg::ImapRead,
                    server: Some("hub".into()),
                    ..ClaudeLoginArgs::default()
                },
                "--server needs",
            ),
            (
                ClaudeLoginArgs {
                    vault_passphrase: Some("p".into()),
                    ..ClaudeLoginArgs::default()
                },
                "--vault-passphrase needs",
            ),
        ] {
            let message = refused(claude_account(), args, false);
            assert!(message.contains(needle), "{message}");
        }
        // No address: neither the flag nor the profile names one; the
        // refusal names no address either.
        let blank = |name: &str| {
            (name == "work-claude").then(|| ProfileMetadata {
                profile_name: name.to_string(),
                ..ProfileMetadata::default()
            })
        };
        let error = plan_claude_login(
            &claude_account(),
            &ClaudeLoginArgs::default(),
            &LoginContext {
                profile: &blank,
                has_imap_factor: false,
                has_apple_mail: false,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("no-account-email"), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_signed_in_profile_records_the_origin_and_the_expectation() {
        let dir = tempfile::tempdir().expect("tempdir");
        ProfileMetadata {
            profile_name: "work-claude".to_string(),
            ..ProfileMetadata::default()
        }
        .write_to(dir.path().join(agent_browser_profiles::METADATA_FILE_NAME))
        .expect("write");
        record_signed_in(dir.path(), "https://claude.ai", "alice@mail.example.test")
            .expect("record");
        record_signed_in(dir.path(), "https://claude.ai", "alice@mail.example.test")
            .expect("record again");
        let metadata = agent_browser_profiles::load_profile(dir.path()).expect("load").metadata;
        assert_eq!(
            metadata.authenticated_origins["https://claude.ai"].method,
            AuthMethod::CookieSession
        );
        assert_eq!(metadata.login_expectations.len(), 1, "recorded once");
        assert_eq!(
            expected_username(&metadata, "https://claude.ai").as_deref(),
            Some("alice@mail.example.test")
        );
    }
}
