// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials email-forwarding setup --mode playbook`
//! (`specs/Email-Login-Link-Forwarding.md` § 4 "Tier-1 Playbook Contract",
//! "CLI" and "JSON output"; Credential-Automation M23, CM5 parts A, A2 and B).
//!
//! Part B adds `--provider outlook` (`--microsoft-account personal|work`;
//! Outlook on the web, or Microsoft Graph with `--graph-access-token-file` or
//! `--graph-device-code --graph-client-id`) and `--provider yahoo` (browser
//! only; mostly the refusal with the fallbacks). Part C adds `--provider
//! fastmail` and `--provider proton` (browser only: neither publishes a
//! settings API that reaches rules; Proton needs `--proton-accept-e2ee-off`,
//! because forwarding outside Proton turns off its end-to-end encryption for
//! the forwarded address).
//!
//! [`plan_playbook`] validates every option **before** the login mailbox is
//! created, so a request that cannot run leaves nothing behind. For
//! `--via browser` (the default), [`open_setup_window`] then runs the browser
//! preflight and opens the visible setup window, which must prove it is
//! visible — still before the mailbox exists. [`run_playbook`] finally runs
//! the chosen `ah_credentials::forwarding_setup` playbook against the new
//! mailbox and returns its report as one JSON value, which `setup` nests in
//! the single document it prints with `--json`; prompts and progress go to
//! stderr then. [`finish_setup_window`] closes the window on success, and on
//! a failure at a terminal leaves it open until the operator closes it or
//! presses Enter.
//!
//! There is deliberately no option that hides a window.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::Duration;

use ah_credentials::LoginMailChannel;
use ah_credentials::forwarding_setup::gmail_api::{SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING};
use ah_credentials::forwarding_setup::{
    DeviceCodeSignIn, FastmailUiPlaybook, GmailApi, GmailApiPlaybook, GmailUiPlaybook,
    GraphApiPlaybook, GraphRules, GraphToken, MailProvider, MicrosoftAccount, OperatorPrompter,
    OutlookUiPlaybook, Playbook, PlaybookError, PlaybookRunner, PlaybookTarget, ProtonUiPlaybook,
    RunnerConfig, ServiceAccountKey, SetupBrowser, SetupCancel, SetupFailure, SetupReport,
    SetupRequest, StepOutcome, StepUpPrompt, VisibilityEvidence, YahooUiPlaybook,
};
use ah_credentials::login_sender_profiles::{
    LoginSenderProfiles, is_forwarding_confirmation_profile,
};
use anyhow::{Context, Result, anyhow, bail};
use clap::ValueEnum;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::email_forwarding::{LoginMailboxClient, RestLoginMailChannel};
use super::setup_browser::{ElectronSetupBrowser, SetupBrowserOptions, SetupDisplay, SetupProfile};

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
    /// Any other provider: `--mode manual` prints the generic recipe
    /// (Credential-Automation M23 part T2C); it has no playbook.
    Other,
}

impl ProviderArg {
    /// The library's provider (`None` for `other`, which has no playbook).
    pub fn provider(self) -> Option<MailProvider> {
        match self {
            Self::Gmail => Some(MailProvider::ConsumerGmail),
            Self::GoogleWorkspace => Some(MailProvider::GoogleWorkspace),
            Self::Outlook => Some(MailProvider::OutlookM365),
            Self::Yahoo => Some(MailProvider::YahooMail),
            Self::Fastmail => Some(MailProvider::Fastmail),
            Self::Proton => Some(MailProvider::ProtonMail),
            Self::Other => None,
        }
    }
}

/// The `--microsoft-account` values (part B).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MicrosoftAccountArg {
    /// An Outlook.com personal account.
    Personal,
    /// A Microsoft 365 work or school account.
    Work,
}

impl MicrosoftAccountArg {
    /// The library's account kind.
    pub fn account(self) -> MicrosoftAccount {
        match self {
            Self::Personal => MicrosoftAccount::Personal,
            Self::Work => MicrosoftAccount::Work,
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
    /// `--microsoft-account` (part B).
    pub microsoft_account: Option<MicrosoftAccountArg>,
    /// `--graph-access-token-file` (part B).
    pub graph_access_token_file: Option<PathBuf>,
    /// `--graph-device-code` (part B).
    pub graph_device_code: bool,
    /// `--graph-client-id` (part B).
    pub graph_client_id: Option<String>,
    /// `--proton-accept-e2ee-off` (part C): the operator accepts that Proton
    /// turns off end-to-end encryption for the forwarded address.
    pub proton_accept_e2ee_off: bool,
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
            || self.api_options_given()
            || self.microsoft_account.is_some()
            || self.proton_accept_e2ee_off
            || self.step_up_timeout_seconds.is_some()
    }

    fn api_options_given(&self) -> bool {
        self.gmail_options_given() || self.graph_options_given()
    }

    fn gmail_options_given(&self) -> bool {
        self.gmail_access_token_file.is_some()
            || self.service_account_key.is_some()
            || self.workspace_user.is_some()
    }

    fn graph_options_given(&self) -> bool {
        self.graph_access_token_file.is_some()
            || self.graph_device_code
            || self.graph_client_id.is_some()
    }
}

/// The step-up timeout range, in seconds.
pub(crate) const STEP_UP_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 30..=3600;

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
    /// Part B: a Microsoft Graph access token file
    /// (`MailboxSettings.ReadWrite`).
    GraphAccessToken(PathBuf),
    /// Part B: the device-code sign-in with the operator's Entra app.
    GraphDeviceCode {
        /// The application (client) id.
        client_id: String,
    },
}

/// How a validated playbook reaches the provider.
#[derive(Debug)]
pub enum PlaybookAccess {
    /// The provider's settings API.
    Api(ApiCredentials),
    /// The settings UI in the visible setup window, in this existing Agent
    /// Browser Profile or (`None`) a throw-away one.
    Browser {
        /// `--browser-profile`.
        profile: Option<String>,
    },
}

/// A validated playbook request.
#[derive(Debug)]
pub struct PlaybookPlan {
    /// The provider.
    pub provider: MailProvider,
    /// How the playbook reaches the provider.
    pub access: PlaybookAccess,
    /// The sender domains the rule forwards.
    pub sender_domains: Vec<String>,
    /// The step-up timeout.
    pub step_up_timeout: Duration,
    /// Part B: the Microsoft account kind (`--provider outlook` only).
    pub microsoft_account: Option<MicrosoftAccount>,
}

/// Validate `options` (module documentation). Nothing is created here.
pub fn plan_playbook(options: &PlaybookOptions) -> Result<PlaybookPlan> {
    let provider = options
        .provider
        .ok_or_else(|| anyhow!("--mode playbook needs --provider"))?
        .provider()
        .ok_or_else(|| {
            anyhow!(
                "--provider other has no playbook; use --mode manual (a recipe for the rule) or \
                 --mode agent-interactive"
            )
        })?;
    if !provider.playbook_implemented() {
        bail!("the playbook for {provider} is not implemented yet; use --mode manual");
    }
    // Part C: forwarding a Proton address outside Proton turns off its
    // end-to-end encryption (spec § 4, "Proton Mail playbook"); the operator
    // accepts that explicitly, and no other provider takes the flag.
    match (provider, options.proton_accept_e2ee_off) {
        (MailProvider::ProtonMail, false) => bail!(
            "--provider proton needs --proton-accept-e2ee-off: Proton turns off end-to-end \
             encryption for mail to and from the address it forwards from while a rule forwards \
             it outside Proton (https://proton.me/support/email-forwarding)"
        ),
        (_, true) if provider != MailProvider::ProtonMail => {
            bail!("--proton-accept-e2ee-off applies to --provider proton only")
        }
        _ => {}
    }
    // Part B: the Microsoft account kind belongs to Outlook, and Outlook
    // needs it; the Graph options belong to Outlook, the Gmail ones to
    // Google (spec § 4, "Playbook CLI").
    let microsoft_account = match (provider, options.microsoft_account) {
        (MailProvider::OutlookM365, Some(account)) => Some(account.account()),
        (MailProvider::OutlookM365, None) => bail!(
            "--provider outlook needs --microsoft-account personal (Outlook.com) or work \
             (Microsoft 365)"
        ),
        (_, Some(_)) => bail!("--microsoft-account applies to --provider outlook only"),
        (_, None) => None,
    };
    if provider != MailProvider::OutlookM365 && options.graph_options_given() {
        bail!(
            "--graph-access-token-file, --graph-device-code and --graph-client-id apply to \
             --provider outlook only"
        );
    }
    if provider == MailProvider::OutlookM365 && options.gmail_options_given() {
        bail!(
            "--gmail-access-token-file, --service-account-key and --workspace-user apply to the \
             Google providers only"
        );
    }
    let access = match options.via {
        ViaArg::Browser => {
            if options.api_options_given() {
                bail!(
                    "--gmail-access-token-file, --service-account-key, --workspace-user and the \
                     --graph-* options belong to --via api; the settings-UI playbook (--via \
                     browser) needs none of them"
                );
            }
            PlaybookAccess::Browser {
                profile: options.browser_profile.clone(),
            }
        }
        ViaArg::Api => {
            if options.browser_profile.is_some() {
                bail!("--browser-profile applies to --via browser only");
            }
            PlaybookAccess::Api(match provider {
                MailProvider::ConsumerGmail => ApiCredentials::GmailAccessToken(
                    options.gmail_access_token_file.clone().ok_or_else(|| {
                        anyhow!(
                            "--provider gmail --via api needs --gmail-access-token-file (an OAuth \
                             access token granted gmail.settings.basic)"
                        )
                    })?,
                ),
                MailProvider::GoogleWorkspace => ApiCredentials::WorkspaceServiceAccount {
                    key: options.service_account_key.clone().ok_or_else(|| {
                        anyhow!("--provider google-workspace --via api needs --service-account-key")
                    })?,
                    user: options.workspace_user.clone().filter(|u| u.contains('@')).ok_or_else(
                        || {
                            anyhow!(
                                "--provider google-workspace --via api needs --workspace-user \
                                 <EMAIL>"
                            )
                        },
                    )?,
                },
                MailProvider::OutlookM365 => graph_credentials(options)?,
                MailProvider::YahooMail => bail!(
                    "--provider yahoo has no --via api: Yahoo publishes no mail-settings API; use \
                     --via browser"
                ),
                MailProvider::Fastmail => bail!(
                    "--provider fastmail has no --via api: Fastmail's API tokens reach JMAP mail, \
                     submission, contacts, vacation responses and masked email, but no rules or \
                     Sieve scripts (https://www.fastmail.com/dev/); use --via browser"
                ),
                MailProvider::ProtonMail => bail!(
                    "--provider proton has no --via api: Proton publishes no settings API; use \
                     --via browser"
                ),
            })
        }
    };
    let (_, sender_domains) = resolve_sender_profiles(&options.sender_profiles)?;
    let seconds = options.step_up_timeout_seconds.unwrap_or(600);
    if !STEP_UP_TIMEOUT_RANGE.contains(&seconds) {
        bail!("--step-up-timeout-seconds must be between 30 and 3600");
    }
    Ok(PlaybookPlan {
        provider,
        access,
        sender_domains,
        step_up_timeout: Duration::from_secs(seconds),
        microsoft_account,
    })
}

/// The login sender profiles `requested` names (`claude` when none) and
/// their sender domains, without duplicates; a forwarding-confirmation or
/// unknown profile is refused. Shared by `--mode playbook` and `--mode
/// agent-interactive`.
pub(crate) fn resolve_sender_profiles(requested: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    let names: Vec<String> = if requested.is_empty() {
        vec!["claude".to_string()]
    } else {
        requested.to_vec()
    };
    let profiles = LoginSenderProfiles::built_in();
    let mut sender_domains = Vec::new();
    for name in &names {
        if is_forwarding_confirmation_profile(name) {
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
    Ok((names, sender_domains))
}

/// The Graph credentials of `--provider outlook --via api` (spec § 4,
/// "Graph sign-in for the API variant"): exactly one of a token file and the
/// device-code sign-in, which needs the operator's own client id (Agent
/// Harbor ships no Entra app registration).
fn graph_credentials(options: &PlaybookOptions) -> Result<ApiCredentials> {
    match (
        &options.graph_access_token_file,
        options.graph_device_code,
        &options.graph_client_id,
    ) {
        (Some(_), true, _) => {
            bail!("use either --graph-access-token-file or --graph-device-code, not both")
        }
        (Some(_), false, Some(_)) => {
            bail!("--graph-client-id applies to --graph-device-code only")
        }
        (Some(path), false, None) => Ok(ApiCredentials::GraphAccessToken(path.clone())),
        (None, true, Some(client_id)) => Ok(ApiCredentials::GraphDeviceCode {
            client_id: client_id.trim().to_string(),
        }),
        (None, true, None) => bail!(
            "--graph-device-code needs --graph-client-id <ID>: Agent Harbor ships no Microsoft \
             Entra app registration, so register one (multi-tenant and personal accounts, \
             \"Allow public client flows\" on, delegated MailboxSettings.ReadWrite) and pass its \
             application (client) id, or use --graph-access-token-file"
        ),
        (None, false, Some(_)) => {
            bail!("--graph-client-id applies to --graph-device-code only")
        }
        (None, false, None) => bail!(
            "--provider outlook --via api needs --graph-access-token-file <FILE> (a Microsoft \
             Graph token granted MailboxSettings.ReadWrite) or --graph-device-code \
             --graph-client-id <ID>"
        ),
    }
}

/// What the operator is told on stderr before setup changes anything, once
/// the options are valid: for Proton, the consequence the operator accepted
/// with `--proton-accept-e2ee-off` (spec § 4, "Proton Mail playbook (part
/// C)", "Decision: the operator accepts the encryption change"). `None` for
/// every other provider.
pub fn pre_setup_notice(plan: &PlaybookPlan) -> Option<String> {
    (plan.provider == MailProvider::ProtonMail).then(|| {
        format!(
            "With --proton-accept-e2ee-off you accept this before anything changes: {} Setup \
             now creates a forwarding rule that sends only the sender profiles' login mail \
             to the Agent Harbor login address.",
            ah_credentials::forwarding_setup::proton::PROTON_ENCRYPTION_NOTE
        )
    })
}

/// The page the setup window opens on for `plan` under `target`.
pub fn start_url(plan: &PlaybookPlan, target: &PlaybookTarget) -> String {
    match plan.provider {
        MailProvider::OutlookM365 => OutlookUiPlaybook::rules_url(
            target,
            plan.microsoft_account.unwrap_or(MicrosoftAccount::Personal),
        ),
        MailProvider::YahooMail => YahooUiPlaybook::start_url(target),
        MailProvider::Fastmail => FastmailUiPlaybook::rules_url(target),
        MailProvider::ProtonMail => ProtonUiPlaybook::forwarding_url(target),
        MailProvider::ConsumerGmail | MailProvider::GoogleWorkspace => {
            GmailUiPlaybook::fwdandpop_url(target)
        }
    }
}

/// The warning `--browser-profile` prints once (spec § 4, "Profile").
pub fn browser_profile_warning(name: &str) -> String {
    format!(
        "Warning: the web-mail session will be kept in the Agent Browser Profile '{name}'. `ah \
         credentials push` seals that profile into the vault and synchronizes it to your other \
         devices, and any agent allowed to run `ah browser --profile {name}` can read the \
         mailbox. Omit --browser-profile to use a throw-away profile instead."
    )
}

/// For `--via browser`: the browser preflight, and the visible setup window
/// on the provider's Forwarding settings, proven visible. Runs before the
/// mailbox is created; `None` for `--via api`.
pub async fn open_setup_window(plan: &PlaybookPlan) -> Result<Option<ElectronSetupBrowser>> {
    let PlaybookAccess::Browser { profile } = &plan.access else {
        return Ok(None);
    };
    if let Some(name) = profile {
        eprintln!("{}", browser_profile_warning(name));
    }
    let target = PlaybookTarget::Production;
    let browser = ElectronSetupBrowser::open(SetupBrowserOptions {
        provider: plan.provider,
        start_url: start_url(plan, &target),
        target,
        profile: profile.clone().map_or(SetupProfile::Throwaway, SetupProfile::Managed),
        display: SetupDisplay::Operator,
    })
    .await
    .context("open the setup window")?;
    eprintln!(
        "Opened the setup window ({}x{}); watch it, and complete sign-in and verification prompts \
         there.",
        browser.evidence().width,
        browser.evidence().height
    );
    Ok(Some(browser))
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

/// What a playbook run produced: the `playbook` object of the JSON document
/// and, on failure, the error `setup` exits with.
#[derive(Debug)]
pub struct PlaybookOutcome {
    /// The report (`"action": "playbook"`) or the failure
    /// (`"action": "playbook-failed"`).
    pub value: Value,
    /// The failure summary (what was left in place), when the run failed.
    pub error: Option<anyhow::Error>,
}

/// The `window` object of the JSON document (spec § 4, "JSON output").
fn window_value(evidence: &VisibilityEvidence) -> Value {
    json!({ "mode": "visible-managed", "verified": evidence.is_visible() })
}

/// Run `plan` for `account`'s new login mailbox `address`, in `browser` for
/// the settings-UI playbook. Human output goes to `out`; with `json` nothing
/// is written there (progress goes to stderr) and the report is only
/// returned.
pub async fn run_playbook(
    plan: &PlaybookPlan,
    client: &LoginMailboxClient,
    account: &str,
    address: &str,
    browser: Option<&ElectronSetupBrowser>,
    json: bool,
    out: &mut dyn Write,
) -> PlaybookOutcome {
    let target = PlaybookTarget::Production;
    let failed_before_start = |error: anyhow::Error| PlaybookOutcome {
        value: json!({
            "action": "playbook-failed",
            "provider": plan.provider.id(),
            "error": "invalid-request",
            "message": format!("{error:#}"),
            "applied": Vec::<String>::new(),
        }),
        error: Some(error),
    };
    let channel = RestLoginMailChannel::new(client.clone(), account);
    match &plan.access {
        PlaybookAccess::Browser { .. } => {
            let Some(browser) = browser else {
                return failed_before_start(anyhow!("the setup window is not open"));
            };
            let playbook: Box<dyn Playbook> = match plan.provider {
                MailProvider::OutlookM365 => Box::new(OutlookUiPlaybook::new(
                    plan.microsoft_account.unwrap_or(MicrosoftAccount::Personal),
                )),
                MailProvider::YahooMail => Box::new(YahooUiPlaybook::new()),
                MailProvider::Fastmail => Box::new(FastmailUiPlaybook::new()),
                MailProvider::ProtonMail => Box::new(ProtonUiPlaybook::new()),
                other => match GmailUiPlaybook::new(other) {
                    Ok(playbook) => Box::new(playbook),
                    Err(error) => return failed_before_start(error.into()),
                },
            };
            drive_playbook(
                playbook.as_ref(),
                &channel,
                Some(browser as &dyn SetupBrowser),
                Some(browser.evidence()),
                plan,
                address,
                target,
                json,
                out,
            )
            .await
        }
        PlaybookAccess::Api(credentials) => {
            let playbook = match api_playbook(credentials, plan, &target).await {
                Ok(playbook) => playbook,
                Err(error) => {
                    // A Graph sign-in that failed keeps its own code.
                    let code = error
                        .downcast_ref::<PlaybookError>()
                        .map_or("invalid-request", PlaybookError::code);
                    let mut outcome = failed_before_start(error);
                    outcome.value["error"] = json!(code);
                    return outcome;
                }
            };
            drive_playbook(
                playbook.as_ref(),
                &channel,
                None,
                None,
                plan,
                address,
                target,
                json,
                out,
            )
            .await
        }
    }
}

/// Sign in to Microsoft Graph with the device authorization grant: the
/// verification URL and the code go to stderr; Ctrl-C cancels.
async fn graph_device_code_token(
    client_id: &str,
    account: MicrosoftAccount,
    target: &PlaybookTarget,
) -> Result<GraphToken> {
    let sign_in = DeviceCodeSignIn::new(target, account, client_id)?;
    let grant = sign_in.start().await?;
    eprintln!(
        "ACTION NEEDED: to let Agent Harbor create the Outlook rule, open {} in any browser and \
         enter the code {} (it asks only for permission to manage mailbox settings; nothing is \
         stored after this run).",
        grant.verification_uri, grant.user_code
    );
    let cancel = SetupCancel::new();
    let on_interrupt = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        })
    };
    let token = sign_in.poll(&grant, &cancel).await;
    on_interrupt.abort();
    let token = token?;
    eprintln!("Signed in to Microsoft Graph.");
    Ok(token)
}

async fn api_playbook(
    credentials: &ApiCredentials,
    plan: &PlaybookPlan,
    target: &PlaybookTarget,
) -> Result<Box<dyn Playbook>> {
    let microsoft_account = plan.microsoft_account.unwrap_or(MicrosoftAccount::Personal);
    Ok(match credentials {
        ApiCredentials::GraphAccessToken(path) => {
            let token = GraphToken::new(read_secret(path, "Microsoft Graph access token file")?)?;
            Box::new(GraphApiPlaybook::new(
                GraphRules::new(target, token)?,
                microsoft_account,
            ))
        }
        ApiCredentials::GraphDeviceCode { client_id } => {
            let token = graph_device_code_token(client_id, microsoft_account, target).await?;
            Box::new(GraphApiPlaybook::new(
                GraphRules::new(target, token)?,
                microsoft_account,
            ))
        }
        ApiCredentials::GmailAccessToken(path) => {
            let token = read_secret(path, "Gmail access token file")?;
            Box::new(GmailApiPlaybook::consumer(GmailApi::new(
                target, "me", token,
            )?))
        }
        ApiCredentials::WorkspaceServiceAccount { key, user } => {
            let text = read_secret(key, "service-account key file")?;
            let key = ServiceAccountKey::from_json(&text)?;
            let token = key
                .delegated_access_token(
                    user,
                    &[SCOPE_SETTINGS_BASIC, SCOPE_SETTINGS_SHARING],
                    target,
                )
                .await?;
            Box::new(GmailApiPlaybook::workspace(GmailApi::new(
                target, user, token,
            )?))
        }
    })
}

/// Run `playbook` (module documentation); the reusable core of
/// [`run_playbook`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn drive_playbook(
    playbook: &dyn Playbook,
    channel: &dyn LoginMailChannel,
    browser: Option<&dyn SetupBrowser>,
    evidence: Option<&VisibilityEvidence>,
    plan: &PlaybookPlan,
    address: &str,
    target: PlaybookTarget,
    json: bool,
    out: &mut dyn Write,
) -> PlaybookOutcome {
    let cancel = SetupCancel::new();
    let on_interrupt = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        })
    };
    let config = RunnerConfig {
        step_up_timeout: plan.step_up_timeout,
        ..RunnerConfig::default()
    };
    let request = SetupRequest {
        inbound: address.to_string(),
        sender_domains: plan.sender_domains.clone(),
        target,
    };
    let progress = format!(
        "Configuring {} forwarding of {} mail with the shipped playbook…",
        plan.provider,
        plan.sender_domains.join(", ")
    );
    if json {
        eprintln!("{progress}");
    } else {
        let _ = writeln!(out, "{progress}");
    }
    let prompter = TerminalPrompter;
    let runner = match PlaybookRunner::new(channel, &prompter) {
        Ok(runner) => runner.with_cancel(cancel).with_config(config),
        Err(error) => {
            on_interrupt.abort();
            return PlaybookOutcome {
                value: json!({
                    "action": "playbook-failed",
                    "provider": plan.provider.id(),
                    "error": error.code(),
                    "message": error.to_string(),
                    "applied": Vec::<String>::new(),
                }),
                error: Some(error.into()),
            };
        }
    };
    let runner = match browser {
        Some(browser) => runner.with_browser(browser),
        None => runner,
    };
    let outcome = runner.run(playbook, &request).await;
    on_interrupt.abort();
    match outcome {
        Ok(report) => {
            let mut value = report_value(&report);
            if let Some(evidence) = evidence {
                value["window"] = window_value(evidence);
            }
            if !json {
                write_report_human(&report, out);
            }
            PlaybookOutcome { value, error: None }
        }
        Err(failure) => {
            let mut value = failure_value(&failure);
            if let Some(evidence) = evidence {
                value["window"] = window_value(evidence);
            }
            PlaybookOutcome {
                value,
                error: Some(anyhow!("{}", failure.summary())),
            }
        }
    }
}

fn steps_of(report: &SetupReport) -> Vec<(&'static str, &'static str, String)> {
    report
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
        .collect()
}

/// The `playbook` object of a successful run.
fn report_value(report: &SetupReport) -> Value {
    json!({
        "action": "playbook",
        "provider": report.provider.id(),
        "applied": report.applied.iter().map(|c| c.code()).collect::<Vec<_>>(),
        "steps": steps_of(report)
            .iter()
            .map(|(s, k, o)| json!({"step": s, "kind": k, "outcome": o}))
            .collect::<Vec<_>>(),
        "scope": {
            "scopedFilters": report.scope.scoped_filters,
            "globalForwardingElsewhere": report.scope.global_forwarding_elsewhere,
            "globalForwardingChecked": report.scope.global_forwarding_checked,
            "deliveryProbed": report.scope.delivery_probed,
        },
        "notes": report.notes,
    })
}

/// The `playbook` object of a failed run (spec § 4, "JSON output"; part B
/// adds `reason`, `fallbacks` and `notes`).
fn failure_value(failure: &SetupFailure) -> Value {
    let mut value = json!({
        "action": "playbook-failed",
        "provider": failure.provider.id(),
        "error": failure.error.code(),
        "message": failure.error.to_string(),
        "applied": failure.applied.iter().map(|c| c.code()).collect::<Vec<_>>(),
        "fallbacks": failure.fallbacks.iter().map(|f| f.code()).collect::<Vec<_>>(),
        "notes": failure.notes,
    });
    if let PlaybookError::SenderScopedForwardingUnavailable { reason } = &failure.error {
        value["reason"] = json!(reason.code());
    }
    value
}

fn write_report_human(report: &SetupReport, out: &mut dyn Write) {
    for (step, kind, outcome) in &steps_of(report) {
        let _ = writeln!(out, "  {step} ({kind}): {outcome}");
    }
    let _ = writeln!(
        out,
        "Verified: {} sender-scoped filter(s) forward to the login address; global forwarding \
         {}.",
        report.scope.scoped_filters,
        if report.scope.global_forwarding_checked {
            "does not"
        } else {
            "could not be read on this path"
        }
    );
    for note in &report.notes {
        let _ = writeln!(out, "Note: {note}");
    }
    if report.scope.global_forwarding_elsewhere {
        let _ = writeln!(
            out,
            "Note: forwarding of all mail to another address of yours is on; it was left as you \
             configured it."
        );
    }
}

/// The one JSON document of `setup --json` (spec § 4, "JSON output"): the
/// address fields, plus the `playbook` object for `--mode playbook`.
pub fn setup_document(address: Value, playbook: Option<Value>) -> Value {
    let mut document = address;
    if let Some(playbook) = playbook {
        document["playbook"] = playbook;
    }
    document
}

/// Close the setup window after a run (module documentation): at once on
/// success or without a terminal; after a failure at a terminal, once the
/// operator closes it, presses Enter or Ctrl-C, or `limit` elapses.
pub async fn finish_setup_window(
    browser: ElectronSetupBrowser,
    failed: bool,
    limit: Duration,
    json: bool,
) {
    let interactive = std::io::stdin().is_terminal();
    finish_setup_window_with(browser, failed, limit, json, interactive, enter_pressed()).await;
}

/// Why [`finish_setup_window_with`] closed the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WindowFinish {
    /// At once: the run succeeded, or there is no terminal to wait at.
    Immediately,
    /// The operator closed the window.
    OperatorClosed,
    /// The operator pressed Enter.
    Enter,
    /// The operator pressed Ctrl-C.
    Interrupted,
    /// The step-up timeout elapsed.
    TimedOut,
}

/// Resolves when the operator presses Enter (or stdin ends).
///
/// The read runs on a plain thread, not on tokio's blocking pool: dropping a
/// runtime waits for its running blocking tasks, so a `read_line` the operator
/// never answers (they closed the window instead) would keep `ah` from
/// exiting. A detached thread ends with the process.
async fn enter_pressed() {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let spawned = std::thread::Builder::new().name("setup-window-enter".into()).spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        let _ = sender.send(());
    });
    match spawned {
        Ok(_) => {
            let _ = receiver.await;
        }
        // Without the reader, only closing the window, Ctrl-C or the
        // timeout end the wait.
        Err(_) => std::future::pending::<()>().await,
    }
}

/// [`finish_setup_window`] with the terminal check and the Enter key
/// injected (`interactive`, `enter`), so the stay-open path can be tested.
/// `enter` is polled only while the window stays open.
pub(crate) async fn finish_setup_window_with(
    browser: ElectronSetupBrowser,
    failed: bool,
    limit: Duration,
    json: bool,
    interactive: bool,
    enter: impl std::future::Future<Output = ()>,
) -> WindowFinish {
    let mut finish = WindowFinish::Immediately;
    if failed && interactive && !browser.is_closed() {
        eprintln!("The setup window stays open; close it or press Enter to finish.");
        finish = tokio::select! {
            closed = browser.wait_closed(limit) => {
                if closed { WindowFinish::OperatorClosed } else { WindowFinish::TimedOut }
            }
            _ = enter => WindowFinish::Enter,
            _ = tokio::signal::ctrl_c() => WindowFinish::Interrupted,
        };
    }
    let was_open = !browser.is_closed();
    let outcome = browser.close().await;
    if was_open {
        let notice = "Closed the setup window.";
        if json {
            eprintln!("{notice}");
        } else {
            println!("{notice}");
        }
    }
    if let Some(warning) = outcome.cleanup_warning {
        eprintln!("Warning: {warning}");
    }
    finish
}

#[cfg(test)]
mod tests {
    //! # Fakes, and why each is justified
    //!
    //! * **The playbook** in `test_setup_playbook_json_is_one_document` is
    //!   [`ApiStub`], a two-step API playbook whose state and outcome the test
    //!   scripts: the test is about what `setup` prints, and the real
    //!   playbooks are covered against the hermetic mocks elsewhere
    //!   (`ah-credentials/tests/forwarding_playbooks_m23.rs`,
    //!   `tests/forwarding_setup_browser_m23.rs`).
    //! * **The login mailbox** is [`NoMailbox`]: the stub triggers no
    //!   confirmation, so the runner never opens a login, and any use fails.
    //! * **The automation host** in
    //!   `test_setup_window_stays_open_after_a_failure_at_a_terminal` is
    //!   [`WindowHost`], which answers the setup calls and reports the window
    //!   closed when the test says the operator closed it. The test is about
    //!   when `setup` closes the window (the terminal, Enter, Ctrl-C and the
    //!   timeout), which needs no real browser; the host's own window-closed
    //!   report is tested with a real browser in
    //!   `tests/forwarding_setup_browser_m23.rs`. The terminal and the Enter
    //!   key are injected for the same reason: a test has no operator.

    use super::*;
    use ah_credentials::email_link::ResolvedLink;
    use ah_credentials::forwarding_setup::{
        AppliedChange, ForwardingAddress, ForwardingFilter, ForwardingState, GlobalForwarding,
        PlaybookError, RunContext, StepKind, StepSpec,
    };
    use ah_credentials::login_mail_channel::{LoginMailChannelError, PendingLogin};
    use uuid::Uuid;

    const INBOUND: &str = "owner.login-fixturetoken@mail.example.test";

    fn options(provider: ProviderArg, via: ViaArg) -> PlaybookOptions {
        PlaybookOptions {
            provider: Some(provider),
            via,
            ..PlaybookOptions::default()
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn requests_that_cannot_run_are_refused_before_anything_is_created() {
        // The settings-UI path is planned (part A2), in a throw-away profile
        // unless --browser-profile names one.
        let plan = plan_playbook(&options(ProviderArg::Gmail, ViaArg::Browser)).expect("browser");
        assert!(matches!(
            plan.access,
            PlaybookAccess::Browser { profile: None }
        ));
        let mut named = options(ProviderArg::GoogleWorkspace, ViaArg::Browser);
        named.browser_profile = Some("work-mail".into());
        assert!(matches!(
            plan_playbook(&named).unwrap().access,
            PlaybookAccess::Browser { profile: Some(ref p) } if p == "work-mail"
        ));
        // API options with --via browser, and --browser-profile with --via
        // api, are refused.
        let mut mixed = options(ProviderArg::Gmail, ViaArg::Browser);
        mixed.gmail_access_token_file = Some(PathBuf::from("/nonexistent/token"));
        assert!(plan_playbook(&mixed).unwrap_err().to_string().contains("--via api"));
        let mut mixed = options(ProviderArg::Gmail, ViaArg::Api);
        mixed.gmail_access_token_file = Some(PathBuf::from("/nonexistent/token"));
        mixed.browser_profile = Some("work-mail".into());
        assert!(plan_playbook(&mixed).unwrap_err().to_string().contains("--via browser only"));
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
        for confirmation in [
            "google-forwarding-confirmation",
            "yahoo-forwarding-confirmation",
            "proton-forwarding-confirmation",
        ] {
            gmail.sender_profiles = vec![confirmation.into()];
            let error = plan_playbook(&gmail).unwrap_err().to_string();
            assert!(error.contains("not a login sender"), "{error}");
        }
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
        assert!(browser_profile_warning("work-mail").contains("ah credentials push"));
    }

    /// CM5 part B (spec § 4, "Playbook CLI"): the Outlook and Yahoo
    /// refusals, all before anything is created.
    #[test]
    #[serial_test::parallel(env)]
    fn part_b_options_are_refused_before_anything_is_created() {
        let token = || Some(PathBuf::from("/nonexistent/graph-token"));
        let outlook = |via: ViaArg, account: Option<MicrosoftAccountArg>| PlaybookOptions {
            microsoft_account: account,
            ..options(ProviderArg::Outlook, via)
        };
        let personal = Some(MicrosoftAccountArg::Personal);
        let refused = |options: PlaybookOptions, needle: &str| {
            let error = plan_playbook(&options).map(|_| ()).unwrap_err().to_string();
            assert!(error.contains(needle), "{needle:?} in {error}");
        };
        // --provider outlook needs --microsoft-account, which nothing else takes.
        refused(outlook(ViaArg::Browser, None), "--microsoft-account");
        refused(
            PlaybookOptions {
                microsoft_account: personal,
                ..options(ProviderArg::Gmail, ViaArg::Browser)
            },
            "--provider outlook only",
        );
        // The browser path: planned for both providers, with no API option.
        let plan = plan_playbook(&outlook(ViaArg::Browser, personal)).expect("outlook browser");
        assert_eq!(plan.microsoft_account, Some(MicrosoftAccount::Personal));
        assert!(matches!(
            plan.access,
            PlaybookAccess::Browser { profile: None }
        ));
        assert!(
            start_url(&plan, &PlaybookTarget::Production)
                .starts_with("https://outlook.live.com/mail/0/options/mail/rules")
        );
        let work =
            plan_playbook(&outlook(ViaArg::Browser, Some(MicrosoftAccountArg::Work))).unwrap();
        assert!(
            start_url(&work, &PlaybookTarget::Production)
                .starts_with("https://outlook.office.com/mail/options/mail/rules")
        );
        let yahoo = plan_playbook(&options(ProviderArg::Yahoo, ViaArg::Browser)).expect("yahoo");
        assert_eq!(
            start_url(&yahoo, &PlaybookTarget::Production),
            "https://mail.yahoo.com/"
        );
        refused(
            PlaybookOptions {
                graph_access_token_file: token(),
                ..outlook(ViaArg::Browser, personal)
            },
            "--via api",
        );
        // The API path: exactly one sign-in.
        refused(
            outlook(ViaArg::Api, personal),
            "--graph-access-token-file <FILE>",
        );
        let plan = plan_playbook(&PlaybookOptions {
            graph_access_token_file: token(),
            ..outlook(ViaArg::Api, personal)
        })
        .expect("token file");
        assert!(matches!(
            plan.access,
            PlaybookAccess::Api(ApiCredentials::GraphAccessToken(_))
        ));
        let plan = plan_playbook(&PlaybookOptions {
            graph_device_code: true,
            graph_client_id: Some("00000000-0000-4000-8000-00000000c1d0".into()),
            ..outlook(ViaArg::Api, Some(MicrosoftAccountArg::Work))
        })
        .expect("device code");
        assert!(matches!(
            plan.access,
            PlaybookAccess::Api(ApiCredentials::GraphDeviceCode { .. })
        ));
        refused(
            PlaybookOptions {
                graph_device_code: true,
                ..outlook(ViaArg::Api, personal)
            },
            "ships no Microsoft Entra app registration",
        );
        refused(
            PlaybookOptions {
                graph_access_token_file: token(),
                graph_device_code: true,
                graph_client_id: Some("x".into()),
                ..outlook(ViaArg::Api, personal)
            },
            "not both",
        );
        refused(
            PlaybookOptions {
                graph_client_id: Some("x".into()),
                ..outlook(ViaArg::Api, personal)
            },
            "--graph-device-code only",
        );
        refused(
            PlaybookOptions {
                graph_access_token_file: token(),
                graph_client_id: Some("x".into()),
                ..outlook(ViaArg::Api, personal)
            },
            "--graph-device-code only",
        );
        // The Graph options belong to Outlook, the Gmail ones to Google.
        refused(
            PlaybookOptions {
                graph_access_token_file: token(),
                ..options(ProviderArg::Gmail, ViaArg::Api)
            },
            "--provider outlook only",
        );
        refused(
            PlaybookOptions {
                gmail_access_token_file: token(),
                ..outlook(ViaArg::Api, personal)
            },
            "Google providers only",
        );
        // Yahoo publishes no settings API.
        refused(options(ProviderArg::Yahoo, ViaArg::Api), "no --via api");
        refused(
            PlaybookOptions {
                browser_profile: Some("mail".into()),
                graph_access_token_file: token(),
                ..outlook(ViaArg::Api, personal)
            },
            "--via browser only",
        );
    }

    /// CM5 part C (spec § 4, "Playbook CLI"): the Fastmail and Proton
    /// refusals, all before anything is created, and the plans that run.
    #[test]
    #[serial_test::parallel(env)]
    fn part_c_options_are_refused_before_anything_is_created() {
        let refused = |options: PlaybookOptions, needle: &str| {
            let error = plan_playbook(&options).map(|_| ()).unwrap_err().to_string();
            assert!(error.contains(needle), "{needle:?} in {error}");
        };
        let proton = |via: ViaArg| PlaybookOptions {
            proton_accept_e2ee_off: true,
            ..options(ProviderArg::Proton, via)
        };
        // Neither provider has an API path that reaches rules.
        refused(
            options(ProviderArg::Fastmail, ViaArg::Api),
            "no rules or Sieve",
        );
        refused(proton(ViaArg::Api), "no settings API");
        // Proton needs the encryption acknowledgement, which nothing else
        // takes.
        refused(
            options(ProviderArg::Proton, ViaArg::Browser),
            "--proton-accept-e2ee-off",
        );
        for other in [
            ProviderArg::Fastmail,
            ProviderArg::Gmail,
            ProviderArg::Yahoo,
        ] {
            refused(
                PlaybookOptions {
                    proton_accept_e2ee_off: true,
                    ..options(other, ViaArg::Browser)
                },
                "--provider proton only",
            );
        }
        assert!(
            PlaybookOptions {
                proton_accept_e2ee_off: true,
                ..PlaybookOptions::default()
            }
            .any(),
            "the flag needs --mode playbook"
        );
        // The Graph and Gmail options stay with their providers.
        refused(
            PlaybookOptions {
                graph_device_code: true,
                ..options(ProviderArg::Fastmail, ViaArg::Browser)
            },
            "--provider outlook only",
        );
        refused(
            PlaybookOptions {
                microsoft_account: Some(MicrosoftAccountArg::Personal),
                ..proton(ViaArg::Browser)
            },
            "--provider outlook only",
        );
        refused(
            PlaybookOptions {
                gmail_access_token_file: Some(PathBuf::from("/nonexistent/token")),
                ..proton(ViaArg::Browser)
            },
            "--via api",
        );
        // The browser plans open on each provider's settings page.
        let fastmail = plan_playbook(&options(ProviderArg::Fastmail, ViaArg::Browser))
            .expect("fastmail browser");
        assert_eq!(fastmail.provider, MailProvider::Fastmail);
        assert_eq!(
            start_url(&fastmail, &PlaybookTarget::Production),
            "https://app.fastmail.com/settings/filters"
        );
        let proton_plan = plan_playbook(&proton(ViaArg::Browser)).expect("proton browser");
        assert_eq!(
            start_url(&proton_plan, &PlaybookTarget::Production),
            "https://account.proton.me/u/0/mail/auto-reply"
        );
        assert!(matches!(
            proton_plan.access,
            PlaybookAccess::Browser { profile: None }
        ));
        // Review decision 1: the CLI explains the encryption consequence
        // before anything changes, for Proton only.
        let notice = pre_setup_notice(&proton_plan).expect("a Proton notice");
        assert!(
            notice.contains("turns off end-to-end encryption")
                && notice.contains("turns it back on"),
            "{notice}"
        );
        assert!(pre_setup_notice(&fastmail).is_none());
    }

    /// The login mailbox stand-in (module header).
    struct NoMailbox;

    #[async_trait::async_trait]
    impl LoginMailChannel for NoMailbox {
        async fn open(
            &self,
            _profile: &str,
            _ttl: Option<Duration>,
        ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
            Err(LoginMailChannelError::NoMailbox)
        }
        async fn take(
            &self,
            _nonce: Uuid,
        ) -> std::result::Result<Option<ResolvedLink>, LoginMailChannelError> {
            Err(LoginMailChannelError::NoMailbox)
        }
        async fn close(&self, _nonce: Uuid) -> std::result::Result<bool, LoginMailChannelError> {
            Ok(false)
        }
    }

    /// The scripted playbook (module header): it creates the scoped filter,
    /// then either passes the gate or fails its second step.
    struct ApiStub {
        fail: bool,
        filter_created: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl Playbook for ApiStub {
        fn provider(&self) -> MailProvider {
            MailProvider::ConsumerGmail
        }
        fn uses_browser(&self) -> bool {
            false
        }
        fn steps(&self) -> Vec<StepSpec> {
            vec![
                StepSpec::new("create-sender-filter", StepKind::Api, "create the filter"),
                StepSpec::new("second", StepKind::Api, "a second step"),
                StepSpec::new("verify-scope", StepKind::Verify, "verify"),
            ]
        }
        async fn observe(
            &self,
            _cx: &RunContext<'_>,
        ) -> std::result::Result<ForwardingState, PlaybookError> {
            let mut filters = Vec::new();
            if self.filter_created.load(std::sync::atomic::Ordering::SeqCst) {
                filters.push(ForwardingFilter::gmail(
                    Some("mail.anthropic.com".into()),
                    Some(INBOUND.into()),
                ));
            }
            Ok(ForwardingState {
                addresses: vec![ForwardingAddress {
                    email: INBOUND.into(),
                    confirmed: true,
                }],
                global: GlobalForwarding::Disabled,
                filters,
            })
        }
        fn satisfied(&self, step: &StepSpec, _: &ForwardingState, _: &RunContext<'_>) -> bool {
            step.id == "second" && !self.fail
        }
        async fn run_step(
            &self,
            step: &StepSpec,
            _: &ForwardingState,
            _: &RunContext<'_>,
        ) -> std::result::Result<Vec<AppliedChange>, PlaybookError> {
            match step.id {
                "create-sender-filter" => {
                    self.filter_created.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(vec![AppliedChange::SenderFilterCreated])
                }
                _ => Err(PlaybookError::Api("the provider answered 500".into())),
            }
        }
    }

    fn plan() -> PlaybookPlan {
        PlaybookPlan {
            provider: MailProvider::ConsumerGmail,
            access: PlaybookAccess::Api(ApiCredentials::GmailAccessToken(PathBuf::from(
                "/nonexistent",
            ))),
            sender_domains: vec!["mail.anthropic.com".into()],
            step_up_timeout: Duration::from_secs(30),
            microsoft_account: None,
        }
    }

    fn address() -> Value {
        json!({
            "action": "set up",
            "account": "mailbox-fixture",
            "slug": "owner",
            "address": INBOUND,
            "registeredAt": "2026-10-20T00:00:00Z",
        })
    }

    /// Every JSON value in `bytes`.
    fn documents(bytes: &[u8]) -> Vec<Value> {
        serde_json::Deserializer::from_slice(bytes)
            .into_iter::<Value>()
            .collect::<std::result::Result<_, _>>()
            .expect("stdout is JSON")
    }

    /// CM5 part A2: `setup --mode playbook --json` writes exactly one JSON
    /// document, on success and on failure; `--mode manual --json` is one
    /// document without `playbook`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_setup_playbook_json_is_one_document() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-cli-test_setup_playbook_json_is_one_document-{}.log",
            std::process::id()
        ));
        let mut test_log = String::new();
        let target = PlaybookTarget::hermetic("http://127.0.0.1:9").unwrap();
        for fail in [false, true] {
            let playbook = ApiStub {
                fail,
                filter_created: Default::default(),
            };
            // Human output would go to stdout; with --json nothing does.
            let mut human = Vec::new();
            let outcome = drive_playbook(
                &playbook,
                &NoMailbox,
                None,
                None,
                &plan(),
                INBOUND,
                target.clone(),
                true,
                &mut human,
            )
            .await;
            assert!(human.is_empty(), "--json writes no human output to stdout");
            assert_eq!(outcome.error.is_some(), fail);
            let mut stdout = Vec::new();
            writeln!(
                stdout,
                "{}",
                serde_json::to_string_pretty(&setup_document(address(), Some(outcome.value)))
                    .unwrap()
            )
            .unwrap();
            let docs = documents(&stdout);
            test_log.push_str(&format!("fail={fail}: {} document(s)\n", docs.len()));
            assert_eq!(docs.len(), 1, "exactly one document (fail={fail})");
            let doc = &docs[0];
            assert_eq!(doc["address"], INBOUND);
            assert_eq!(doc["action"], "set up");
            if fail {
                assert_eq!(doc["playbook"]["action"], "playbook-failed");
                assert_eq!(doc["playbook"]["error"], "provider-api");
                assert_eq!(doc["playbook"]["applied"], json!(["sender-filter-created"]));
            } else {
                assert_eq!(doc["playbook"]["action"], "playbook");
                assert_eq!(doc["playbook"]["scope"]["scopedFilters"], 1);
                assert!(
                    doc["playbook"].get("window").is_none(),
                    "no window for an API run"
                );
            }

            // Without --json the report is human text on stdout.
            let playbook = ApiStub {
                fail,
                filter_created: Default::default(),
            };
            let mut human = Vec::new();
            let _ = drive_playbook(
                &playbook,
                &NoMailbox,
                None,
                None,
                &plan(),
                INBOUND,
                target.clone(),
                false,
                &mut human,
            )
            .await;
            let text = String::from_utf8(human).unwrap();
            assert!(text.starts_with("Configuring Gmail forwarding"), "{text}");
        }

        // A browser run carries the window evidence.
        let evidence = VisibilityEvidence {
            headed: true,
            window_state: "normal".into(),
            width: 1280,
            height: 900,
            visibility_state: "visible".into(),
            bounds: Some(ah_credentials::forwarding_setup::WindowBounds {
                left: 0,
                top: 0,
                width: 1280,
                height: 900,
            }),
            work_areas: vec![ah_credentials::forwarding_setup::WindowBounds {
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
            }],
            product: Some("Chrome/141.0.0.0".into()),
            ..VisibilityEvidence::hidden()
        };
        assert_eq!(
            window_value(&evidence),
            json!({ "mode": "visible-managed", "verified": true })
        );

        // --mode manual --json: one document, no playbook.
        let mut stdout = Vec::new();
        writeln!(
            stdout,
            "{}",
            serde_json::to_string_pretty(&setup_document(address(), None)).unwrap()
        )
        .unwrap();
        let docs = documents(&stdout);
        assert_eq!(docs.len(), 1);
        assert!(docs[0].get("playbook").is_none());

        // CM5 part B: a Yahoo account whose filters only move mail. The real
        // playbook runs against the Yahoo-like mock (in the hidden hermetic
        // browser); `setup --json` still prints one document, now with the
        // refusal's reason and the fallbacks, and exits non-zero.
        let mock = ah_cred_test_server::webmail::yahoo::serve_yahoo(
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            ah_cred_test_server::webmail::yahoo::YahooConfig::default(),
        )
        .await
        .expect("mock yahoo");
        let browser =
            ah_credentials::forwarding_setup::browser::FormBrowser::new().expect("browser");
        let yahoo_plan = PlaybookPlan {
            provider: MailProvider::YahooMail,
            access: PlaybookAccess::Browser { profile: None },
            ..plan()
        };
        let mut human = Vec::new();
        let outcome = drive_playbook(
            &YahooUiPlaybook::new(),
            &NoMailbox,
            Some(&browser),
            None,
            &yahoo_plan,
            INBOUND,
            PlaybookTarget::hermetic(&mock.base).unwrap(),
            true,
            &mut human,
        )
        .await;
        assert!(human.is_empty());
        let error = outcome.error.as_ref().expect("a refusal exits non-zero").to_string();
        test_log.push_str(&format!("yahoo: {error}\n"));
        for needle in [
            "manual-relay",
            "change-login-address",
            "imap-read",
            "Nothing was changed",
        ] {
            assert!(error.contains(needle), "{needle} in {error}");
        }
        let mut stdout = Vec::new();
        writeln!(
            stdout,
            "{}",
            serde_json::to_string_pretty(&setup_document(address(), Some(outcome.value))).unwrap()
        )
        .unwrap();
        let docs = documents(&stdout);
        assert_eq!(docs.len(), 1);
        let playbook = &docs[0]["playbook"];
        assert_eq!(playbook["action"], "playbook-failed");
        assert_eq!(playbook["error"], "sender-scoped-forwarding-unavailable");
        assert_eq!(playbook["reason"], "no-per-sender-forward");
        assert_eq!(
            playbook["fallbacks"],
            json!(["manual-relay", "change-login-address", "imap-read"])
        );
        assert_eq!(playbook["applied"], json!([]));
        assert!(mock.filters().is_empty() && mock.mailbox_writes() == 0);
        std::fs::write(&log_path, test_log).expect("write the test log");
    }
}

#[cfg(test)]
mod window_tests {
    //! The fakes of `test_setup_window_stays_open_after_a_failure_at_a_terminal`
    //! are justified in the header of the `tests` module above.

    use super::*;
    use crate::cloud_coding::SetupRpcReply;
    use crate::credentials::setup_browser::{ProfileHandle, SetupBrowserTransport};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    const SESSION: &str = "setup-window-fixture";

    /// The automation-host stand-in (header of the `tests` module).
    struct WindowHost {
        calls: Arc<Mutex<Vec<String>>>,
        /// Set when the "operator" closed the window: the next reply carries
        /// the host's `setupBrowserClosed` notification.
        operator_closed: Arc<AtomicBool>,
        shut_down: Arc<AtomicBool>,
    }

    impl SetupBrowserTransport for WindowHost {
        fn call(
            &mut self,
            method: &str,
            params: Value,
            _timeout: Duration,
        ) -> Result<SetupRpcReply> {
            let action = params.get("action").and_then(Value::as_str).unwrap_or_default();
            self.calls.lock().unwrap().push(format!("{method}:{action}"));
            let result = match (method, action) {
                ("setupBrowserOpen", _) => json!({
                    "sessionId": SESSION,
                    "evidence": {
                        "headed": true, "windowState": "normal", "width": 1280,
                        "height": 900, "visibilityState": "visible", "restoreAttempted": false,
                        "product": "Chrome/141.0.7390.54",
                    },
                }),
                ("setupBrowserAct", "snapshot") => {
                    json!({ "url": "http://127.0.0.1:9/gmail/settings/fwdandpop", "headings": [] })
                }
                _ => json!({}),
            };
            let closed_sessions = if self.operator_closed.load(Ordering::SeqCst) {
                vec![SESSION.to_string()]
            } else {
                Vec::new()
            };
            Ok(SetupRpcReply {
                result,
                closed_sessions,
            })
        }

        fn shutdown(&mut self) {
            self.shut_down.store(true, Ordering::SeqCst);
        }
    }

    struct Window {
        browser: ElectronSetupBrowser,
        calls: Arc<Mutex<Vec<String>>>,
        operator_closed: Arc<AtomicBool>,
        shut_down: Arc<AtomicBool>,
        root: PathBuf,
        _parent: tempfile::TempDir,
    }

    /// A window on a hermetic target, with a real throw-away profile root.
    fn window() -> Window {
        let parent = tempfile::tempdir().expect("tempdir");
        let root = parent.path().join("profile");
        std::fs::create_dir_all(root.join("browser")).expect("profile root");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let operator_closed = Arc::new(AtomicBool::new(false));
        let shut_down = Arc::new(AtomicBool::new(false));
        let host = WindowHost {
            calls: Arc::clone(&calls),
            operator_closed: Arc::clone(&operator_closed),
            shut_down: Arc::clone(&shut_down),
        };
        let browser = ElectronSetupBrowser::open_with(
            Box::new(host),
            json!({}),
            &PlaybookTarget::hermetic("http://127.0.0.1:9").unwrap(),
            None,
            Some(ProfileHandle::Throwaway { root: root.clone() }),
        )
        .expect("the window opens");
        Window {
            browser,
            calls,
            operator_closed,
            shut_down,
            root,
            _parent: parent,
        }
    }

    /// CM5 part A2 (spec § 4, "Lifecycle"): after a failure at a terminal the
    /// window stays open until the operator closes it, presses Enter or
    /// Ctrl-C, or the step-up timeout elapses; on success, or without a
    /// terminal, it closes at once. Every way out stops the host and deletes
    /// the throw-away profile.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn test_setup_window_stays_open_after_a_failure_at_a_terminal() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-cli-test_setup_window_stays_open_after_a_failure_at_a_terminal-{}.log",
            std::process::id()
        ));
        let mut test_log = String::new();
        let long = Duration::from_secs(60);
        let never = std::future::pending::<()>;

        for (case, failed, interactive) in [
            ("success at a terminal", false, true),
            ("failure without a terminal", true, false),
        ] {
            let w = window();
            let started = std::time::Instant::now();
            let finish =
                finish_setup_window_with(w.browser, failed, long, true, interactive, never()).await;
            test_log.push_str(&format!("{case}: {finish:?} in {:?}\n", started.elapsed()));
            assert_eq!(finish, WindowFinish::Immediately, "{case}");
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{case}: no wait"
            );
            assert!(
                w.calls.lock().unwrap().contains(&"setupBrowserClose:".to_string()),
                "{case}: the window is closed"
            );
            assert!(
                w.shut_down.load(Ordering::SeqCst),
                "{case}: the host is stopped"
            );
            assert!(
                !w.root.exists(),
                "{case}: the throw-away profile is deleted"
            );
        }

        // A failure at a terminal: Enter ends the wait.
        let w = window();
        let finish = finish_setup_window_with(w.browser, true, long, true, true, async {}).await;
        test_log.push_str(&format!("enter: {finish:?}\n"));
        assert_eq!(finish, WindowFinish::Enter);
        assert!(w.calls.lock().unwrap().contains(&"setupBrowserClose:".to_string()));
        assert!(!w.root.exists());

        // The operator closes the window while setup waits: setup notices
        // (the host's notification), does not close it again, and cleans up.
        let w = window();
        let closer = {
            let operator_closed = Arc::clone(&w.operator_closed);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                operator_closed.store(true, Ordering::SeqCst);
            })
        };
        let started = std::time::Instant::now();
        let finish = finish_setup_window_with(w.browser, true, long, true, true, never()).await;
        closer.await.unwrap();
        test_log.push_str(&format!(
            "operator closed: {finish:?} in {:?}\n",
            started.elapsed()
        ));
        assert_eq!(finish, WindowFinish::OperatorClosed);
        assert!(
            started.elapsed() >= Duration::from_millis(1500),
            "it waited"
        );
        let calls = w.calls.lock().unwrap().clone();
        assert!(
            calls.contains(&"setupBrowserAct:snapshot".to_string()),
            "{calls:?}"
        );
        assert!(
            !calls.contains(&"setupBrowserClose:".to_string()),
            "{calls:?}"
        );
        assert!(w.shut_down.load(Ordering::SeqCst));
        assert!(!w.root.exists());

        // Nobody answers: the step-up timeout ends the wait.
        let w = window();
        let started = std::time::Instant::now();
        let finish = finish_setup_window_with(
            w.browser,
            true,
            Duration::from_millis(1500),
            true,
            true,
            never(),
        )
        .await;
        test_log.push_str(&format!(
            "timed out: {finish:?} in {:?}\n",
            started.elapsed()
        ));
        assert_eq!(finish, WindowFinish::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(1500));
        assert!(w.calls.lock().unwrap().contains(&"setupBrowserClose:".to_string()));
        assert!(!w.root.exists());
        std::fs::write(&log_path, test_log).expect("write the test log");
    }
}
