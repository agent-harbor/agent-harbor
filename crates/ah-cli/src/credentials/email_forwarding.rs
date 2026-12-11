// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials email-forwarding …` and the REST login-mail channel
//! (`specs/Email-Login-Link-Forwarding.md` § "Production Login-Mailbox Entry
//! Point", "CLI"; Inbound Email M3B, the CM5 broker wiring of
//! Credential-Automation M23).
//!
//! A login mailbox lives on the server whose mail domain receives the
//! forwarded login mail. Everything here talks to that server's owner-scoped
//! `/api/v1/login-mailboxes` routes:
//!
//! * [`LoginMailboxClient`] — a typed client of the routes;
//! * [`RestLoginMailChannel`] — the production
//!   [`ah_credentials::LoginMailChannel`]: the seam the email-class login
//!   driver ([`ah_credentials::drive_email_login`]) opens, takes and closes a
//!   pending login through;
//! * [`EmailForwardingCommands`] — `setup --mode manual`, `status`, `rotate`,
//!   `revoke` and `receive`;
//! * [`revoke_before_remove`] — what `ah credentials remove` runs before it
//!   removes an account whose login mailbox it set up.
//!
//! # Secrets
//!
//! The address is printed once, by `setup` and `rotate`; it is stored nowhere
//! client-side (the server keeps only its token's hash). The link or code a
//! `receive` takes is printed only with `--reveal`, and only to stdout. No
//! log line or error message carries an address, a link or a code: errors
//! carry the server's problem code and its secret-free detail.

#![allow(clippy::disallowed_methods)] // CLI prints to stdout/stderr.

use std::time::Duration;

use ah_credentials::email_link::ResolvedLink;
use ah_credentials::{
    AccountRegistry, ChannelState, CredentialsConfig, LoginMailChannel, LoginMailChannelError,
    MailArrival, OpenRequest, PendingLogin, VerificationRecord,
};
use ah_rest_api_contract::{
    ActivateLoginMailboxRequest, CreateLoginMailboxRequest, LoginMailboxAddressResponse,
    LoginMailboxArrival, LoginMailboxView, OpenPendingLoginRequest, OpenPendingLoginResponse,
    ProblemDetails, TakePendingLoginResponse,
};
use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use clap::{Subcommand, ValueEnum};
use reqwest::{Method, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::json;
use uuid::Uuid;

use super::email_forwarding_agent::{
    AgentInteractiveOptions, ApproveArg, OperatorTerminal, ProbeTriggerArg, StdioTerminal,
    SurfaceArg, TerminalOperator, plan_agent_interactive, resolve_policy, run_agent_session,
    write_agent_result,
};
use super::email_forwarding_imap::{
    FileImapReadAudit, IMAP_READ_RISKS, IMAP_REVOKE_HINT, ImapLoginLinkInbox, ImapReadOptions,
    ImapRevoke, ImapTlsArg, confirm_consent, load_factor, plan_imap_read, production_tls,
    revoke_imap_read, setup_imap_read, verify_imap_read,
};
use super::email_forwarding_manual::{
    CLIPBOARD_CLEAR_AFTER, ClearOutcome, CopyOutcome, StdoutClipboard, VerifyPlan,
    clear_if_unchanged, copy_address, manual_recipe_for, plan_verify, run_verify,
    write_verify_result,
};
use super::email_forwarding_playbook::{
    MicrosoftAccountArg, PlaybookOptions, ProviderArg, ViaArg, finish_setup_window,
    open_setup_window, plan_playbook, pre_setup_notice, run_playbook, setup_document,
};
use super::setup_browser::{
    AgentSetupBrowserOptions, ElectronSetupBrowser, SetupDisplay, SetupProfile,
};
use super::vault_unlock::resolve_vault_passphrase;
use crate::config::ConfigResult;
use crate::login::session::SessionStore;
use ah_credentials::forwarding_setup::PlaybookTarget;
use ah_credentials::forwarding_setup::{ManualRecipe, SetupCancel};
use ah_credentials::two_factor::VaultTwoFactorStore;

/// How often `receive` polls `take`.
pub const RECEIVE_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How long one request to the server may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// How requests authenticate: a user API key (`Authorization: ApiKey`) or the
/// `ah login` session JWT (`Authorization: Bearer`). Both are user sessions,
/// the only credentials the routes accept.
#[derive(Clone)]
pub enum ServerAuth {
    /// A user API key of a `[servers.<name>]` catalog entry.
    ApiKey(String),
    /// The session token `ah login` stored for the server.
    Bearer(String),
}

impl std::fmt::Debug for ServerAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ApiKey(_) => "ApiKey(<redacted>)",
            Self::Bearer(_) => "Bearer(<redacted>)",
        })
    }
}

/// Why a login-mailbox request failed. The text never carries an address, a
/// link or a code.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LoginMailboxClientError {
    /// The server refused the request with a problem document.
    #[error("{detail} ({status} {code})")]
    Problem {
        /// The HTTP status.
        status: u16,
        /// The problem code (the last segment of the problem `type`).
        code: String,
        /// The problem's detail (secret-free by the server's contract).
        detail: String,
    },
    /// The request did not reach the server, or its answer was not the
    /// route's document.
    #[error("{0}")]
    Transport(String),
}

impl LoginMailboxClientError {
    /// The HTTP status of a refusal.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Problem { status, .. } => Some(*status),
            Self::Transport(_) => None,
        }
    }
}

type ClientResult<T> = std::result::Result<T, LoginMailboxClientError>;

/// Whether a revoke removed a mailbox or found none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevokeOutcome {
    /// The mailbox existed and is revoked.
    Revoked,
    /// The server has no mailbox for the account (already revoked, or never
    /// set up).
    NotFound,
}

/// A typed client of `/api/v1/login-mailboxes` (module documentation).
#[derive(Debug, Clone)]
pub struct LoginMailboxClient {
    base: Url,
    auth: ServerAuth,
    http: reqwest::Client,
}

impl LoginMailboxClient {
    /// A client of the server at `base_url`.
    pub fn new(base_url: &str, auth: ServerAuth) -> Result<Self> {
        let mut base =
            Url::parse(base_url).with_context(|| format!("invalid server URL {base_url:?}"))?;
        if !matches!(base.scheme(), "http" | "https") {
            bail!("server URL {base_url:?} must be http(s)");
        }
        // Join relative to the server root even when the URL has a path.
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        let http = ah_rest_client::trust::client_builder(base.as_str())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("build the HTTP client")?;
        Ok(Self { base, auth, http })
    }

    /// The server's base URL.
    pub fn base_url(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    /// `api/v1/login-mailboxes[/segments…]`, with every segment escaped.
    fn url(&self, segments: &[&str]) -> ClientResult<Url> {
        let mut url = self
            .base
            .join("api/v1/login-mailboxes")
            .map_err(|error| LoginMailboxClientError::Transport(error.to_string()))?;
        url.path_segments_mut()
            .map_err(|()| {
                LoginMailboxClientError::Transport("the server URL cannot carry a path".into())
            })?
            .extend(segments);
        Ok(url)
    }

    async fn send(
        &self,
        method: Method,
        segments: &[&str],
        body: Option<serde_json::Value>,
    ) -> ClientResult<reqwest::Response> {
        self.send_with_query(method, segments, &[], body).await
    }

    async fn send_with_query(
        &self,
        method: Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
    ) -> ClientResult<reqwest::Response> {
        let mut url = self.url(segments)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self.http.request(method, url);
        request = match &self.auth {
            ServerAuth::ApiKey(key) => request.header("Authorization", format!("ApiKey {key}")),
            ServerAuth::Bearer(token) => request.bearer_auth(token),
        };
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|error| {
            // Without the URL: it is only the account and the nonce, but the
            // message stays the same shape as every other failure.
            LoginMailboxClientError::Transport(format!(
                "the server at {} is unreachable: {}",
                self.base_url(),
                error.without_url()
            ))
        })?;
        if response.status().is_success() {
            Ok(response)
        } else {
            Err(problem_of(response).await)
        }
    }

    async fn json<T: DeserializeOwned>(response: reqwest::Response) -> ClientResult<T> {
        response.json::<T>().await.map_err(|_| {
            LoginMailboxClientError::Transport(
                "the server's answer is not the route's document".into(),
            )
        })
    }

    /// Set up the login mailbox of `account`; the answer carries the address.
    pub async fn create(
        &self,
        account: &str,
        slug: Option<&str>,
    ) -> ClientResult<LoginMailboxAddressResponse> {
        self.create_in_state(account, slug, None).await
    }

    /// [`Self::create`] in `channel_state` (`pending-verification` for a
    /// Tier-2 setup; the server's `active` when `None`).
    pub async fn create_in_state(
        &self,
        account: &str,
        slug: Option<&str>,
        channel_state: Option<&str>,
    ) -> ClientResult<LoginMailboxAddressResponse> {
        let body = serde_json::to_value(CreateLoginMailboxRequest {
            account: account.to_string(),
            slug: slug.map(str::to_string),
            channel_state: channel_state.map(str::to_string),
        })
        .map_err(|error| LoginMailboxClientError::Transport(error.to_string()))?;
        Self::json(self.send(Method::POST, &[], Some(body)).await?).await
    }

    /// The caller's mailboxes, metadata only.
    pub async fn list(&self) -> ClientResult<Vec<LoginMailboxView>> {
        Self::json(self.send(Method::GET, &[], None).await?).await
    }

    /// One mailbox, metadata only.
    pub async fn get(&self, account: &str) -> ClientResult<LoginMailboxView> {
        Self::json(self.send(Method::GET, &[account], None).await?).await
    }

    /// Rotate the mailbox's address; the answer carries the new address.
    pub async fn rotate(&self, account: &str) -> ClientResult<LoginMailboxAddressResponse> {
        Self::json(self.send(Method::POST, &[account, "rotate"], None).await?).await
    }

    /// Revoke the mailbox. A `404` is [`RevokeOutcome::NotFound`], not an
    /// error: it is already revoked.
    pub async fn revoke(&self, account: &str) -> ClientResult<RevokeOutcome> {
        match self.send(Method::DELETE, &[account], None).await {
            Ok(_) => Ok(RevokeOutcome::Revoked),
            Err(LoginMailboxClientError::Problem {
                status: 404, code, ..
            }) if code == ah_rest_api_contract::login_mailbox_problem::NOT_FOUND => {
                Ok(RevokeOutcome::NotFound)
            }
            Err(error) => Err(error),
        }
    }

    /// Open a pending login with a sender profile.
    pub async fn open(
        &self,
        account: &str,
        profile: &str,
        ttl_seconds: Option<u64>,
    ) -> ClientResult<OpenPendingLoginResponse> {
        self.open_request(
            account,
            &OpenPendingLoginRequest {
                profile: profile.to_string(),
                ttl_seconds,
                purpose: None,
                confirmation_sender_domain: None,
            },
        )
        .await
    }

    /// Open a pending login described by `request` (a Tier-2 probe or a
    /// setup-scoped forwarding confirmation).
    pub async fn open_request(
        &self,
        account: &str,
        request: &OpenPendingLoginRequest,
    ) -> ClientResult<OpenPendingLoginResponse> {
        let body = serde_json::to_value(request)
            .map_err(|error| LoginMailboxClientError::Transport(error.to_string()))?;
        Self::json(self.send(Method::POST, &[account, "pending-logins"], Some(body)).await?).await
    }

    /// The mailbox's arrival record since `since` (metadata only).
    pub async fn arrivals(
        &self,
        account: &str,
        since: chrono::DateTime<chrono::Utc>,
    ) -> ClientResult<Vec<LoginMailboxArrival>> {
        let since = since.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let response = self
            .send_with_query(
                Method::GET,
                &[account, "arrivals"],
                &[("since", &since)],
                None,
            )
            .await?;
        Self::json(response).await
    }

    /// Activate a `pending-verification` mailbox with the gate's record.
    pub async fn activate(
        &self,
        account: &str,
        record: &ActivateLoginMailboxRequest,
    ) -> ClientResult<LoginMailboxView> {
        let body = serde_json::to_value(record)
            .map_err(|error| LoginMailboxClientError::Transport(error.to_string()))?;
        Self::json(self.send(Method::POST, &[account, "activate"], Some(body)).await?).await
    }

    /// Take the login's link or code: `None` while nothing is held (`204`).
    pub async fn take(
        &self,
        account: &str,
        nonce: Uuid,
    ) -> ClientResult<Option<TakePendingLoginResponse>> {
        let nonce = nonce.to_string();
        let response = self
            .send(
                Method::POST,
                &[account, "pending-logins", &nonce, "take"],
                None,
            )
            .await?;
        if response.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        Self::json(response).await.map(Some)
    }

    /// Close the login: `false` when it was no longer open (`410`).
    pub async fn close(&self, account: &str, nonce: Uuid) -> ClientResult<bool> {
        let nonce = nonce.to_string();
        match self.send(Method::DELETE, &[account, "pending-logins", &nonce], None).await {
            Ok(_) => Ok(true),
            Err(LoginMailboxClientError::Problem { status: 410, .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// The refusal a non-success answer carries. Only the problem document's
/// code and detail are kept; a body that is not one is not echoed.
async fn problem_of(response: reqwest::Response) -> LoginMailboxClientError {
    let status = response.status();
    let problem = response.json::<ProblemDetails>().await.ok();
    let (code, detail) = match problem {
        Some(problem) => (
            problem.problem_type.rsplit('/').next().unwrap_or_default().to_string(),
            problem.detail,
        ),
        None => (
            String::new(),
            status.canonical_reason().unwrap_or("request refused").to_string(),
        ),
    };
    LoginMailboxClientError::Problem {
        status: status.as_u16(),
        code,
        detail,
    }
}

// ---------------------------------------------------------------------------
// LoginMailChannel
// ---------------------------------------------------------------------------

/// The production [`LoginMailChannel`]: one account's login mailbox on one
/// server, over [`LoginMailboxClient`].
#[derive(Debug, Clone)]
pub struct RestLoginMailChannel {
    client: LoginMailboxClient,
    account: String,
}

impl RestLoginMailChannel {
    /// The channel of `account`'s mailbox on the server `client` talks to.
    pub fn new(client: LoginMailboxClient, account: impl Into<String>) -> Self {
        Self {
            client,
            account: account.into(),
        }
    }
}

fn channel_error(error: LoginMailboxClientError) -> LoginMailChannelError {
    match error {
        LoginMailboxClientError::Problem {
            status: 410, code, ..
        } => LoginMailChannelError::Gone { reason: code },
        LoginMailboxClientError::Problem { status: 404, .. } => LoginMailChannelError::NoMailbox,
        LoginMailboxClientError::Problem {
            status: 400 | 409,
            detail,
            ..
        } => LoginMailChannelError::Rejected(detail),
        other => LoginMailChannelError::Unavailable(other.to_string()),
    }
}

#[async_trait]
impl LoginMailChannel for RestLoginMailChannel {
    async fn open(
        &self,
        profile: &str,
        ttl: Option<Duration>,
    ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
        let opened = self
            .client
            .open(&self.account, profile, ttl.map(|ttl| ttl.as_secs()))
            .await
            .map_err(channel_error)?;
        Ok(PendingLogin {
            nonce: opened.nonce,
            profile: opened.profile,
            sender_domains: opened.sender_domains,
            expires_at: opened.expires_at,
        })
    }

    async fn take(
        &self,
        nonce: Uuid,
    ) -> std::result::Result<Option<ResolvedLink>, LoginMailChannelError> {
        let taken = self.client.take(&self.account, nonce).await.map_err(channel_error)?;
        Ok(taken.map(|taken| ResolvedLink {
            nonce: taken.nonce,
            url: taken.link,
            code: taken.code,
            sender_domain: taken.sender_domain,
        }))
    }

    async fn close(&self, nonce: Uuid) -> std::result::Result<bool, LoginMailChannelError> {
        self.client.close(&self.account, nonce).await.map_err(channel_error)
    }

    async fn open_with(
        &self,
        request: &OpenRequest<'_>,
    ) -> std::result::Result<PendingLogin, LoginMailChannelError> {
        let opened = self
            .client
            .open_request(
                &self.account,
                &OpenPendingLoginRequest {
                    profile: request.profile.to_string(),
                    ttl_seconds: request.ttl.map(|ttl| ttl.as_secs()),
                    purpose: Some(request.purpose.as_str().to_string()),
                    confirmation_sender_domain: request
                        .confirmation_sender_domain
                        .map(str::to_string),
                },
            )
            .await
            .map_err(channel_error)?;
        Ok(PendingLogin {
            nonce: opened.nonce,
            profile: opened.profile,
            sender_domains: opened.sender_domains,
            expires_at: opened.expires_at,
        })
    }

    async fn arrivals(
        &self,
        since: chrono::DateTime<chrono::Utc>,
    ) -> std::result::Result<Vec<MailArrival>, LoginMailChannelError> {
        let arrivals = self.client.arrivals(&self.account, since).await.map_err(channel_error)?;
        Ok(arrivals
            .into_iter()
            .map(|a| MailArrival {
                arrived_at: a.arrived_at,
                sender_domain: a.sender_domain,
                authenticated: a.authenticated,
                outcome: a.outcome,
            })
            .collect())
    }

    async fn activate(
        &self,
        record: &VerificationRecord,
    ) -> std::result::Result<ChannelState, LoginMailChannelError> {
        let request = ActivateLoginMailboxRequest {
            mode: record.mode.clone(),
            sender_profiles: record.sender_profiles.clone(),
            confirmation_sender_domain: record.confirmation_sender_domain.clone(),
            rule_digest: record.rule_digest.clone(),
            operator_confirmed: record.operator_confirmed,
            positive_probe: ah_rest_api_contract::PositiveProbeRecord {
                nonce: record.positive_probe.nonce,
                outcome: record.positive_probe.outcome.clone(),
                opened_at: record.positive_probe.opened_at,
                completed_at: record.positive_probe.completed_at,
            },
            negative_probe: ah_rest_api_contract::NegativeProbeRecord {
                check_nonce: record.negative_probe.check_nonce.clone(),
                sent_by: record.negative_probe.sent_by.clone(),
                sent_at: record.negative_probe.sent_at,
                confirmed_at: record.negative_probe.confirmed_at,
                window_ended_at: record.negative_probe.window_ended_at,
                outcome: record.negative_probe.outcome.clone(),
            },
            started_at: record.started_at,
            completed_at: record.completed_at,
        };
        let view = self.client.activate(&self.account, &request).await.map_err(channel_error)?;
        Ok(match view.channel_state.as_str() {
            "active" => ChannelState::Active,
            _ => ChannelState::PendingVerification,
        })
    }
}

// ---------------------------------------------------------------------------
// Server resolution
// ---------------------------------------------------------------------------

/// Resolve `--server` (a `[servers.<name>]` entry, a URL, or the platform
/// session's server) and its user credential, exactly as `ah credentials
/// sync` does: a catalog entry's API key, else the session `ah login` stored.
pub fn resolve_client(
    server: Option<&str>,
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
) -> Result<LoginMailboxClient> {
    let (url, api_key) = crate::credentials::sync::resolve_sync_target(server, config)?;
    let auth = match api_key {
        Some(key) => ServerAuth::ApiKey(key),
        None => {
            let credentials_dir = credentials_config
                .storage_dir()
                .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
            let store = SessionStore::load(&SessionStore::path_in(&credentials_dir))?;
            let entry = store.get(&url).ok_or_else(|| {
                anyhow!(
                    "no session for {url}; run `ah login --server {url}` first, or register the \
                     server with `ah servers add <name> <url> --api-key <key>`"
                )
            })?;
            ServerAuth::Bearer(entry.access_token.clone())
        }
    };
    LoginMailboxClient::new(&url, auth)
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

/// How `setup` configures the forwarding rule. `manual` and `playbook` are
/// implemented; `auto` and `agent-interactive` are CM5's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ForwardingSetupMode {
    /// Print the address and the filter; the owner creates the rule.
    Manual,
    /// Pick a playbook, else interactive automation (CM5, not implemented).
    Auto,
    /// A shipped deterministic playbook (`--provider`; see
    /// [`super::email_forwarding_playbook`]).
    Playbook,
    /// The Tier-2 interactive setup agent on a web-mail without a playbook
    /// (`--webmail-url`; [`super::email_forwarding_agent`]).
    AgentInteractive,
    /// The opt-in IMAP-read fallback: Agent Harbor reads the login mail over
    /// IMAP with an app password (not least privilege;
    /// [`super::email_forwarding_imap`]).
    ImapRead,
}

/// The `setup --mode agent-interactive` options
/// (`specs/Email-Login-Link-Forwarding.md` § 5, "Tier-2 CLI").
#[derive(Debug, Clone, clap::Args)]
pub struct AgentSetupArgs {
    /// `--mode agent-interactive`: the web-mail settings page the setup
    /// agent starts on (https).
    #[arg(long)]
    pub webmail_url: Option<String>,
    /// `--mode agent-interactive`: another origin the agent may act on
    /// (a separate settings host; repeatable).
    #[arg(long = "extra-origin")]
    pub extra_origins: Vec<String>,
    /// `--mode agent-interactive`: the domain the web-mail's
    /// forwarding confirmation comes from (default: the web-mail's
    /// registrable domain). Refused when it overlaps a login sender domain.
    #[arg(long)]
    pub confirmation_sender_domain: Option<String>,
    /// `--mode agent-interactive`: the account's own address, which the
    /// negative delivery check mail is sent to.
    #[arg(long)]
    pub account_email: Option<String>,
    /// `--mode agent-interactive`: the model the setup agent uses (the
    /// deployment's default when omitted).
    #[arg(long)]
    pub llm_model: Option<String>,
    /// `--mode agent-interactive`: the tool-call budget (10-200; default 80).
    #[arg(long)]
    pub agent_max_steps: Option<u32>,
    /// `--mode agent-interactive`: which actions you approve.
    #[arg(long, value_enum, default_value_t = ApproveArg::Commits)]
    pub approve: ApproveArg,
    /// `--mode agent-interactive`: who requests the delivery probe's
    /// sign-in mail.
    #[arg(long, value_enum, default_value_t = ProbeTriggerArg::Operator)]
    pub probe_trigger: ProbeTriggerArg,
    /// `--mode agent-interactive`: how long the delivery probe waits
    /// (60-900 seconds; default 600).
    #[arg(long)]
    pub probe_timeout_seconds: Option<u64>,
    /// `--mode agent-interactive`: how long the negative check watches the
    /// login mailbox (30-1800 seconds; default 300).
    #[arg(long)]
    pub negative_window_seconds: Option<u64>,
    /// `--mode agent-interactive`: where the agent acts (web-mail only).
    #[arg(long, value_enum, default_value_t = SurfaceArg::Browser)]
    pub surface: SurfaceArg,
    /// `--mode agent-interactive`: allow the web-mail's page content (the
    /// login address and codes removed) to be sent to the model without
    /// asking at the terminal.
    #[arg(long)]
    pub allow_page_content_to_model: bool,
}

/// The `setup --mode imap-read` options
/// (`specs/Email-Login-Link-Forwarding.md` § 6, "Opt-in IMAP read").
#[derive(Debug, Clone, clap::Args)]
pub struct ImapSetupArgs {
    /// `--mode imap-read` (required): accept that the app password can read
    /// the whole mailbox (it is not least privilege).
    #[arg(long)]
    pub accept_whole_mailbox_read: bool,
    /// `--mode imap-read`: the IMAP server.
    #[arg(long)]
    pub imap_host: Option<String>,
    /// `--mode imap-read`: its port (default 993; 143 with `--imap-tls none`).
    #[arg(long)]
    pub imap_port: Option<u16>,
    /// `--mode imap-read`: the IMAP login user.
    #[arg(long)]
    pub imap_user: Option<String>,
    /// `--mode imap-read`: a file holding the app password (never an
    /// argument; never echoed).
    #[arg(long)]
    pub imap_password_file: Option<std::path::PathBuf>,
    /// `--mode imap-read`: a folder searched besides INBOX (at most two, for
    /// example a spam folder).
    #[arg(long = "imap-folder")]
    pub imap_folders: Vec<String>,
    /// `--mode imap-read`: implicit TLS (the default), or `none` for a
    /// loopback server only.
    #[arg(long, value_enum, default_value_t = ImapTlsArg::Implicit)]
    pub imap_tls: ImapTlsArg,
    /// `--mode imap-read`: the vault passphrase the app password is sealed
    /// under (flag → AH_VAULT_PASSPHRASE → prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
}

/// `ah credentials email-forwarding …`.
// `Setup`'s `PathBuf` options make it large enough on Windows (wider
// `PathBuf`s) for clippy's `large_enum_variant` to fail `-D warnings` there
// only; the value is parsed once per invocation.
#[cfg_attr(windows, allow(clippy::large_enum_variant))]
#[derive(Debug, Clone, Subcommand)]
pub enum EmailForwardingCommands {
    /// Set up the login mailbox of a local account on a server and print its
    /// forwarding address once.
    Setup {
        /// Account name (must exist in the local credential registry).
        account: String,
        /// How the forwarding rule is configured: `manual` or `playbook`.
        #[arg(long, value_enum)]
        mode: ForwardingSetupMode,
        /// The mail provider whose shipped playbook configures the rule
        /// (`--mode playbook`).
        #[arg(long, value_enum)]
        provider: Option<ProviderArg>,
        /// The provider's settings UI in a visible browser window (the default;
        /// there is no hidden mode), or its API.
        #[arg(long, value_enum, default_value_t = ViaArg::Browser)]
        via: ViaArg,
        /// A sender profile whose domains the rule forwards (repeatable;
        /// default `claude`).
        #[arg(long = "sender-profile")]
        sender_profiles: Vec<String>,
        /// `--via browser`: drive the web-mail in this existing Agent Browser
        /// Profile and keep its session there (default: a throw-away profile,
        /// deleted when the setup window closes, which you sign in to).
        #[arg(long)]
        browser_profile: Option<String>,
        /// Consumer Gmail API path: a file holding an OAuth access token
        /// granted `gmail.settings.basic` (never echoed).
        #[arg(long)]
        gmail_access_token_file: Option<std::path::PathBuf>,
        /// Google Workspace API path: a service-account key file with
        /// domain-wide delegation.
        #[arg(long)]
        service_account_key: Option<std::path::PathBuf>,
        /// Google Workspace API path: the mailbox the service account acts as.
        #[arg(long)]
        workspace_user: Option<String>,
        /// `--provider outlook` (required): an Outlook.com personal account or
        /// a Microsoft 365 work or school account.
        #[arg(long, value_enum)]
        microsoft_account: Option<MicrosoftAccountArg>,
        /// Outlook API path: a file holding a Microsoft Graph access token
        /// granted MailboxSettings.ReadWrite (never echoed).
        #[arg(long)]
        graph_access_token_file: Option<std::path::PathBuf>,
        /// Outlook API path: sign in to Microsoft Graph with the device
        /// authorization grant instead of a token file.
        #[arg(long)]
        graph_device_code: bool,
        /// `--graph-device-code` (required): the application (client) id of
        /// your Entra app registration that allows public client flows.
        #[arg(long)]
        graph_client_id: Option<String>,
        /// `--provider proton` (required): accept that Proton turns off
        /// end-to-end encryption for mail to and from the forwarded address
        /// while it forwards outside Proton.
        #[arg(long)]
        proton_accept_e2ee_off: bool,
        /// How long to wait for you at a step-up prompt (30-3600 seconds).
        #[arg(long)]
        step_up_timeout_seconds: Option<u64>,
        /// The `--mode agent-interactive` options (boxed: they make the variant
        /// large).
        #[command(flatten)]
        agent: Box<AgentSetupArgs>,
        /// The `--mode imap-read` options (boxed, as the agent's).
        #[command(flatten)]
        imap: Box<ImapSetupArgs>,
        /// `--mode manual`: also put the address on the clipboard through the
        /// terminal (OSC 52; only when stdout is a terminal), cleared after 60
        /// seconds if unchanged.
        #[arg(long)]
        copy: bool,
        /// The user slug of the address (defaults to the account name).
        #[arg(long)]
        slug: Option<String>,
        /// Server (NAME from the `[servers.<name>]` catalog or a raw http(s)
        /// URL); defaults to the same resolution `ah login` uses.
        #[arg(long)]
        server: Option<String>,
    },
    /// Show login mailbox metadata (never the address).
    Status {
        /// One account; all of them when omitted.
        account: Option<String>,
        /// Server (NAME or URL); defaults to the account's recorded server.
        #[arg(long)]
        server: Option<String>,
    },
    /// Rotate a mailbox's address and print the new one once.
    Rotate {
        /// Account name.
        account: String,
        /// Server (NAME or URL); defaults to the account's recorded server.
        #[arg(long)]
        server: Option<String>,
    },
    /// Verify a forwarding rule you made (or fixed) by delivery: a sign-in
    /// mail must reach the login mailbox and a check mail from another
    /// sender must not; a pending-verification mailbox is then activated.
    /// With `--imap-read`, the IMAP read channel's positive probe.
    Verify {
        /// Account name.
        account: String,
        /// The account's own address, which the negative check mail is sent
        /// to.
        #[arg(long)]
        account_email: Option<String>,
        /// A sender profile the rule forwards (repeatable; default `claude`).
        #[arg(long = "sender-profile")]
        sender_profiles: Vec<String>,
        /// How long the delivery probe waits (60-900 seconds; default 600).
        #[arg(long)]
        probe_timeout_seconds: Option<u64>,
        /// How long the negative check watches the login mailbox (30-1800
        /// seconds; default 300).
        #[arg(long)]
        negative_window_seconds: Option<u64>,
        /// Verify the IMAP read channel (`setup --mode imap-read`) instead
        /// of the login mailbox.
        #[arg(long)]
        imap_read: bool,
        /// `--imap-read`: the vault passphrase (flag → AH_VAULT_PASSPHRASE →
        /// prompt).
        #[arg(long)]
        vault_passphrase: Option<String>,
        /// Server (NAME or URL); defaults to the account's recorded server.
        #[arg(long)]
        server: Option<String>,
    },
    /// Revoke a mailbox: its address stops routing. Also deletes the IMAP
    /// read factor of `--mode imap-read`.
    Revoke {
        /// Account name.
        account: String,
        /// Server (NAME or URL); defaults to the account's recorded server.
        #[arg(long)]
        server: Option<String>,
    },
    /// Open a pending login and wait for its forwarded mail.
    Receive {
        /// Account name.
        account: String,
        /// The sender profile (`claude`, `openai`, `cursor`,
        /// `google-forwarding-confirmation`, `yahoo-forwarding-confirmation`,
        /// `proton-forwarding-confirmation`, or one the server defines).
        #[arg(long)]
        profile: String,
        /// How long to wait (default: the pending login's window).
        #[arg(long)]
        timeout_seconds: Option<u64>,
        /// Print the link or code (to stdout only).
        #[arg(long)]
        reveal: bool,
        /// Server (NAME or URL); defaults to the account's recorded server.
        #[arg(long)]
        server: Option<String>,
    },
    /// Sign the account's Claude browser profile in through its email
    /// channel: request Claude's sign-in mail, take it from the login
    /// mailbox (or the IMAP-read inbox) and complete the sign-in in a visible
    /// window over the profile (the live Claude email-login driver).
    Login {
        /// Account name (a Claude account in the local registry).
        account: String,
        /// The driver's options (boxed: they make the variant large).
        #[command(flatten)]
        args: Box<super::email_login::ClaudeLoginArgs>,
    },
    /// Find an account's Claude sign-in mail in Apple Mail (local and ssh
    /// mail hosts) through the reader a sign-in uses, without taking it:
    /// the link is wiped unread, never printed or opened, so no sign-in is
    /// spent. Request the mail first and pass the request's time.
    AppleMailCheck {
        /// The account's sign-in address (the mail's `To:`).
        #[arg(long)]
        account_email: String,
        /// Mail hosts: `local` (this host) and ssh hosts (default: `local`).
        #[arg(
            long = "mail-host",
            value_name = "HOST",
            env = "AH_APPLE_MAIL_HOSTS",
            value_delimiter = ','
        )]
        mail_hosts: Vec<String>,
        /// When the sign-in mail was requested (RFC 3339); mail received
        /// before it (less 60 s of clock skew) is not considered. Default:
        /// 10 minutes ago. At most 24 hours ago.
        #[arg(long)]
        since: Option<String>,
        /// How long to wait for the mail (1-900 seconds; default 120).
        #[arg(long, default_value_t = 120)]
        wait_seconds: u64,
    },
}

/// Set up `local`'s login mailbox on `client`'s server and record the server
/// (not secret) on the account so `remove` revokes there. Shared by `setup`
/// and the email-channel enrollment ([`LoginMailboxEnrollment`]).
async fn create_and_record(
    client: &LoginMailboxClient,
    registry: &AccountRegistry,
    local: &ah_credentials::Account,
    slug: Option<&str>,
) -> Result<LoginMailboxAddressResponse> {
    let created = client
        .create(&local.name, slug)
        .await
        .map_err(anyhow::Error::new)
        .with_context(|| format!("set up the login mailbox on {}", client.base_url()))?;
    registry
        .set_login_mailbox_server(
            &local.name,
            &local.agent,
            Some(client.base_url().to_string()),
        )
        .await?;
    registry.save().await?;
    Ok(created)
}

/// The email-channel driver of hard-credential enrollment
/// (Credential-Automation M17, `specs/Hard-Credential-Enrollment-and-Transfer.md`
/// § 1.5): an intent with `enroll: [email_channel]` registers the account's
/// login mailbox exactly as `ah credentials email-forwarding setup --mode
/// manual` does — the same server route, the same recorded server — and
/// hands the minted address back once, for the forwarding rule.
#[derive(Debug, Clone)]
pub struct LoginMailboxEnrollment {
    client: LoginMailboxClient,
    credentials_config: CredentialsConfig,
    slug: Option<String>,
}

impl LoginMailboxEnrollment {
    /// Register mailboxes through `client` for accounts of the local registry
    /// under `credentials_config`, with the server's default slug.
    pub fn new(client: LoginMailboxClient, credentials_config: CredentialsConfig) -> Self {
        Self {
            client,
            credentials_config,
            slug: None,
        }
    }

    /// Use `slug` in the minted address instead of the account-derived one.
    pub fn with_slug(mut self, slug: impl Into<String>) -> Self {
        self.slug = Some(slug.into());
        self
    }
}

#[async_trait]
impl ah_credentials::LoginMailboxRegistrar for LoginMailboxEnrollment {
    async fn register(
        &self,
        account: &str,
    ) -> ah_credentials::Result<ah_credentials::RegisteredLoginMailbox> {
        let registered = async {
            let (registry, local) = local_account(&self.credentials_config, account).await?;
            create_and_record(&self.client, &registry, &local, self.slug.as_deref()).await
        }
        .await
        // The chain names the route's problem code and detail, never the
        // address.
        .map_err(|error| ah_credentials::Error::LoginFlow(format!("{error:#}")))?;
        Ok(ah_credentials::RegisteredLoginMailbox {
            address: zeroize::Zeroizing::new(registered.address),
            server: self.client.base_url().to_string(),
        })
    }
}

/// The local account's name and its recorded login-mailbox server.
async fn local_account(
    credentials_config: &CredentialsConfig,
    identifier: &str,
) -> Result<(AccountRegistry, ah_credentials::Account)> {
    let registry = AccountRegistry::new(credentials_config.clone());
    registry.load().await?;
    let account = registry.find_account(identifier).await.ok_or_else(|| {
        anyhow!("Account '{identifier}' not found in the local credential registry")
    })?;
    Ok((registry, account))
}

/// The `--server` flag, else the server the account's mailbox was set up on.
async fn server_for(
    credentials_config: &CredentialsConfig,
    account: &str,
    server: Option<String>,
) -> Option<String> {
    if server.is_some() {
        return server;
    }
    let registry = AccountRegistry::new(credentials_config.clone());
    registry.load().await.ok()?;
    registry
        .find_account(account)
        .await
        .and_then(|account| account.login_mailbox_server)
}

/// The address fields of the JSON document `setup` and `rotate` print.
fn address_value(response: &LoginMailboxAddressResponse, action: &str) -> serde_json::Value {
    json!({
        "action": action,
        "account": response.account,
        "slug": response.slug,
        "address": response.address,
        "registeredAt": response.registered_at,
    })
}

/// Print the address once, alone on its line, and (`--mode manual`) the
/// provider's recipe after it; with `json` one document whose `filter` is
/// the recipe.
fn print_address(
    response: &LoginMailboxAddressResponse,
    action: &str,
    json: bool,
    recipe: Option<&ManualRecipe>,
) -> Result<()> {
    if json {
        let mut value = address_value(response, action);
        if let Some(recipe) = recipe {
            value["filter"] = serde_json::to_value(recipe)?;
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    println!("Login mailbox for account '{}' {action}.", response.account);
    println!("Forwarding address (shown once; the server keeps only its hash):");
    println!("  {}", response.address);
    match recipe {
        Some(recipe) => {
            print!("{}", recipe.render());
            println!(
                "Then check the rule by delivery: `ah credentials email-forwarding verify {}`. \
                 An address that is lost is rotated: `ah credentials email-forwarding rotate {}`.",
                response.account, response.account
            );
        }
        None => println!(
            "Create a filter in your mail provider that forwards only the provider's login mail \
             to it, for example `from:mail.anthropic.com` for Claude. An address that is lost is \
             rotated: `ah credentials email-forwarding rotate {}`.",
            response.account
        ),
    }
    Ok(())
}

/// `--copy`: the address on the clipboard through OSC 52 when stdout is a
/// terminal, then (at a terminal) wait up to [`CLIPBOARD_CLEAR_AFTER`] —
/// Enter ends the wait early — and clear it if it is unchanged. The address
/// goes to stdout only; notes go to stderr.
async fn copy_to_clipboard(address: &str, json: bool) {
    let mut terminal = StdoutClipboard;
    match copy_address(&mut terminal, address) {
        CopyOutcome::NotATerminal => {
            eprintln!("--copy: stdout is not a terminal, so nothing was copied.");
        }
        CopyOutcome::Copied => {
            if !json {
                eprintln!(
                    "Copied the address to the clipboard (OSC 52; the terminal must allow it). \
                     It is cleared in {} seconds; press Enter to clear it now.",
                    CLIPBOARD_CLEAR_AFTER.as_secs()
                );
            }
            // A detached thread, not the blocking pool: the runtime's
            // shutdown would wait for a read nobody answers.
            let (entered, enter) = tokio::sync::oneshot::channel::<()>();
            std::thread::spawn(move || {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                let _ = entered.send(());
            });
            tokio::select! {
                _ = tokio::time::sleep(CLIPBOARD_CLEAR_AFTER) => {}
                _ = enter => {}
            }
            let address = zeroize::Zeroizing::new(address.to_string());
            let outcome = tokio::task::spawn_blocking(move || {
                clear_if_unchanged(&mut StdoutClipboard, &address)
            })
            .await
            .unwrap_or(ClearOutcome::ClearedUnread);
            if outcome == ClearOutcome::Changed {
                eprintln!("The clipboard changed since; it was left as it is.");
            } else {
                eprintln!("Cleared the clipboard.");
            }
        }
    }
}

fn print_views(views: &[LoginMailboxView], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&views)?);
        return Ok(());
    }
    if views.is_empty() {
        println!("No login mailboxes.");
    }
    for view in views {
        println!("{}", view.account);
        println!("  slug: {}", view.slug.as_deref().unwrap_or("-"));
        println!("  registered: {}", view.registered_at.to_rfc3339());
        if let Some(rotated) = view.rotated_at {
            println!("  rotated: {}", rotated.to_rfc3339());
        }
        match &view.pending_login {
            Some(login) => println!(
                "  pending login: {} (profile {}, expires {})",
                login.nonce,
                login.profile.as_deref().unwrap_or("-"),
                login.expires_at.to_rfc3339()
            ),
            None => println!("  pending login: none"),
        }
    }
    Ok(())
}

/// Run `ah credentials email-forwarding …`.
pub async fn run_email_forwarding(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    command: EmailForwardingCommands,
    json: bool,
) -> Result<()> {
    match command {
        EmailForwardingCommands::Setup {
            account,
            mode,
            provider,
            via,
            sender_profiles,
            browser_profile,
            gmail_access_token_file,
            service_account_key,
            workspace_user,
            microsoft_account,
            graph_access_token_file,
            graph_device_code,
            graph_client_id,
            proton_accept_e2ee_off,
            step_up_timeout_seconds,
            agent,
            imap,
            copy,
            slug,
            server,
        } => {
            let ImapSetupArgs {
                accept_whole_mailbox_read,
                imap_host,
                imap_port,
                imap_user,
                imap_password_file,
                imap_folders,
                imap_tls,
                vault_passphrase,
            } = *imap;
            let imap_options = ImapReadOptions {
                accept_whole_mailbox_read,
                host: imap_host,
                port: imap_port,
                user: imap_user,
                password_file: imap_password_file,
                folders: imap_folders,
                tls: imap_tls,
                sender_profiles: sender_profiles.clone(),
            };
            if copy && mode != ForwardingSetupMode::Manual {
                bail!("--copy needs --mode manual");
            }
            if mode == ForwardingSetupMode::ImapRead {
                let playbook_only = provider.is_some()
                    || via != ViaArg::Browser
                    || browser_profile.is_some()
                    || gmail_access_token_file.is_some()
                    || service_account_key.is_some()
                    || workspace_user.is_some()
                    || microsoft_account.is_some()
                    || graph_access_token_file.is_some()
                    || graph_device_code
                    || graph_client_id.is_some()
                    || proton_accept_e2ee_off
                    || step_up_timeout_seconds.is_some()
                    || agent.webmail_url.is_some()
                    || slug.is_some()
                    // IMAP read talks to the mail provider only; no
                    // login mailbox, so no Agent Harbor server.
                    || server.is_some();
                if playbook_only {
                    bail!(
                        "--mode imap-read takes only --accept-whole-mailbox-read, the --imap-* \
                         options, --sender-profile and --vault-passphrase"
                    );
                }
                return run_imap_read_command(
                    credentials_config,
                    &account,
                    &imap_options,
                    vault_passphrase,
                    json,
                )
                .await;
            }
            if imap_options.any() || vault_passphrase.is_some() {
                bail!("--accept-whole-mailbox-read and the --imap-* options need --mode imap-read");
            }
            let AgentSetupArgs {
                webmail_url,
                extra_origins,
                confirmation_sender_domain,
                account_email,
                llm_model,
                agent_max_steps,
                approve,
                probe_trigger,
                probe_timeout_seconds,
                negative_window_seconds,
                surface,
                allow_page_content_to_model,
            } = *agent;
            let agent_options = AgentInteractiveOptions {
                webmail_url,
                extra_origins,
                confirmation_sender_domain,
                account_email,
                sender_profiles: sender_profiles.clone(),
                llm_model,
                agent_max_steps,
                approve,
                probe_trigger,
                probe_timeout_seconds,
                negative_window_seconds,
                step_up_timeout_seconds,
                surface,
                allow_page_content_to_model,
            };
            let agent_flags = agent_options.webmail_url.is_some()
                || !agent_options.extra_origins.is_empty()
                || agent_options.confirmation_sender_domain.is_some()
                || agent_options.account_email.is_some()
                || agent_options.llm_model.is_some()
                || agent_options.agent_max_steps.is_some()
                || agent_options.approve != ApproveArg::Commits
                || agent_options.probe_trigger != ProbeTriggerArg::Operator
                || agent_options.probe_timeout_seconds.is_some()
                || agent_options.negative_window_seconds.is_some()
                || agent_options.surface != SurfaceArg::Browser
                || agent_options.allow_page_content_to_model;
            if mode == ForwardingSetupMode::AgentInteractive {
                if provider.is_some() || via != ViaArg::Browser || proton_accept_e2ee_off {
                    bail!("--provider, --via and the playbook options need --mode playbook");
                }
                return run_agent_interactive_command(
                    config,
                    credentials_config,
                    &account,
                    &agent_options,
                    browser_profile,
                    slug.as_deref(),
                    server.as_deref(),
                    json,
                )
                .await;
            }
            if agent_flags {
                bail!(
                    "--webmail-url and the other setup-agent options need --mode agent-interactive"
                );
            }
            let options = PlaybookOptions {
                provider,
                via,
                sender_profiles,
                browser_profile,
                gmail_access_token_file,
                service_account_key,
                workspace_user,
                microsoft_account,
                graph_access_token_file,
                graph_device_code,
                graph_client_id,
                proton_accept_e2ee_off,
                step_up_timeout_seconds,
            };
            // Validate everything before the mailbox exists, so a request
            // that cannot run leaves nothing behind.
            // `--mode manual` takes `--provider` and `--sender-profile` (the
            // recipe's provider and domains, part T2C); the other playbook
            // options belong to `--mode playbook`.
            let recipe = match mode {
                ForwardingSetupMode::Manual => Some(manual_recipe_for(
                    options.provider,
                    &options.sender_profiles,
                )?),
                _ => None,
            };
            let plan = match mode {
                ForwardingSetupMode::Manual
                    if PlaybookOptions {
                        provider: None,
                        sender_profiles: Vec::new(),
                        ..options.clone()
                    }
                    .any() =>
                {
                    bail!("--via and the other playbook options need --mode playbook")
                }
                ForwardingSetupMode::Manual => None,
                ForwardingSetupMode::Playbook => Some(plan_playbook(&options)?),
                other => bail!(
                    "--mode {} is not implemented yet (CM5); use --mode manual, --mode playbook or \
                     --mode agent-interactive",
                    other.to_possible_value().map(|v| v.get_name().to_string()).unwrap_or_default()
                ),
            };
            // The consequence the operator accepted (Proton's encryption),
            // on stderr before the window opens or anything is created.
            if let Some(notice) = plan.as_ref().and_then(pre_setup_notice) {
                eprintln!("{notice}");
            }
            let (registry, local) = local_account(credentials_config, &account).await?;
            let client = resolve_client(server.as_deref(), config, credentials_config)?;
            // `--via browser`: the browser preflight and the visible setup
            // window, proven visible, before the mailbox exists (the window
            // needs no inbound address). Any refusal here leaves nothing.
            let browser = match &plan {
                Some(plan) => open_setup_window(plan).await?,
                None => None,
            };
            let created = match create_and_record(&client, &registry, &local, slug.as_deref()).await
            {
                Ok(created) => created,
                Err(error) => {
                    if let Some(browser) = browser {
                        let _ = browser.close().await;
                    }
                    return Err(error);
                }
            };
            let Some(plan) = plan else {
                let recipe = recipe.as_ref();
                print_address(&created, "set up", json, recipe)?;
                if copy {
                    copy_to_clipboard(&created.address, json).await;
                }
                return Ok(());
            };
            // `--mode playbook --json` prints ONE document, after the run:
            // the address fields with the playbook report nested.
            if !json {
                print_address(&created, "set up", false, None)?;
            }
            let outcome = {
                let mut stdout = std::io::stdout();
                run_playbook(
                    &plan,
                    &client,
                    &local.name,
                    &created.address,
                    browser.as_ref(),
                    json,
                    &mut stdout,
                )
                .await
            };
            if let Some(browser) = browser {
                finish_setup_window(browser, outcome.error.is_some(), plan.step_up_timeout, json)
                    .await;
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&setup_document(
                        address_value(&created, "set up"),
                        Some(outcome.value),
                    ))?
                );
            }
            outcome.error.map_or(Ok(()), Err)
        }
        EmailForwardingCommands::Status { account, server } => {
            let server = match &account {
                Some(account) => server_for(credentials_config, account, server).await,
                None => server,
            };
            let client = resolve_client(server.as_deref(), config, credentials_config)?;
            let views =
                match &account {
                    Some(account) => vec![client.get(account).await.with_context(|| {
                        format!("read the login mailbox on {}", client.base_url())
                    })?],
                    None => client.list().await.with_context(|| {
                        format!("list login mailboxes on {}", client.base_url())
                    })?,
                };
            print_views(&views, json)
        }
        EmailForwardingCommands::Rotate { account, server } => {
            let server = server_for(credentials_config, &account, server).await;
            let client = resolve_client(server.as_deref(), config, credentials_config)?;
            let rotated = client
                .rotate(&account)
                .await
                .with_context(|| format!("rotate the login mailbox on {}", client.base_url()))?;
            print_address(&rotated, "rotated", json, None)
        }
        EmailForwardingCommands::Verify {
            account,
            account_email,
            sender_profiles,
            probe_timeout_seconds,
            negative_window_seconds,
            imap_read,
            vault_passphrase,
            server,
        } => {
            let plan = plan_verify(
                &sender_profiles,
                account_email,
                probe_timeout_seconds,
                negative_window_seconds,
            )?;
            if !imap_read && vault_passphrase.is_some() {
                bail!("--vault-passphrase needs --imap-read");
            }
            // The operator confirms the rule and requests the probe mail.
            let operator = TerminalOperator::default();
            if !operator.is_interactive() {
                bail!(
                    "verify needs a terminal: you confirm the rule and request the sign-in mail \
                     the delivery check waits for"
                );
            }
            if imap_read {
                return run_imap_verify_command(
                    credentials_config,
                    &account,
                    &plan,
                    vault_passphrase,
                    &operator,
                    json,
                )
                .await;
            }
            let server = server_for(credentials_config, &account, server).await;
            let client = resolve_client(server.as_deref(), config, credentials_config)?;
            let outcome =
                run_verify(&plan, &client, &account, &operator, &SetupCancel::new()).await?;
            write_verify_result(&mut std::io::stdout().lock(), &outcome, &account, json)?;
            outcome.error.map_or(Ok(()), Err)
        }
        EmailForwardingCommands::Revoke { account, server } => {
            // The IMAP read factor first: it needs no server.
            let imap = revoke_imap_read(credentials_config, &account).await?;
            if imap == ImapRevoke::Deleted {
                eprintln!(
                    "Deleted the IMAP app password of account '{account}' from this machine. \
                     {IMAP_REVOKE_HINT}"
                );
            }
            let recorded = server_for(credentials_config, &account, server.clone()).await;
            if imap == ImapRevoke::Deleted && recorded.is_none() {
                // IMAP read only: no login mailbox was set up from here.
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "action": "revoked",
                            "account": account,
                            "existed": false,
                            "imapFactorDeleted": true,
                        }))?
                    );
                }
                return Ok(());
            }
            let server = recorded;
            let client = resolve_client(server.as_deref(), config, credentials_config)?;
            let outcome = client
                .revoke(&account)
                .await
                .with_context(|| format!("revoke the login mailbox on {}", client.base_url()))?;
            forget_recorded_server(credentials_config, &account).await;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "revoked",
                        "account": account,
                        "existed": outcome == RevokeOutcome::Revoked,
                        "imapFactorDeleted": imap == ImapRevoke::Deleted,
                    }))?
                );
            } else if outcome == RevokeOutcome::Revoked {
                println!("Revoked the login mailbox of account '{account}'.");
            } else {
                println!(
                    "Account '{account}' has no login mailbox on {}.",
                    client.base_url()
                );
            }
            Ok(())
        }
        EmailForwardingCommands::Receive {
            account,
            profile,
            timeout_seconds,
            reveal,
            server,
        } => {
            let server = server_for(credentials_config, &account, server).await;
            let client = resolve_client(server.as_deref(), config, credentials_config)?;
            receive(&client, &account, &profile, timeout_seconds, reveal, json).await
        }
        EmailForwardingCommands::Login { account, args } => {
            super::email_login::run_login_command(config, credentials_config, &account, *args, json)
                .await
        }
        EmailForwardingCommands::AppleMailCheck {
            account_email,
            mail_hosts,
            since,
            wait_seconds,
        } => {
            super::email_login::run_apple_mail_check(
                &account_email,
                &mail_hosts,
                since.as_deref(),
                wait_seconds,
                json,
            )
            .await
        }
    }
}

/// `setup --mode agent-interactive` (Tier 2; [`super::email_forwarding_agent`]):
/// validate, resolve the model, confirm the origins and the data egress at
/// the terminal, open the visible window, then create the mailbox and run the
/// agent and the gate. Every refusal comes before the mailbox exists.
#[allow(clippy::too_many_arguments)]
async fn run_agent_interactive_command(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &str,
    options: &AgentInteractiveOptions,
    browser_profile: Option<String>,
    slug: Option<&str>,
    server: Option<&str>,
    json: bool,
) -> Result<()> {
    let mut planned =
        plan_agent_interactive(options, false).map_err(|e| anyhow!("{e} ({})", e.code()))?;
    // The model: the deployment's LLM API proxy; without one nothing is
    // created.
    let policy = resolve_policy(
        &mut planned,
        &|name| std::env::var(name).ok(),
        config.config.llm_provider(),
    )
    .map_err(|e| anyhow!("{e} ({})", e.code()))?;
    let operator = TerminalOperator::default();
    let (registry, local) = local_account(credentials_config, account).await?;
    let client = resolve_client(server, config, credentials_config)?;
    let origins = planned.validated.origins.clone();
    let start_url = planned.validated.start_url.clone();
    let open_window = async move {
        if let Some(name) = &browser_profile {
            eprintln!(
                "{}",
                super::email_forwarding_playbook::browser_profile_warning(name)
            );
        }
        ElectronSetupBrowser::open_for_origins(AgentSetupBrowserOptions {
            settings_origins: origins,
            target: PlaybookTarget::Production,
            start_url,
            profile: browser_profile.map_or(SetupProfile::Throwaway, SetupProfile::Managed),
            display: SetupDisplay::Operator,
        })
        .await
        .context("open the setup window")
    };
    let (outcome, browser) = run_agent_session(
        &planned,
        &policy,
        &operator,
        open_window,
        &client,
        &local.name,
        slug,
        PlaybookTarget::Production,
    )
    .await?;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = browser.close().await;
            return Err(error);
        }
    };
    registry
        .set_login_mailbox_server(
            &local.name,
            &local.agent,
            Some(client.base_url().to_string()),
        )
        .await?;
    registry.save().await?;
    finish_setup_window(
        browser,
        outcome.error.is_some(),
        planned.config.step_up_timeout,
        json,
    )
    .await;
    write_agent_result(&mut std::io::stdout().lock(), &outcome, &local.name, json)?;
    outcome.error.map_or(Ok(()), Err)
}

/// `setup --mode imap-read` ([`super::email_forwarding_imap`]): validate
/// (the consent flag first), confirm at a terminal, check the credential
/// and seal it. Every refusal comes before anything is stored.
async fn run_imap_read_command(
    credentials_config: &CredentialsConfig,
    account: &str,
    options: &ImapReadOptions,
    vault_passphrase: Option<String>,
    json: bool,
) -> Result<()> {
    let plan = plan_imap_read(options)?;
    let (_, local) = local_account(credentials_config, account).await?;
    let terminal = StdioTerminal;
    if terminal.interactive() {
        confirm_consent(&terminal, &local.name)?;
    } else {
        // `--accept-whole-mailbox-read` is the consent; the risks are
        // printed all the same.
        eprintln!("{IMAP_READ_RISKS}");
    }
    let passphrase = resolve_vault_passphrase(vault_passphrase)?;
    let store = VaultTwoFactorStore::new(credentials_config.clone(), passphrase);
    let tls = (plan.factor.settings.tls == ImapTlsArg::Implicit).then(production_tls);
    let value = setup_imap_read(plan, &local.name, &store, tls).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!(
            "IMAP read set up for account '{}': the app password is sealed on this machine (not \
             synced). The channel is pending verification: run `ah credentials email-forwarding \
             verify {} --imap-read`, which waits for a sign-in mail you request.",
            local.name, local.name
        );
    }
    Ok(())
}

/// `verify --imap-read`: the IMAP read channel's positive probe (the
/// negative probe does not apply), then the factor is marked verified.
async fn run_imap_verify_command(
    credentials_config: &CredentialsConfig,
    account: &str,
    plan: &VerifyPlan,
    vault_passphrase: Option<String>,
    operator: &TerminalOperator,
    json: bool,
) -> Result<()> {
    let passphrase = resolve_vault_passphrase(vault_passphrase)?;
    let store = VaultTwoFactorStore::new(credentials_config.clone(), passphrase);
    let (factor, _) = load_factor(&store, account).await?;
    let (_, sender_domains) = super::email_forwarding_playbook::resolve_sender_profiles(
        &factor.settings.sender_profiles,
    )?;
    let tls = (factor.settings.tls == ImapTlsArg::Implicit).then(production_tls);
    let authenticator =
        ah_bot_manager::adapters::email::authentication::InboundMailAuthenticator::with_system_dns(
        )
        .map_err(|e| anyhow!("DNS for the DKIM check: {e}"))?;
    let credentials_dir = credentials_config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let audit = std::sync::Arc::new(FileImapReadAudit::in_dir(&credentials_dir));
    let inbox = ImapLoginLinkInbox::new(account, factor, tls, authenticator, audit, false);
    let value = verify_imap_read(
        &inbox,
        &store,
        account,
        &sender_domains,
        operator,
        &plan.probes,
        plan.account_email.as_deref(),
    )
    .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!(
            "The login mail reached the IMAP read channel of account '{account}'; it is active."
        );
    }
    Ok(())
}

/// Drop the recorded server of a revoked mailbox, best effort.
async fn forget_recorded_server(credentials_config: &CredentialsConfig, account: &str) {
    let registry = AccountRegistry::new(credentials_config.clone());
    if registry.load().await.is_err() {
        return;
    }
    let Some(local) = registry.find_account(account).await else {
        return;
    };
    if local.login_mailbox_server.is_some()
        && registry.set_login_mailbox_server(&local.name, &local.agent, None).await.is_ok()
    {
        let _ = registry.save().await;
    }
}

/// What a `receive` ended with.
enum Received {
    Taken(TakePendingLoginResponse),
    TimedOut,
    Interrupted,
}

/// `receive`: open, print the nonce and expiry, poll `take` every
/// [`RECEIVE_POLL_INTERVAL`], and close the login on timeout or Ctrl-C.
async fn receive(
    client: &LoginMailboxClient,
    account: &str,
    profile: &str,
    timeout_seconds: Option<u64>,
    reveal: bool,
    json: bool,
) -> Result<()> {
    // The login's window is at most 15 minutes; a longer wait asks for the
    // longest window and keeps waiting only as long as the login is open.
    let ttl = timeout_seconds.map(|secs| {
        secs.clamp(
            ah_rest_server::handlers::login_mailboxes::MIN_PENDING_LOGIN_TTL_SECS,
            ah_rest_server::handlers::login_mailboxes::MAX_PENDING_LOGIN_TTL_SECS,
        )
    });
    let opened = client
        .open(account, profile, ttl)
        .await
        .with_context(|| format!("open a pending login on {}", client.base_url()))?;
    if !json {
        println!(
            "Pending login {} opened (profile {}, senders {}); waiting until {}.",
            opened.nonce,
            opened.profile,
            opened.sender_domains.join(", "),
            opened.expires_at.to_rfc3339()
        );
    }
    let deadline = match timeout_seconds {
        Some(secs) => {
            let wanted = chrono::Utc::now() + chrono::Duration::seconds(secs.min(86_400) as i64);
            wanted.min(opened.expires_at)
        }
        None => opened.expires_at,
    };

    let polling = async {
        loop {
            match client.take(account, opened.nonce).await {
                Ok(Some(taken)) => return Ok(Received::Taken(taken)),
                Ok(None) => {}
                Err(error) => return Err(error),
            }
            if chrono::Utc::now() >= deadline {
                return Ok(Received::TimedOut);
            }
            tokio::time::sleep(RECEIVE_POLL_INTERVAL).await;
        }
    };
    let outcome = tokio::select! {
        outcome = polling => outcome,
        _ = tokio::signal::ctrl_c() => Ok(Received::Interrupted),
    };
    match outcome {
        Ok(Received::Taken(taken)) => {
            if json {
                let mut value = json!({
                    "action": "consumed",
                    "account": account,
                    "nonce": taken.nonce,
                    "senderDomain": taken.sender_domain,
                    "consumedAt": taken.consumed_at,
                });
                if reveal {
                    value["link"] = json!(taken.link);
                    value["code"] = json!(taken.code);
                }
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "consumed: login mail from {} for pending login {}",
                    taken.sender_domain, taken.nonce
                );
                if reveal {
                    if let Some(link) = &taken.link {
                        println!("link: {link}");
                    }
                    if let Some(code) = &taken.code {
                        println!("code: {code}");
                    }
                } else {
                    println!("(the link or code is printed only with --reveal)");
                }
            }
            Ok(())
        }
        Ok(Received::TimedOut) | Ok(Received::Interrupted) => {
            let interrupted = matches!(outcome, Ok(Received::Interrupted));
            // Close it, so nothing arriving later is held for nobody.
            let _ = client.close(account, opened.nonce).await;
            if interrupted {
                bail!("interrupted; pending login {} closed", opened.nonce)
            }
            bail!(
                "no login mail arrived before the deadline; pending login {} closed",
                opened.nonce
            )
        }
        Err(error) => {
            if !matches!(error, LoginMailboxClientError::Problem { status: 410, .. }) {
                let _ = client.close(account, opened.nonce).await;
            }
            Err(anyhow!(error)).with_context(|| format!("take the pending login {}", opened.nonce))
        }
    }
}

// ---------------------------------------------------------------------------
// Removal
// ---------------------------------------------------------------------------

/// What [`revoke_before_remove`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemovalRevoke {
    /// No login mailbox was set up from this device.
    NoneRecorded,
    /// The mailbox is revoked, or the server had none (`404`).
    Revoked,
    /// The revoke failed and `--force` let the removal go on; the command to
    /// run later.
    Forced {
        /// The revoke command to run later.
        command: String,
    },
}

/// Revoke `account`'s login mailbox on its recorded server before the
/// account is removed. A failed revoke stops the removal unless `force`.
pub async fn revoke_before_remove(
    config: &ConfigResult,
    credentials_config: &CredentialsConfig,
    account: &ah_credentials::Account,
    force: bool,
) -> Result<RemovalRevoke> {
    let Some(server) = account.login_mailbox_server.as_deref() else {
        return Ok(RemovalRevoke::NoneRecorded);
    };
    let attempt = async {
        let client = resolve_client(Some(server), config, credentials_config)?;
        client.revoke(&account.name).await.map_err(anyhow::Error::from)
    };
    match attempt.await {
        Ok(_) => Ok(RemovalRevoke::Revoked),
        Err(error) if force => {
            let command = format!(
                "ah credentials email-forwarding revoke {} --server {server}",
                account.name
            );
            eprintln!(
                "warning: could not revoke the login mailbox of '{}' on {server}: {error:#}; \
                 removing anyway (--force). Revoke it later with: {command}",
                account.name
            );
            Ok(RemovalRevoke::Forced { command })
        }
        Err(error) => Err(error.context(format!(
            "could not revoke the login mailbox of '{}' on {server}; the account was not \
             removed (retry, or pass --force to remove it anyway)",
            account.name
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn urls_escape_segments_and_keep_a_base_path() {
        let client = LoginMailboxClient::new(
            "https://ah.example.test/prefix",
            ServerAuth::ApiKey("k".into()),
        )
        .expect("client");
        assert_eq!(
            client.url(&["acct", "rotate"]).expect("url").as_str(),
            "https://ah.example.test/prefix/api/v1/login-mailboxes/acct/rotate"
        );
        assert_eq!(
            client.url(&["a/b"]).expect("url").as_str(),
            "https://ah.example.test/prefix/api/v1/login-mailboxes/a%2Fb"
        );
        assert!(LoginMailboxClient::new("ftp://x.test", ServerAuth::ApiKey("k".into())).is_err());
        assert_eq!(
            format!("{:?}", ServerAuth::Bearer("secret-token".into())),
            "Bearer(<redacted>)"
        );
    }

    /// The visible-window requirement (Email-Login-Link-Forwarding.md § 4):
    /// `setup` has no option that hides a window, and playbook options need
    /// `--mode playbook`.
    #[test]
    #[serial_test::parallel(env)]
    fn setup_offers_no_hidden_window_option() {
        use clap::{CommandFactory, Parser};

        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            command: EmailForwardingCommands,
        }
        let command = Cli::command();
        let setup = command.find_subcommand("setup").expect("setup");
        for arg in setup.get_arguments() {
            let long = arg.get_long().unwrap_or_default();
            assert!(
                !["headless", "hidden", "headed", "no-window", "background"].contains(&long),
                "--{long}"
            );
        }
        let base = [
            "ah",
            "setup",
            "acct",
            "--mode",
            "playbook",
            "--provider",
            "gmail",
        ];
        for hidden in ["--headless", "--hidden"] {
            assert!(Cli::try_parse_from(base.iter().copied().chain([hidden])).is_err());
        }
        let parsed = Cli::try_parse_from(base.iter().copied().chain(["--via", "api"]))
            .expect("playbook options parse");
        assert!(matches!(
            parsed.command,
            EmailForwardingCommands::Setup {
                mode: ForwardingSetupMode::Playbook,
                provider: Some(ProviderArg::Gmail),
                via: ViaArg::Api,
                ..
            }
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn channel_errors_follow_the_status() {
        let problem = |status, code: &str| LoginMailboxClientError::Problem {
            status,
            code: code.to_string(),
            detail: "detail".into(),
        };
        assert_eq!(
            channel_error(problem(410, "pending-login-gone")),
            LoginMailChannelError::Gone {
                reason: "pending-login-gone".into()
            }
        );
        assert_eq!(
            channel_error(problem(404, "login-mailbox-not-found")),
            LoginMailChannelError::NoMailbox
        );
        assert!(matches!(
            channel_error(problem(400, "unknown-sender-profile")),
            LoginMailChannelError::Rejected(_)
        ));
        assert!(matches!(
            channel_error(problem(503, "login-mailbox-unavailable")),
            LoginMailChannelError::Unavailable(_)
        ));
    }
}
