// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials login` — run a provider login adapter in a real Chromium and
//! seal what it captures (Credential-Automation **M2**; spec
//! `specs/Credential-Automation.md` § "Product Path: `ah credentials login`",
//! `specs/CLI/credentials.md`).
//!
//! The adapters ([`ah_credentials::provider_login`]) walk a provider's sign-in
//! pages; [`ah_credentials::cdp_login::CdpLoginTransport`] is the browser they
//! walk them in (the launch and DevTools client are the CDP consent mint's,
//! [`ah_credentials::cdp_mint`]). This module resolves what only the CLI knows:
//! which profile to run in (a managed Agent Browser Profile, a Chromium
//! user-data directory or a throw-away one), which browser executable, the
//! account's first-factor password, the vault passphrase, which factors are
//! enrolled, and how to ask the operator to act.
//!
//! # Operator-present semantics
//!
//! * A **second factor** goes to the challenge hook. When a TOTP factor is
//!   enrolled in the vault for the account (`ah credentials 2fa` / `enroll`)
//!   the real authenticator hook solves it; otherwise the fail-closed
//!   [`DeferredChallengeHook`] refuses. Nothing here invents a factor.
//! * **Google** is escalation-first. `--provider gemini` takes no password and
//!   types nothing: when the browser is not signed in the command shows the
//!   sign-in page in the visible window, tells the operator to sign in
//!   themselves and waits for Enter on the terminal. With nobody at the
//!   terminal it stops (exit code 3) instead of waiting forever.
//! * `--headless` is accepted only against a loopback vendor (a hermetic mock):
//!   a provider's pages run in a window the operator sees.
//!
//! # Output discipline
//!
//! stdout carries the result (human lines, or one JSON document with `--json`);
//! prompts and progress go to stderr. Neither ever carries a token, cookie,
//! password or passphrase: the result names the stored objects (agent, kind,
//! scope, path, expiry), counts, and the *names* of the form fields that were
//! typed. Write failures are propagated instead of panicking.

use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ah_authenticator::TrustLevel;
use ah_credentials::cdp_enrollment::{BrowserWindow, check_window_policy};
use ah_credentials::cdp_login::{
    CdpLoginOptions, CdpLoginTransport, CdpOperatorEscalation, LoopbackRedirectListener,
    OperatorPrompt,
};
use ah_credentials::cdp_mint::BrowserLaunch;
use ah_credentials::held::CODEX_CLIENT_ID;
use ah_credentials::login_driver::{ChallengeHook, DeferredChallengeHook, LoginChallenge};
use ah_credentials::login_posture::LoginBrowserPosture;
use ah_credentials::provider_login::{
    CodexLoginAdapter, CopilotPatAdapter, CursorApiKeyAdapter, CursorNativeLoginAdapter,
    GeminiLoginAdapter, GrokLoginAdapter, Identity, StoredCapture, VaultTarget,
    login_and_store_provider,
};
use ah_credentials::storage::load_registry;
use ah_credentials::two_factor::{
    AuthenticatorChallengeHook, AutonomyPolicy, RecordingLoginRequestSink, TracingAuditSink,
    VaultTwoFactorStore, registry_with_vault_factor,
};
use ah_credentials::validation::validate_account_name;
use ah_credentials::{AgentSoftware, CredentialsConfig, Error as CredError, ExecutorId};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use url::Url;
use zeroize::Zeroizing;

use crate::credentials::cdp_consent::{
    BROWSER_ARGS_ENV, ProfileSource, browser_executable, open_profile, parse_http_url,
};
use crate::credentials::email_forwarding_imap::is_loopback;

/// How long the operator is waited for by default.
pub const DEFAULT_OPERATOR_WAIT_SECS: u64 = 600;

/// The schema tag of the `--json` document.
pub const LOGIN_SCHEMA: &str = "ah-credentials-login/v1";

/// Environment variable the first-factor password may come from (after
/// `--password-file` and `--password-stdin`). The password is never a flag
/// value: it would sit in the process list and the shell history.
pub const PASSWORD_ENV: &str = "AH_LOGIN_PASSWORD";

/// The providers `ah credentials login` has an adapter for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum LoginProvider {
    /// OpenAI / ChatGPT, for Codex.
    Codex,
    /// xAI, for Grok Build.
    Grok,
    /// Google, for Gemini CLI. Escalation-first.
    Gemini,
    /// GitHub, for Copilot CLI. Vault object only.
    Copilot,
    /// Cursor.
    Cursor,
}

impl LoginProvider {
    /// The agent the login is stored for.
    pub fn agent(self) -> AgentSoftware {
        match self {
            Self::Codex => AgentSoftware::Codex,
            Self::Grok => AgentSoftware::Grok,
            Self::Gemini => AgentSoftware::Gemini,
            Self::Copilot => AgentSoftware::Copilot,
            Self::Cursor => AgentSoftware::CursorCli,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::Gemini => "gemini",
            Self::Copilot => "copilot",
            Self::Cursor => "cursor",
        }
    }

    /// Does the adapter type a first-factor password into the page?
    fn types_password(self) -> bool {
        self != Self::Gemini
    }

    fn is_oauth(self) -> bool {
        matches!(self, Self::Codex | Self::Grok | Self::Gemini)
    }
}

/// Which Cursor login `--provider cursor` runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum CursorFlow {
    /// Create a dashboard API key (`CURSOR_API_KEY`): a shared issued token.
    #[default]
    ApiKey,
    /// The CLI's native login (access and refresh tokens): per executor.
    Native,
}

/// The options of `ah credentials login`.
#[derive(Debug, Clone, clap::Args)]
pub struct LoginArgs {
    /// Provider to log in to.
    #[arg(long, value_enum)]
    pub provider: LoginProvider,
    /// Account name to store the login under.
    #[arg(long, default_value = "default")]
    pub account: String,
    /// The account's sign-in identifier (an email address). For `gemini` it is
    /// the Google account the browser must be signed in as.
    #[arg(long, value_name = "ADDRESS")]
    pub email: String,
    /// Read the account password from the first line of this file.
    #[arg(long, value_name = "FILE", conflicts_with = "password_stdin")]
    pub password_file: Option<PathBuf>,
    /// Read the account password from the first line of standard input.
    #[arg(long)]
    pub password_stdin: bool,
    /// The provider's origin the adapter's page contract applies to
    /// (`https`, or `http` on loopback). Required: no real vendor's pages are
    /// built in until they have been verified live.
    #[arg(long, value_name = "URL")]
    pub vendor_base: String,
    /// More hosts to keep out of any proxy, besides the vendor base's host
    /// (repeatable).
    #[arg(long, value_name = "HOST")]
    pub login_host: Vec<String>,
    /// Vault passphrase that seals the captures (flag → `AH_VAULT_PASSPHRASE`).
    #[arg(long, env = "AH_VAULT_PASSPHRASE", hide_env_values = true)]
    pub vault_passphrase: Option<String>,
    /// The executor id executor-scoped captures (rotating tokens, browser
    /// sessions) are stored under: this workstation.
    #[arg(long, default_value = "local")]
    pub executor: String,
    /// Run in this managed Agent Browser Profile (its lock is held for the
    /// run). Without a profile flag a throw-away profile is used.
    #[arg(long, value_name = "NAME", conflicts_with = "profile_dir")]
    pub browser_profile: Option<String>,
    /// Run in this Chromium user-data directory (refused while a browser has it
    /// open).
    #[arg(long, value_name = "DIR")]
    pub profile_dir: Option<PathBuf>,
    /// Chromium-family executable (default: the first of Chrome, Chromium,
    /// Brave on PATH).
    #[arg(long, value_name = "PATH")]
    pub browser_bin: Option<String>,
    /// Run without a window. Accepted only against a loopback vendor.
    #[arg(long)]
    pub headless: bool,
    /// Seconds a page may take to load after a navigation or a submitted form
    /// (default: 20).
    #[arg(long, value_name = "SECS")]
    pub page_timeout: Option<u64>,
    /// Seconds to wait for the operator to confirm a sign-in they were asked to
    /// do (`gemini`) before giving up with exit code 3 (default: 600). The wait
    /// never ends in a silent continue.
    #[arg(long, value_name = "SECS", default_value_t = DEFAULT_OPERATOR_WAIT_SECS)]
    pub operator_wait: u64,
    /// OAuth client id of the CLI the login acts for (`codex` defaults to
    /// Codex's own; `grok` and `gemini` need it).
    #[arg(long, value_name = "ID")]
    pub client_id: Option<String>,
    /// The CLI's loopback redirect URI (`http://127.0.0.1:<port>/…`). Default:
    /// Codex's `http://localhost:1455/auth/callback`; a free loopback port for
    /// `grok` and `gemini`.
    #[arg(long, value_name = "URI")]
    pub redirect_uri: Option<String>,
    /// `cursor`: which login to run.
    #[arg(long, value_enum, default_value_t = CursorFlow::ApiKey)]
    pub cursor_flow: CursorFlow,
    /// `copilot`: the name of the personal access token to create.
    #[arg(long, default_value = "agent-harbor")]
    pub token_name: String,
    /// `copilot`: how many days the token should live (the organization's
    /// policy may shorten it).
    #[arg(long, default_value_t = 90)]
    pub token_days: u32,
    /// Emit the result as one JSON document (also accepted before the
    /// subcommand).
    #[arg(long)]
    pub json: bool,
}

/// The process exits with this code and has already told the user why; `main`
/// turns it into the exit status without printing a second message.
#[derive(Debug, thiserror::Error)]
#[error("ah credentials login failed (exit code {code})")]
pub struct LoginExit {
    /// The exit status.
    pub code: i32,
}

/// Exit code: any other failure.
pub const EXIT_FAILED: i32 = 1;
/// Exit code: the operator has to act (a Google sign-in, or nobody at the
/// terminal to ask).
pub const EXIT_OPERATOR_REQUIRED: i32 = 3;
/// Exit code: a second factor was needed and none could be used.
pub const EXIT_SECOND_FACTOR: i32 = 4;

// ---------------------------------------------------------------------------
// Pieces the run is assembled from
// ---------------------------------------------------------------------------

/// Waits for the operator at the controlling terminal: the message goes to
/// stderr, one line of standard input confirms. Closed input is "nobody is
/// here".
#[derive(Debug, Clone, Copy)]
struct TerminalPrompt {
    /// How long to wait for the confirmation before stopping.
    wait: Duration,
}

impl OperatorPrompt for TerminalPrompt {
    fn wait_for_operator<'a>(
        &'a self,
        message: &'a str,
    ) -> Pin<Box<dyn Future<Output = ah_credentials::Result<()>> + Send + 'a>> {
        Box::pin(async move {
            {
                let mut err = std::io::stderr().lock();
                writeln!(err, "{message}").map_err(CredError::Io)?;
                err.flush().map_err(CredError::Io)?;
            }
            // A blocking read cannot be cancelled; if the wait runs out the
            // thread is left behind and the process ends with the failure.
            let waiting = tokio::task::spawn_blocking(|| {
                let mut line = String::new();
                std::io::stdin().read_line(&mut line)
            });
            let read = match tokio::time::timeout(self.wait, waiting).await {
                Ok(joined) => joined
                    .map_err(|e| CredError::LoginFlow(format!("waiting for the operator: {e}")))?
                    .map_err(CredError::Io)?,
                Err(_) => {
                    return Err(CredError::OperatorLoginRequired(format!(
                        "nobody confirmed the sign-in within {} seconds",
                        self.wait.as_secs()
                    )));
                }
            };
            if read == 0 {
                return Err(CredError::OperatorLoginRequired(
                    "nobody answered the sign-in prompt (standard input is closed); run the \
                     command at a terminal and sign in when prompted"
                        .to_string(),
                ));
            }
            Ok(())
        })
    }
}

/// The hook the run uses: the vault authenticator when a TOTP factor is
/// enrolled for the account, the fail-closed deferred hook otherwise.
enum FactorHook<'a> {
    Refuse(DeferredChallengeHook),
    Vault(AuthenticatorChallengeHook<'a>),
}

impl ChallengeHook for FactorHook<'_> {
    async fn on_challenge(
        &self,
        challenge: &LoginChallenge,
    ) -> ah_credentials::Result<Vec<(String, String)>> {
        match self {
            Self::Refuse(hook) => hook.on_challenge(challenge).await,
            Self::Vault(hook) => hook.on_challenge(challenge).await,
        }
    }
}

/// Counts what happened to the challenges a login met, so the exit code and the
/// report can say whether a second factor stopped it.
struct ObservedHook<'a> {
    inner: FactorHook<'a>,
    answered: AtomicU32,
    refused: AtomicU32,
}

impl ChallengeHook for ObservedHook<'_> {
    async fn on_challenge(
        &self,
        challenge: &LoginChallenge,
    ) -> ah_credentials::Result<Vec<(String, String)>> {
        let outcome = self.inner.on_challenge(challenge).await;
        match &outcome {
            Ok(_) => self.answered.fetch_add(1, Ordering::SeqCst),
            Err(_) => self.refused.fetch_add(1, Ordering::SeqCst),
        };
        outcome
    }
}

/// Validate the vendor base: `https`, or `http` only on loopback (credentials
/// are typed into these pages).
pub(crate) fn parse_vendor_base(value: &str) -> Result<Url> {
    let url = parse_http_url("--vendor-base", value)?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() == "http" && !is_loopback(host) {
        bail!(
            "--vendor-base must be https (plain http is accepted only on loopback): credentials \
             are typed into these pages"
        );
    }
    if url.query().is_some() || url.fragment().is_some() || !url.username().is_empty() {
        bail!("--vendor-base must be an origin, without user info, query or fragment");
    }
    Ok(url)
}

/// The redirect listener's port and URI for `provider`: `--redirect-uri` when
/// given (loopback, explicit port), else the provider's default.
pub(crate) fn redirect_plan(
    provider: LoginProvider,
    requested: Option<&str>,
) -> Result<(u16, Option<String>)> {
    match requested {
        Some(uri) => {
            let url = Url::parse(uri).context("--redirect-uri is not a URL")?;
            let host = url.host_str().unwrap_or_default();
            if url.scheme() != "http" || !is_loopback(host) || url.fragment().is_some() {
                bail!("--redirect-uri must be an http loopback URI (RFC 8252 section 7.3)");
            }
            let port = url
                .port()
                .filter(|p| *p != 0)
                .ok_or_else(|| anyhow!("--redirect-uri needs an explicit port"))?;
            Ok((port, Some(uri.to_string())))
        }
        None if provider == LoginProvider::Codex => Ok((
            1455,
            Some("http://localhost:1455/auth/callback".to_string()),
        )),
        // Bind a free port first; the URI is built from it.
        None => Ok((0, None)),
    }
}

fn read_first_line(text: &str, what: &str) -> Result<Zeroizing<String>> {
    let line = Zeroizing::new(text.lines().next().unwrap_or_default().to_string());
    if line.is_empty() {
        bail!("{what} is empty");
    }
    Ok(line)
}

/// The account password from `--password-file`, `--password-stdin` or
/// [`PASSWORD_ENV`]. `None` for a provider that types none.
fn resolve_password(args: &LoginArgs) -> Result<Option<Zeroizing<String>>> {
    if !args.provider.types_password() {
        if args.password_file.is_some() || args.password_stdin {
            bail!(
                "Agent Harbor never types a Google credential: --provider gemini takes no \
                 password. Sign in yourself in the window it opens"
            );
        }
        return Ok(None);
    }
    let raw = if let Some(path) = &args.password_file {
        Zeroizing::new(
            std::fs::read_to_string(path)
                .with_context(|| format!("read the password file {}", path.display()))?,
        )
    } else if args.password_stdin {
        // The shared secret prompt (CRED-AREQ11): without echo when stdin is
        // a terminal, one line from a pipe.
        ah_secret_prompt::read_secret("Password: ", ah_secret_prompt::PipedPrompt::Hide)
            .context("read the password from standard input")?
    } else if let Ok(value) = ah_proc_contain::server_secrets::var(PASSWORD_ENV) {
        Zeroizing::new(value)
    } else {
        bail!(
            "no password was given: pass --password-file, --password-stdin or set {PASSWORD_ENV} \
             (the password is never a flag value)"
        );
    };
    read_first_line(&raw, "the password").map(Some)
}

/// The enrolled TOTP factor label for `account`, when there is one.
async fn enrolled_totp_label(store: &VaultTwoFactorStore, account: &str) -> Option<String> {
    store
        .list(account)
        .await
        .ok()?
        .into_iter()
        .find(|f| f.kind == "totp")
        .map(|f| f.label)
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

/// What a successful login reports.
#[derive(Debug)]
pub struct LoginReport {
    provider: LoginProvider,
    account: String,
    executor: String,
    stored: Vec<StoredCapture>,
    challenges_answered: u32,
    operator_escalations: u32,
    typed_fields: Vec<String>,
    headless: bool,
    profile: &'static str,
}

impl LoginReport {
    /// The `--json` document. Names, kinds, paths and counts only.
    pub fn to_json(&self) -> Value {
        let stored: Vec<Value> = self
            .stored
            .iter()
            .map(|s| {
                json!({
                    "agent": s.capture.agent.cli_arg(),
                    "kind": s.capture.kind.as_str(),
                    "scope": if s.capture.kind.requires_executor_scope() { "executor" } else { "shared" },
                    "path": s.path.display().to_string(),
                    "expiresAt": s.capture.expires_at,
                })
            })
            .collect();
        json!({
            "schema": LOGIN_SCHEMA,
            "status": "ok",
            "provider": self.provider.name(),
            "account": self.account,
            "executor": self.executor,
            "stored": stored,
            "registryAccount": false,
            "challengesAnswered": self.challenges_answered,
            "operatorEscalations": self.operator_escalations,
            "typedFields": self.typed_fields,
            "browser": { "headless": self.headless, "profile": self.profile },
        })
    }

    fn write_human(&self, out: &mut impl Write) -> std::io::Result<()> {
        writeln!(
            out,
            "✓ Logged in to {} for account '{}' and sealed {} object(s):",
            self.provider.name(),
            self.account,
            self.stored.len()
        )?;
        for s in &self.stored {
            writeln!(
                out,
                "  {} [{}, {}] {}",
                s.capture.agent.cli_arg(),
                s.capture.kind.as_str(),
                if s.capture.kind.requires_executor_scope() {
                    format!("executor {}", self.executor)
                } else {
                    "shared".to_string()
                },
                s.path.display()
            )?;
        }
        Ok(())
    }
}

fn failure_json(code: i32, reason: &str, message: &str, typed_fields: &[String]) -> Value {
    json!({
        "schema": LOGIN_SCHEMA,
        "status": "failed",
        "exitCode": code,
        "reason": reason,
        "message": message,
        "typedFields": typed_fields,
    })
}

/// `ah credentials login` entry point. Prints the result (or the reason it
/// failed) and returns [`LoginExit`] for a failed login so `main` can exit with
/// the documented status.
pub async fn run_login(
    config: &CredentialsConfig,
    args: LoginArgs,
    json_output: bool,
) -> Result<()> {
    let json_output = json_output || args.json;
    match execute_login(config, &args).await {
        Ok(report) => {
            let mut out = std::io::stdout().lock();
            if json_output {
                writeln!(out, "{}", serde_json::to_string_pretty(&report.to_json())?)?;
            } else {
                report.write_human(&mut out)?;
            }
            drop(out);
            let mut err = std::io::stderr().lock();
            if args.provider == LoginProvider::Copilot {
                writeln!(
                    err,
                    "  Copilot tokens are held as vault objects only: the credential registry does \
                     not support Copilot accounts, so `ah credentials list` and `ah agent start \
                     --account` cannot select this token. Export COPILOT_GITHUB_TOKEN from the \
                     sealed object yourself where Copilot CLI runs."
                )?;
            } else {
                writeln!(
                    err,
                    "  The login is sealed as a vault object; it is not a registry account yet, so \
                     `ah credentials list` does not show it."
                )?;
            }
            Ok(())
        }
        Err(failure) => {
            let mut err = std::io::stderr().lock();
            writeln!(err, "ah credentials login: {}", failure.message)?;
            drop(err);
            if json_output {
                let doc = failure_json(
                    failure.code,
                    failure.reason,
                    &failure.message,
                    &failure.typed_fields,
                );
                writeln!(
                    std::io::stdout().lock(),
                    "{}",
                    serde_json::to_string_pretty(&doc)?
                )?;
            }
            Err(LoginExit { code: failure.code }.into())
        }
    }
}

struct Failure {
    code: i32,
    reason: &'static str,
    message: String,
    /// Names (never values) of the fields typed before the login stopped.
    typed_fields: Vec<String>,
}

impl Failure {
    fn failed(message: impl std::fmt::Display) -> Self {
        Self {
            code: EXIT_FAILED,
            reason: "login-failed",
            message: message.to_string(),
            typed_fields: Vec::new(),
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::failed(format!("{error:#}"))
    }
}

/// Run the login and return what it stored. All preconditions are checked
/// before a browser is started.
async fn execute_login(
    config: &CredentialsConfig,
    args: &LoginArgs,
) -> std::result::Result<LoginReport, Failure> {
    validate_account_name(&args.account)
        .map_err(|e| anyhow!("invalid account name '{}': {e}", args.account))?;
    let executor = ExecutorId::new(args.executor.clone())
        .map_err(|e| anyhow!("invalid --executor '{}': {e}", args.executor))?;
    let vendor_base = parse_vendor_base(&args.vendor_base)?;
    if args.email.trim().is_empty() || args.email.chars().any(char::is_control) {
        return Err(Failure::failed(
            "--email must be the account's sign-in identifier",
        ));
    }
    let window = if args.headless {
        BrowserWindow::Headless
    } else {
        BrowserWindow::Headed
    };
    check_window_policy(window, &[vendor_base.as_str()]).map_err(|e| anyhow!("{e}"))?;
    let provider = args.provider;
    if provider == LoginProvider::Gemini
        && args.browser_profile.is_none()
        && args.profile_dir.is_none()
    {
        return Err(Failure::failed(
            "--provider gemini needs --browser-profile or --profile-dir: the Google sign-in you \
             do must persist in a profile, and a throw-away one would forget it",
        ));
    }
    let passphrase = args.vault_passphrase.clone().filter(|p| !p.is_empty()).ok_or_else(|| {
        anyhow!("no vault passphrase: pass --vault-passphrase or set AH_VAULT_PASSPHRASE")
    })?;
    let password = resolve_password(args)?;
    let client_id = match (provider, args.client_id.as_deref()) {
        (_, Some(id)) if !id.is_empty() => id.to_string(),
        (LoginProvider::Codex, _) => CODEX_CLIENT_ID.to_string(),
        (p, _) if p.is_oauth() => {
            return Err(Failure::failed(format!(
                "--provider {} needs --client-id (the OAuth client the {} CLI is registered as)",
                p.name(),
                p.name()
            )));
        }
        _ => String::new(),
    };
    let (redirect_port, redirect_uri) = if provider.is_oauth() {
        redirect_plan(provider, args.redirect_uri.as_deref())?
    } else {
        (0, None)
    };

    // The agent this login is stored for must not collide with a registry
    // account of the same name: both live in `keys/<account>/`.
    let agent = provider.agent();
    if provider != LoginProvider::Copilot {
        let registry = load_registry(config).await.context("load the credential registry")?;
        if registry.find_account_by_name_and_agent(&args.account, &agent).is_some() {
            // `login` stores its capture as vault objects, not as a registry
            // account, so it cannot mint a credential in an existing account
            // yet (Q85 of `specs/Vault-Account-Credentials-Operations.md`).
            return Err(Failure::failed(format!(
                "'{name}' is already a registry account for {agent}; `ah credentials login` \
                 cannot add a credential to an existing account yet. Sign in with `ah credentials \
                 add {agent} {name}`, or on a device without a browser with `ah credentials mint \
                 --provider {agent} --account {name} --device-code`, or log in under another \
                 account name",
                name = args.account,
                agent = agent.cli_arg()
            )));
        }
    }

    // Everything above ran without touching a browser or the network.
    let source = match (&args.browser_profile, &args.profile_dir) {
        (Some(name), _) => Some(ProfileSource::Managed(name.clone())),
        (None, Some(dir)) => Some(ProfileSource::Dir(dir.clone())),
        (None, None) => None,
    };
    let throwaway = match source {
        None => Some(tempfile::tempdir().context("create a throw-away browser profile")?),
        Some(_) => None,
    };
    let profile = match (&source, &throwaway) {
        (Some(source), _) => Some(open_profile(source)?),
        _ => None,
    };
    let user_data_dir = match (&profile, &throwaway) {
        (Some(profile), _) => profile.user_data_dir.clone(),
        (None, Some(dir)) => dir.path().to_path_buf(),
        (None, None) => unreachable!("a profile or a throw-away directory exists"),
    };
    let profile_label = match (&args.browser_profile, &args.profile_dir) {
        (Some(_), _) => "managed",
        (None, Some(_)) => "directory",
        (None, None) => "temporary",
    };
    let executable = browser_executable(args.browser_bin.as_deref())?;

    let listener = if provider.is_oauth() {
        Some(LoopbackRedirectListener::bind(redirect_port).await.map_err(cred_failure)?)
    } else {
        None
    };
    let redirect_uri = match (redirect_uri, &listener) {
        (Some(uri), _) => uri,
        (None, Some(listener)) => format!("http://127.0.0.1:{}/auth/callback", listener.port()),
        (None, None) => String::new(),
    };

    let mut launch = BrowserLaunch::new(executable, user_data_dir);
    launch.headless = args.headless;
    // The interactive login keeps the loopback DevTools port: its end-to-end
    // test plays the operator by attaching to it (credentials_login_m2.rs).
    // The non-interactive mints use the pipe.
    launch.devtools_pipe = false;
    launch.extra_args = match std::env::var(BROWSER_ARGS_ENV) {
        Ok(value) => shell_words::split(&value).with_context(|| {
            format!("{BROWSER_ARGS_ENV} is not a valid shell-quoted argument list")
        })?,
        Err(_) => Vec::new(),
    };
    let mut options = CdpLoginOptions::for_vendor_base(&vendor_base).map_err(cred_failure)?;
    options.login_hosts.extend(args.login_host.iter().cloned());
    if let Some(secs) = args.page_timeout {
        options.navigation_timeout = Duration::from_secs(secs);
    }

    writeln!(
        std::io::stderr(),
        "Starting a {} browser to log in to {} for account '{}'…",
        if args.headless { "headless" } else { "visible" },
        provider.name(),
        args.account
    )
    .map_err(|e| anyhow!(e))?;
    let transport = CdpLoginTransport::launch(launch, &LoginBrowserPosture::standard(), options)
        .await
        .map_err(cred_failure)?;

    let outcome = drive(
        config,
        args,
        &passphrase,
        &executor,
        &vendor_base,
        password.as_deref().map(String::as_str),
        &client_id,
        &redirect_uri,
        &transport,
    )
    .await;
    // The browser ends whatever the outcome, before the profile is released.
    transport.close().await;
    drop(listener);
    drop(profile);
    drop(throwaway);

    // What was typed is evidence on a failure too: a stop at the Google sign-in
    // must show that nothing was typed.
    let driven = outcome.map_err(|mut failure| {
        failure.typed_fields = transport.typed_fields();
        failure
    })?;
    Ok(LoginReport {
        provider,
        account: args.account.clone(),
        executor: executor.to_string(),
        stored: driven.stored,
        challenges_answered: driven.challenges_answered,
        operator_escalations: driven.operator_escalations,
        typed_fields: transport.typed_fields(),
        headless: args.headless,
        profile: profile_label,
    })
}

fn cred_failure(error: CredError) -> Failure {
    match error {
        CredError::OperatorLoginRequired(message) => Failure {
            code: EXIT_OPERATOR_REQUIRED,
            reason: "operator-login-required",
            message: format!(
                "{message}. Nothing was stored. Run the command again with the operator at the \
                 terminal and a visible browser window"
            ),
            typed_fields: Vec::new(),
        },
        other => Failure::failed(other),
    }
}

struct Driven {
    stored: Vec<StoredCapture>,
    challenges_answered: u32,
    operator_escalations: u32,
}

#[allow(clippy::too_many_arguments)]
async fn drive(
    config: &CredentialsConfig,
    args: &LoginArgs,
    passphrase: &str,
    executor: &ExecutorId,
    vendor_base: &Url,
    password: Option<&str>,
    client_id: &str,
    redirect_uri: &str,
    transport: &CdpLoginTransport,
) -> std::result::Result<Driven, Failure> {
    // Factors enrolled in the vault for this account, if any.
    let store = VaultTwoFactorStore::new(config.clone(), passphrase);
    let audit = Arc::new(TracingAuditSink);
    let label = enrolled_totp_label(&store, &args.account).await;
    let registry = label.as_ref().map(|label| {
        registry_with_vault_factor(
            store.authenticator(&args.account, label, audit.clone()),
            TrustLevel::StoredSecret,
        )
    });
    let policy = AutonomyPolicy::default();
    let requests = RecordingLoginRequestSink::new();
    let inner = match &registry {
        Some(registry) => FactorHook::Vault(AuthenticatorChallengeHook::new(
            registry,
            &args.account,
            &policy,
            &requests,
        )),
        None => FactorHook::Refuse(DeferredChallengeHook),
    };
    let hook = ObservedHook {
        inner,
        answered: AtomicU32::new(0),
        refused: AtomicU32::new(0),
    };
    let target = VaultTarget::new(config, &args.account, Some(executor), passphrase);
    let base = vendor_base.as_str();
    let identity = || Identity::new(args.email.clone(), password.unwrap_or_default().to_string());

    let mut escalations = 0;
    let result = match args.provider {
        LoginProvider::Codex => {
            let adapter = CodexLoginAdapter::new(identity(), client_id, redirect_uri);
            login_and_store_provider(&adapter, transport, base, &hook, &target).await
        }
        LoginProvider::Grok => {
            let adapter = GrokLoginAdapter::new(identity(), client_id, redirect_uri);
            login_and_store_provider(&adapter, transport, base, &hook, &target).await
        }
        LoginProvider::Gemini => {
            let escalation = CdpOperatorEscalation::new(
                transport.clone(),
                TerminalPrompt {
                    wait: Duration::from_secs(args.operator_wait),
                },
            );
            let adapter = GeminiLoginAdapter::new(
                args.email.clone(),
                client_id,
                redirect_uri,
                escalation.clone(),
            );
            let result = login_and_store_provider(&adapter, transport, base, &hook, &target).await;
            escalations = escalation.requests();
            result
        }
        LoginProvider::Copilot => {
            let adapter =
                CopilotPatAdapter::new(identity(), args.token_name.clone(), args.token_days);
            login_and_store_provider(&adapter, transport, base, &hook, &target).await
        }
        LoginProvider::Cursor => match args.cursor_flow {
            CursorFlow::ApiKey => {
                let adapter = CursorApiKeyAdapter::new(identity(), args.token_name.clone());
                login_and_store_provider(&adapter, transport, base, &hook, &target).await
            }
            CursorFlow::Native => {
                let adapter = CursorNativeLoginAdapter::new(identity());
                login_and_store_provider(&adapter, transport, base, &hook, &target).await
            }
        },
    };
    let refused = hook.refused.load(Ordering::SeqCst) > 0;
    match result {
        Ok(stored) => Ok(Driven {
            stored,
            challenges_answered: hook.answered.load(Ordering::SeqCst),
            operator_escalations: escalations,
        }),
        Err(_) if refused => {
            let why = requests.requests().first().map(|r| r.reason.clone());
            Err(Failure {
                code: EXIT_SECOND_FACTOR,
                reason: "second-factor-refused",
                message: format!(
                    "the provider asked for a second factor and none could be used{}. Nothing was \
                     stored. Enroll a TOTP factor for account '{}' in the vault \
                     (`ah credentials 2fa`), or log in once by hand",
                    why.map(|w| format!(" ({w})")).unwrap_or_default(),
                    args.account
                ),
                typed_fields: Vec::new(),
            })
        }
        Err(error) => Err(cred_failure(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn vendor_base_must_be_https_or_loopback_http() {
        assert!(parse_vendor_base("https://login.vendor.example").is_ok());
        assert!(parse_vendor_base("http://127.0.0.1:8080").is_ok());
        assert!(parse_vendor_base("http://localhost:9").is_ok());
        for bad in [
            "http://login.vendor.example",
            "ftp://x.example",
            "https://u:p@x.example",
            "https://x.example/?a=b",
            "https://x.example/#frag",
            "javascript:alert(1)",
            "nonsense",
        ] {
            assert!(parse_vendor_base(bad).is_err(), "{bad}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn redirect_plans_follow_the_provider_defaults_and_refuse_non_loopback() {
        assert_eq!(
            redirect_plan(LoginProvider::Codex, None).unwrap(),
            (
                1455,
                Some("http://localhost:1455/auth/callback".to_string())
            )
        );
        assert_eq!(redirect_plan(LoginProvider::Grok, None).unwrap(), (0, None));
        assert_eq!(
            redirect_plan(LoginProvider::Gemini, Some("http://127.0.0.1:4321/cb"))
                .unwrap()
                .0,
            4321
        );
        for bad in [
            "https://127.0.0.1:4321/cb",
            "http://evil.example:4321/cb",
            "http://127.0.0.1/cb",
            "http://127.0.0.1:4321/cb#x",
            "not a uri",
        ] {
            assert!(
                redirect_plan(LoginProvider::Grok, Some(bad)).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn password_is_the_first_line_and_never_empty() {
        assert_eq!(
            &**read_first_line("hunter2\nsecond", "p").unwrap(),
            "hunter2"
        );
        assert!(read_first_line("", "p").is_err());
        assert!(read_first_line("\nonly-second", "p").is_err());
    }

    fn args(provider: LoginProvider) -> LoginArgs {
        LoginArgs {
            provider,
            account: "a".into(),
            email: "someone@example.test".into(),
            password_file: None,
            password_stdin: false,
            vendor_base: "http://127.0.0.1:1".into(),
            login_host: Vec::new(),
            vault_passphrase: None,
            executor: "local".into(),
            browser_profile: None,
            profile_dir: None,
            browser_bin: None,
            headless: true,
            page_timeout: None,
            operator_wait: DEFAULT_OPERATOR_WAIT_SECS,
            client_id: None,
            redirect_uri: None,
            cursor_flow: CursorFlow::ApiKey,
            token_name: "agent-harbor".into(),
            token_days: 90,
            json: false,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn gemini_refuses_any_password_source() {
        let mut gemini = args(LoginProvider::Gemini);
        assert!(resolve_password(&gemini).unwrap().is_none());
        gemini.password_stdin = true;
        let error = resolve_password(&gemini).unwrap_err().to_string();
        assert!(error.contains("never types a Google credential"), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn exit_codes_are_distinct_and_documented() {
        assert_eq!(
            [EXIT_FAILED, EXIT_OPERATOR_REQUIRED, EXIT_SECOND_FACTOR],
            [1, 3, 4]
        );
        let operator = cred_failure(CredError::OperatorLoginRequired("x".into()));
        assert_eq!(operator.code, EXIT_OPERATOR_REQUIRED);
        assert_eq!(
            cred_failure(CredError::LoginFlow("x".into())).code,
            EXIT_FAILED
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_failure_document_carries_no_free_form_secrets() {
        let doc = failure_json(
            3,
            "operator-login-required",
            "message",
            &["email".to_string()],
        );
        assert_eq!(doc["schema"], LOGIN_SCHEMA);
        assert_eq!(doc["exitCode"], 3);
        assert_eq!(doc["status"], "failed");
        assert_eq!(doc["typedFields"], json!(["email"]));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn loopback_checks_cannot_be_tricked_by_lookalike_hosts() {
        // Plain http is for loopback only; none of these hosts is loopback.
        for bad in [
            "http://localhost.attacker.test",
            "http://127.0.0.1.attacker.test",
            "http://attacker.test/localhost",
            "http://127.0.0.1@attacker.test",
            "http://localhost:80@attacker.test",
            "http://[::ffff:8.8.8.8]",
            "http://[2001:db8::1]",
            "http://localhost.",
            "http://foo.localhost",
        ] {
            assert!(parse_vendor_base(bad).is_err(), "{bad}");
        }
        for good in [
            "http://[::1]:8080",
            "http://127.0.0.2:1",
            "http://LOCALHOST:9",
        ] {
            assert!(parse_vendor_base(good).is_ok(), "{good}");
        }
        // The headless window policy applies to the same host the browser is
        // sent to, never to a name or userinfo that merely contains loopback.
        for bad in [
            "https://localhost.attacker.test/",
            "https://127.0.0.1.attacker.test/",
            "https://127.0.0.1:1@attacker.test/",
            "https://[::ffff:8.8.8.8]/",
            "https://attacker.test/?u=http://127.0.0.1",
        ] {
            assert!(
                check_window_policy(BrowserWindow::Headless, &[bad]).is_err(),
                "{bad}"
            );
        }
        for good in [
            "http://127.0.0.1:1/",
            "http://localhost:2/",
            "http://[::1]:3/",
        ] {
            assert!(
                check_window_policy(BrowserWindow::Headless, &[good]).is_ok(),
                "{good}"
            );
        }
    }
}
