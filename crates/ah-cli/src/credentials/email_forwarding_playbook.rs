// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials email-forwarding setup --mode playbook`
//! (`specs/Email-Login-Link-Forwarding.md` § 4 "Tier-1 Playbook Contract",
//! "CLI"; Credential-Automation M23, CM5 part A).
//!
//! [`plan_playbook`] validates every option **before** the login mailbox is
//! created, so a request that cannot run leaves nothing behind;
//! [`run_playbook`] then runs the chosen `ah_credentials::forwarding_setup`
//! playbook against the new mailbox and prints its report.
//!
//! Part A runs the Gmail API paths (`--via api`). The settings-UI paths need a
//! visible-window browser backend, which is not implemented yet; asking for
//! them fails before anything is created. There is deliberately no option
//! that hides a window.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::path::PathBuf;
use std::time::Duration;

use ah_credentials::forwarding_setup::gmail_api::{SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING};
use ah_credentials::forwarding_setup::{
    GmailApi, GmailApiPlaybook, MailProvider, OperatorPrompter, PlaybookRunner, PlaybookTarget,
    RunnerConfig, ServiceAccountKey, SetupCancel, SetupReport, SetupRequest, StepOutcome,
    StepUpPrompt,
};
use ah_credentials::login_sender_profiles::{
    GOOGLE_FORWARDING_CONFIRMATION_PROFILE, LoginSenderProfiles,
};
use anyhow::{Context, Result, anyhow, bail};
use clap::ValueEnum;
use serde_json::json;
use zeroize::Zeroizing;

use super::email_forwarding::{LoginMailboxClient, RestLoginMailChannel};

/// The `--provider` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProviderArg {
    /// Consumer Gmail.
    Gmail,
    /// Google Workspace.
    GoogleWorkspace,
    /// Outlook / Microsoft 365 (part B).
    Outlook,
    /// Yahoo Mail (part B).
    Yahoo,
    /// Fastmail (part C).
    Fastmail,
    /// Proton Mail (part C).
    Proton,
}

impl ProviderArg {
    /// The library's provider.
    pub fn provider(self) -> MailProvider {
        match self {
            Self::Gmail => MailProvider::ConsumerGmail,
            Self::GoogleWorkspace => MailProvider::GoogleWorkspace,
            Self::Outlook => MailProvider::OutlookM365,
            Self::Yahoo => MailProvider::YahooMail,
            Self::Fastmail => MailProvider::Fastmail,
            Self::Proton => MailProvider::ProtonMail,
        }
    }
}

/// The `--via` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ViaArg {
    /// The provider's settings UI in a visible browser window.
    #[default]
    Browser,
    /// The provider's settings API.
    Api,
}

/// The playbook options of `setup`, as parsed.
#[derive(Debug, Clone, Default)]
pub struct PlaybookOptions {
    /// `--provider`.
    pub provider: Option<ProviderArg>,
    /// `--via`.
    pub via: ViaArg,
    /// `--sender-profile` (default `claude`).
    pub sender_profiles: Vec<String>,
    /// `--browser-profile`.
    pub browser_profile: Option<String>,
    /// `--gmail-access-token-file`.
    pub gmail_access_token_file: Option<PathBuf>,
    /// `--service-account-key`.
    pub service_account_key: Option<PathBuf>,
    /// `--workspace-user`.
    pub workspace_user: Option<String>,
    /// `--step-up-timeout-seconds`.
    pub step_up_timeout_seconds: Option<u64>,
}

impl PlaybookOptions {
    /// Whether any playbook option was given (they need `--mode playbook`).
    pub fn any(&self) -> bool {
        self.provider.is_some()
            || self.via != ViaArg::Browser
            || !self.sender_profiles.is_empty()
            || self.browser_profile.is_some()
            || self.gmail_access_token_file.is_some()
            || self.service_account_key.is_some()
            || self.workspace_user.is_some()
            || self.step_up_timeout_seconds.is_some()
    }
}

/// The step-up timeout range, in seconds.
const STEP_UP_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 30..=3600;

/// How a validated playbook authenticates to the provider's API.
#[derive(Debug)]
pub enum ApiCredentials {
    /// A consumer OAuth access token file (`gmail.settings.basic`).
    GmailAccessToken(PathBuf),
    /// A Workspace service-account key file and the mailbox it acts as.
    WorkspaceServiceAccount {
        /// The key file.
        key: PathBuf,
        /// The mailbox.
        user: String,
    },
}

/// A validated playbook request.
#[derive(Debug)]
pub struct PlaybookPlan {
    /// The provider.
    pub provider: MailProvider,
    /// The API credentials.
    pub credentials: ApiCredentials,
    /// The sender domains the rule forwards.
    pub sender_domains: Vec<String>,
    /// The step-up timeout.
    pub step_up_timeout: Duration,
}

/// Validate `options` (module documentation). Nothing is created here.
pub fn plan_playbook(options: &PlaybookOptions) -> Result<PlaybookPlan> {
    let provider = options
        .provider
        .ok_or_else(|| anyhow!("--mode playbook needs --provider"))?
        .provider();
    if !provider.playbook_implemented() {
        bail!(
            "the playbook for {provider} is not implemented yet (CM5 parts B and C); use --mode \
             manual"
        );
    }
    if options.via == ViaArg::Browser {
        bail!(
            "the {provider} settings-UI playbook needs the visible-window browser backend, which \
             is not available yet (M23 CM5); use --via api, or --mode manual"
        );
    }
    let credentials = match provider {
        MailProvider::ConsumerGmail => ApiCredentials::GmailAccessToken(
            options.gmail_access_token_file.clone().ok_or_else(|| {
                anyhow!(
                    "--provider gmail --via api needs --gmail-access-token-file (an OAuth access \
                     token granted gmail.settings.basic)"
                )
            })?,
        ),
        MailProvider::GoogleWorkspace => ApiCredentials::WorkspaceServiceAccount {
            key: options.service_account_key.clone().ok_or_else(|| {
                anyhow!("--provider google-workspace --via api needs --service-account-key")
            })?,
            user: options.workspace_user.clone().filter(|u| u.contains('@')).ok_or_else(|| {
                anyhow!("--provider google-workspace --via api needs --workspace-user <EMAIL>")
            })?,
        },
        other => bail!("the playbook for {other} is not implemented yet"),
    };
    let names: Vec<String> = if options.sender_profiles.is_empty() {
        vec!["claude".to_string()]
    } else {
        options.sender_profiles.clone()
    };
    let profiles = LoginSenderProfiles::built_in();
    let mut sender_domains = Vec::new();
    for name in &names {
        if name == GOOGLE_FORWARDING_CONFIRMATION_PROFILE {
            bail!("{name} is a forwarding-confirmation profile, not a login sender");
        }
        let profile =
            profiles.get(name).ok_or_else(|| anyhow!("unknown sender profile {name:?}"))?;
        for domain in &profile.sender_domains {
            if !sender_domains.contains(domain) {
                sender_domains.push(domain.clone());
            }
        }
    }
    let seconds = options.step_up_timeout_seconds.unwrap_or(600);
    if !STEP_UP_TIMEOUT_RANGE.contains(&seconds) {
        bail!("--step-up-timeout-seconds must be between 30 and 3600");
    }
    Ok(PlaybookPlan {
        provider,
        credentials,
        sender_domains,
        step_up_timeout: Duration::from_secs(seconds),
    })
}

/// Read a secret file, trimmed; the content is never echoed.
fn read_secret(path: &PathBuf, what: &str) -> Result<Zeroizing<String>> {
    let raw = Zeroizing::new(
        std::fs::read_to_string(path)
            .with_context(|| format!("read the {what} {}", path.display()))?,
    );
    let trimmed = Zeroizing::new(raw.trim().to_string());
    if trimmed.is_empty() {
        bail!("the {what} {} is empty", path.display());
    }
    Ok(trimmed)
}

/// Prints step-up prompts and notices to stderr.
struct TerminalPrompter;

#[async_trait::async_trait]
impl OperatorPrompter for TerminalPrompter {
    async fn step_up_required(&self, prompt: &StepUpPrompt) {
        eprintln!("ACTION NEEDED: {}", prompt.instructions);
    }
    async fn step_up_cleared(&self, prompt: &StepUpPrompt) {
        eprintln!("Verified; continuing with step '{}'.", prompt.step);
    }
    async fn notice(&self, message: &str) {
        eprintln!("ACTION NEEDED: {message}");
    }
}

/// Run `plan` for `account`'s new login mailbox `address` and print the
/// report; an error carries the failure summary (what was left in place).
pub async fn run_playbook(
    plan: &PlaybookPlan,
    client: &LoginMailboxClient,
    account: &str,
    address: &str,
    json: bool,
) -> Result<()> {
    let target = PlaybookTarget::Production;
    let playbook = match &plan.credentials {
        ApiCredentials::GmailAccessToken(path) => {
            let token = read_secret(path, "Gmail access token file")?;
            GmailApiPlaybook::consumer(GmailApi::new(&target, "me", token)?)
        }
        ApiCredentials::WorkspaceServiceAccount { key, user } => {
            let text = read_secret(key, "service-account key file")?;
            let key = ServiceAccountKey::from_json(&text)?;
            let token = key
                .delegated_access_token(
                    user,
                    &[SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING],
                    &target,
                )
                .await?;
            GmailApiPlaybook::workspace(GmailApi::new(&target, user, token)?)
        }
    };
    let channel = RestLoginMailChannel::new(client.clone(), account);
    let cancel = SetupCancel::new();
    let on_interrupt = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        })
    };
    let prompter = TerminalPrompter;
    let config = RunnerConfig {
        step_up_timeout: plan.step_up_timeout,
        ..RunnerConfig::default()
    };
    let request = SetupRequest {
        inbound: address.to_string(),
        sender_domains: plan.sender_domains.clone(),
        target,
    };
    if !json {
        println!(
            "Configuring {} forwarding of {} mail with the shipped playbook…",
            plan.provider,
            plan.sender_domains.join(", ")
        );
    }
    let outcome = PlaybookRunner::new(&channel, &prompter)?
        .with_cancel(cancel)
        .with_config(config)
        .run(&playbook, &request)
        .await;
    on_interrupt.abort();
    match outcome {
        Ok(report) => print_report(&report, json),
        Err(failure) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "playbook-failed",
                        "provider": failure.provider.id(),
                        "error": failure.error.code(),
                        "message": failure.error.to_string(),
                        "applied": failure.applied.iter().map(|c| c.code()).collect::<Vec<_>>(),
                    }))?
                );
            }
            Err(anyhow!("{}", failure.summary()))
        }
    }
}

fn print_report(report: &SetupReport, json: bool) -> Result<()> {
    let steps: Vec<_> = report
        .transcript
        .iter()
        .map(|r| {
            let outcome = match r.outcome {
                StepOutcome::Done => "done".to_string(),
                StepOutcome::AlreadySatisfied => "already-satisfied".to_string(),
                StepOutcome::StepUpCleared(kind) => format!("step-up-cleared:{}", kind.as_str()),
            };
            (r.step, r.kind.as_str(), outcome)
        })
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "playbook",
                "provider": report.provider.id(),
                "applied": report.applied.iter().map(|c| c.code()).collect::<Vec<_>>(),
                "steps": steps.iter().map(|(s, k, o)| json!({"step": s, "kind": k, "outcome": o})).collect::<Vec<_>>(),
                "scope": {
                    "scopedFilters": report.scope.scoped_filters,
                    "globalForwardingElsewhere": report.scope.global_forwarding_elsewhere,
                    "deliveryProbed": report.scope.delivery_probed,
                },
            }))?
        );
        return Ok(());
    }
    for (step, kind, outcome) in &steps {
        println!("  {step} ({kind}): {outcome}");
    }
    println!(
        "Verified: {} sender-scoped filter(s) forward to the login address; global forwarding \
         does not.",
        report.scope.scoped_filters
    );
    if report.scope.global_forwarding_elsewhere {
        println!(
            "Note: forwarding of all mail to another address of yours is on; it was left as you \
             configured it."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(provider: ProviderArg, via: ViaArg) -> PlaybookOptions {
        PlaybookOptions {
            provider: Some(provider),
            via,
            ..PlaybookOptions::default()
        }
    }

    #[test]
    fn requests_that_cannot_run_are_refused_before_anything_is_created() {
        for provider in [
            ProviderArg::Outlook,
            ProviderArg::Yahoo,
            ProviderArg::Fastmail,
            ProviderArg::Proton,
        ] {
            let error = plan_playbook(&options(provider, ViaArg::Api)).unwrap_err().to_string();
            assert!(error.contains("not implemented yet"), "{error}");
        }
        let error = plan_playbook(&options(ProviderArg::Gmail, ViaArg::Browser))
            .unwrap_err()
            .to_string();
        assert!(error.contains("visible-window browser backend"), "{error}");
        assert!(
            plan_playbook(&options(ProviderArg::Gmail, ViaArg::Api)).is_err(),
            "token needed"
        );
        assert!(plan_playbook(&options(ProviderArg::GoogleWorkspace, ViaArg::Api)).is_err());
        assert!(
            plan_playbook(&PlaybookOptions::default()).is_err(),
            "provider needed"
        );

        let mut gmail = options(ProviderArg::Gmail, ViaArg::Api);
        gmail.gmail_access_token_file = Some(PathBuf::from("/nonexistent/token"));
        let plan = plan_playbook(&gmail).expect("valid");
        assert_eq!(plan.sender_domains, ["mail.anthropic.com"]);
        assert_eq!(plan.step_up_timeout, Duration::from_secs(600));

        gmail.sender_profiles = vec!["claude".into(), "openai".into()];
        assert_eq!(
            plan_playbook(&gmail).unwrap().sender_domains,
            ["mail.anthropic.com", "tm.openai.com", "openai.com"]
        );
        gmail.sender_profiles = vec![GOOGLE_FORWARDING_CONFIRMATION_PROFILE.into()];
        assert!(plan_playbook(&gmail).is_err());
        gmail.sender_profiles = vec!["no-such-profile".into()];
        assert!(plan_playbook(&gmail).is_err());
        gmail.sender_profiles.clear();
        gmail.step_up_timeout_seconds = Some(5);
        assert!(plan_playbook(&gmail).is_err());

        let mut workspace = options(ProviderArg::GoogleWorkspace, ViaArg::Api);
        workspace.service_account_key = Some(PathBuf::from("/nonexistent/key.json"));
        workspace.workspace_user = Some("owner@workspace.example.com".into());
        assert_eq!(
            plan_playbook(&workspace).unwrap().provider,
            MailProvider::GoogleWorkspace
        );
    }
}
