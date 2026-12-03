// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Solving a captcha through a solver provider, for a session that holds the
//! captcha capability (BRW-AREQ3 in
//! `specs/Browser-Automation/Browser-Command.md` § "Solving a captcha").
//!
//! A script calls `ah.solveCaptcha(opts)`. The Electron host sends this
//! process a `solveCaptcha` host request (the same stdio link
//! `requestHumanAttention` uses), and [`decide`] answers it here, in the
//! `ah browser` that runs the browser: outside every sandbox, and for an
//! agent session the daemon's own browser host (`ah browser internal-run`),
//! which the daemon starts with the session's id. A solver provider is used
//! only when all of this holds, checked in this order, each refusal audited:
//!
//! 1. the page's site has mode `agent` in the profile's site modes (an
//!    `operator-only` site is never solved; a `read-only` one is not either,
//!    since a solve is an outward step taken to act on the site);
//! 2. the run is the daemon's browser host for an agent session (the session
//!    id comes from the daemon, [`crate::browser::daemon_hosted_run`]; a
//!    person's `ah browser` at the terminal has no session and no grant);
//! 3. a provider is configured (`[captcha-solver]`, none by default;
//!    `ah_config_types::captcha_solver`), and its secret, if it names one,
//!    is in the vault;
//! 4. the session holds the captcha capability for the site, from its own
//!    grant in the daemon's database
//!    (`ah_rest_server::handlers::session_capabilities::reserve_captcha_cover`,
//!    which records the attempt as a use of the grant), with no cancel
//!    window;
//! 5. the provider's monthly cap has room for the most one solve may cost
//!    ([`SpendLedger::reserve`]: the check and the reservation are one step
//!    under an exclusive lock, so concurrent helpers cannot overshoot).
//!
//! Then the provider is called once; the cost it reports replaces the
//! reservation ([`SpendLedger::settle`]). Otherwise the answer says why, and
//! the host hands the page to the person (`requestHumanAttention`, kind
//! `captcha`), as for any challenge (BRW-AREQ2).
//!
//! The provider's secret and the solution are never logged.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_config_types::captcha_solver::{CaptchaSolverAdapter, CaptchaSolverConfig};
use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Datelike as _, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

/// The host-to-CLI request a script's `ah.solveCaptcha` sends.
pub(crate) const HOST_REQUEST_SOLVE_CAPTCHA: &str = "solveCaptcha";
/// The spend ledger's file, beside the daemon's database.
pub(crate) const SPEND_LEDGER_FILE: &str = "browser-captcha-spend.json";
/// The lock that serializes the ledger's check-and-reserve across helpers.
const SPEND_LEDGER_LOCK_FILE: &str = "browser-captcha-spend.lock";
/// The largest answer read from a provider.
const MAX_PROVIDER_ANSWER_BYTES: usize = 1024 * 1024;
/// The longest solution passed back to the script.
const MAX_SOLUTION_CHARS: usize = 64 * 1024;
/// The longest captcha image sent to a provider, as base64.
const MAX_IMAGE_BASE64_CHARS: usize = 1024 * 1024;

/// What kind of captcha the script asks to have solved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CaptchaType {
    /// A widget that yields a token for the page's form (its `site_key`).
    Token,
    /// An image to read (`image_base64`).
    Image,
}

/// One captcha, as the provider is asked to solve it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct CaptchaChallenge {
    #[serde(rename = "type")]
    pub kind: CaptchaType,
    /// The page's host.
    pub site: String,
    /// The page's origin and path (no query, fragment or credentials).
    pub page_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_base64: Option<String>,
}

impl std::fmt::Debug for ProviderAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderAnswer")
            .field("solution", &"<redacted>")
            .field("cost_minor", &self.cost_minor)
            .finish()
    }
}

/// A provider's solution and what it charged.
pub(crate) struct ProviderAnswer {
    pub solution: Zeroizing<String>,
    pub cost_minor: u64,
}

/// A provider's failure; `cost_minor` is what it says it still charged
/// (`None`: unknown, so the whole reservation stays spent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderFailure {
    pub message: String,
    pub cost_minor: Option<u64>,
}

/// A captcha-solver provider (module docs). An adapter talks to one kind of
/// service; [`HttpCaptchaProvider`] is the generic HTTP one.
#[async_trait]
pub(crate) trait CaptchaSolverProvider: Send + Sync {
    /// Solve `challenge` once.
    async fn solve(
        &self,
        challenge: &CaptchaChallenge,
    ) -> std::result::Result<ProviderAnswer, ProviderFailure>;
}

/// The generic HTTP provider (Browser-Command.md § "Solving a captcha"): a
/// `POST` of the challenge as JSON to the configured URL, with the secret as
/// `Authorization: Bearer`, answered `2xx` with `{ "solution", "cost_minor" }`
/// or otherwise with `{ "error", "cost_minor"? }`. Redirects are not
/// followed, so the secret goes to the configured URL only.
pub(crate) struct HttpCaptchaProvider {
    url: url::Url,
    secret: Option<Zeroizing<String>>,
    client: reqwest::Client,
}

impl std::fmt::Debug for HttpCaptchaProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpCaptchaProvider")
            .field("url", &self.url.as_str())
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl HttpCaptchaProvider {
    /// A provider at `url` (already validated by the configuration) that
    /// presents `secret`, bounded by `timeout`.
    pub fn new(url: &str, secret: Option<Zeroizing<String>>, timeout: Duration) -> Result<Self> {
        let url = url::Url::parse(url).context("the captcha solver's url")?;
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building the captcha solver's HTTP client")?;
        Ok(Self {
            url,
            secret,
            client,
        })
    }
}

#[derive(Deserialize)]
struct WireAnswer {
    #[serde(default)]
    solution: Option<String>,
    #[serde(default)]
    cost_minor: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

#[async_trait]
impl CaptchaSolverProvider for HttpCaptchaProvider {
    async fn solve(
        &self,
        challenge: &CaptchaChallenge,
    ) -> std::result::Result<ProviderAnswer, ProviderFailure> {
        let unknown = |message: String| ProviderFailure {
            message,
            cost_minor: None,
        };
        let mut request = self.client.post(self.url.clone()).json(challenge);
        if let Some(secret) = &self.secret {
            request = request.bearer_auth(secret.as_str());
        }
        // The error's text names the URL at most, never the header.
        let response = request
            .send()
            .await
            .map_err(|error| unknown(format!("calling the solver: {}", error.without_url())))?;
        let status = response.status();
        let mut body = Vec::new();
        let mut response = response;
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            unknown(format!(
                "reading the solver's answer: {}",
                error.without_url()
            ))
        })? {
            if body.len() + chunk.len() > MAX_PROVIDER_ANSWER_BYTES {
                return Err(unknown(format!(
                    "the solver's answer passed {MAX_PROVIDER_ANSWER_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        let answer: Option<WireAnswer> = serde_json::from_slice(&body).ok();
        if !status.is_success() {
            let (error, cost) = answer.map(|a| (a.error, a.cost_minor)).unwrap_or((None, None));
            return Err(ProviderFailure {
                message: format!(
                    "the solver answered {status}: {}",
                    error.unwrap_or_default().chars().take(300).collect::<String>()
                ),
                cost_minor: cost,
            });
        }
        let Some(answer) = answer else {
            return Err(unknown("the solver's answer is not JSON".to_string()));
        };
        let (Some(solution), Some(cost_minor)) = (answer.solution, answer.cost_minor) else {
            return Err(ProviderFailure {
                message: "the solver's answer carries no solution or no cost_minor".to_string(),
                cost_minor: answer.cost_minor,
            });
        };
        if solution.is_empty() || solution.chars().count() > MAX_SOLUTION_CHARS {
            return Err(ProviderFailure {
                message: format!("the solution must be 1 to {MAX_SOLUTION_CHARS} characters"),
                cost_minor: Some(cost_minor),
            });
        }
        Ok(ProviderAnswer {
            solution: Zeroizing::new(solution),
            cost_minor,
        })
    }
}

// ---------------------------------------------------------------------------
// The spend ledger
// ---------------------------------------------------------------------------

/// The monthly spend of each provider, persisted beside the daemon's
/// database ([`SPEND_LEDGER_FILE`]), keyed by provider and currency, then by
/// calendar month (UTC, `YYYY-MM`). A solve reserves the most it may cost
/// before the provider is called, and [`Self::settle`] replaces that with
/// what the provider reported, so a crash or an unknown cost leaves the
/// reservation counted: the cap errs on the side of spending less.
#[derive(Debug, Clone)]
pub(crate) struct SpendLedger {
    path: PathBuf,
    lock_path: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerFile {
    #[serde(default)]
    providers: std::collections::BTreeMap<String, std::collections::BTreeMap<String, MonthSpend>>,
}

/// One provider's spend in one month.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MonthSpend {
    /// Spent and reserved, in minor units.
    pub spent_minor: u64,
    /// Solves attempted (reserved).
    pub attempts: u64,
}

/// A reservation [`SpendLedger::settle`] settles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reservation {
    key: String,
    month: String,
    reserved_minor: u64,
}

/// Why [`SpendLedger::reserve`] refused.
#[derive(Debug)]
pub(crate) enum ReserveError {
    /// The month's spend plus the reservation would pass the cap.
    CapReached { spent_minor: u64, cap_minor: u64 },
    /// The ledger could not be read, locked or written: no solve (an
    /// unreadable ledger is not an empty one).
    Ledger(anyhow::Error),
}

impl SpendLedger {
    /// The ledger beside the daemon database `database`.
    pub fn beside(database: &Path) -> Self {
        let dir = database.parent().unwrap_or_else(|| Path::new("."));
        Self {
            path: dir.join(SPEND_LEDGER_FILE),
            lock_path: dir.join(SPEND_LEDGER_LOCK_FILE),
        }
    }

    fn key(provider: &str, currency: &str) -> String {
        format!("{provider}:{currency}")
    }

    fn month(at: DateTime<Utc>) -> String {
        format!("{:04}-{:02}", at.year(), at.month())
    }

    /// Hold the ledger's exclusive lock (`flock`/`LockFileEx` through `fs2`)
    /// while `f` reads and rewrites it.
    fn with_ledger<T>(&self, f: impl FnOnce(&mut LedgerFile) -> Result<(T, bool)>) -> Result<T> {
        if let Some(dir) = self.lock_path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.lock_path)
            .with_context(|| format!("opening {}", self.lock_path.display()))?;
        fs2::FileExt::lock_exclusive(&lock)
            .with_context(|| format!("locking {}", self.lock_path.display()))?;
        let mut ledger = match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is not a spend ledger", self.path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => LedgerFile::default(),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", self.path.display()));
            }
        };
        let (value, changed) = f(&mut ledger)?;
        if changed {
            write_private(&self.path, &serde_json::to_vec_pretty(&ledger)?)?;
        }
        drop(lock);
        Ok(value)
    }

    /// Reserve `amount_minor` of `provider`'s cap for this month, if the
    /// month's spend leaves room for it under `cap_minor`.
    pub fn reserve(
        &self,
        provider: &str,
        currency: &str,
        cap_minor: u64,
        amount_minor: u64,
        now: DateTime<Utc>,
    ) -> std::result::Result<Reservation, ReserveError> {
        let key = Self::key(provider, currency);
        let month = Self::month(now);
        let mut refused = None;
        let reserved = self
            .with_ledger(|ledger| {
                let spend = ledger
                    .providers
                    .entry(key.clone())
                    .or_default()
                    .entry(month.clone())
                    .or_default();
                if spend.spent_minor.saturating_add(amount_minor) > cap_minor {
                    refused = Some(spend.spent_minor);
                    return Ok((false, false));
                }
                spend.spent_minor += amount_minor;
                spend.attempts += 1;
                Ok((true, true))
            })
            .map_err(ReserveError::Ledger)?;
        if !reserved {
            return Err(ReserveError::CapReached {
                spent_minor: refused.unwrap_or_default(),
                cap_minor,
            });
        }
        Ok(Reservation {
            key,
            month,
            reserved_minor: amount_minor,
        })
    }

    /// Replace `reservation` with `cost_minor`, what the provider charged
    /// (`None`: unknown, the reservation stays spent). A cost above the
    /// reservation is recorded as reported: the ledger counts what was
    /// charged.
    pub fn settle(&self, reservation: &Reservation, cost_minor: Option<u64>) -> Result<()> {
        let Some(cost) = cost_minor else {
            return Ok(());
        };
        self.with_ledger(|ledger| {
            let spend = ledger
                .providers
                .entry(reservation.key.clone())
                .or_default()
                .entry(reservation.month.clone())
                .or_default();
            spend.spent_minor = spend
                .spent_minor
                .saturating_sub(reservation.reserved_minor)
                .saturating_add(cost);
            Ok(((), true))
        })
    }

    /// `provider`'s spend in the month of `at` (the tests read it back).
    #[cfg(test)]
    pub fn spend(&self, provider: &str, currency: &str, at: DateTime<Utc>) -> Result<MonthSpend> {
        let key = Self::key(provider, currency);
        let month = Self::month(at);
        self.with_ledger(|ledger| {
            Ok((
                ledger
                    .providers
                    .get(&key)
                    .and_then(|months| months.get(&month))
                    .cloned()
                    .unwrap_or_default(),
                false,
            ))
        })
    }
}

/// Write `bytes` to `path` owner-only, through a temporary file renamed over
/// it, so a crash never leaves half a ledger.
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

// ---------------------------------------------------------------------------
// The decision
// ---------------------------------------------------------------------------

/// Why a captcha goes to the person instead of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandOffReason {
    /// The page's site is not in mode `agent`.
    SiteMode,
    /// Not the daemon's browser host for an agent session.
    NoSession,
    /// No provider is configured (the default).
    NoProvider,
    /// The configuration of the provider is invalid, or its secret could not
    /// be read.
    ProviderUnavailable,
    /// The session holds no captcha capability for the site.
    NoCapability,
    /// The covering grant has a cancel window.
    CancelWindow,
    /// The provider's monthly cap is spent.
    CapReached,
    /// The provider failed.
    SolverFailed,
    /// The request was malformed.
    Invalid,
}

impl HandOffReason {
    /// The reason the script sees (`{ via: 'person', reason }`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SiteMode => "site_mode",
            Self::NoSession => "no_session",
            Self::NoProvider => "no_provider",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::NoCapability => "no_capability",
            Self::CancelWindow => "cancel_window",
            Self::CapReached => "cap_reached",
            Self::SolverFailed => "solver_failed",
            Self::Invalid => "invalid_request",
        }
    }
}

/// The answer to a `solveCaptcha` host request.
#[derive(Debug)]
pub(crate) enum CaptchaDecision {
    Solved {
        solution: Zeroizing<String>,
    },
    HandOff {
        reason: HandOffReason,
        message: String,
    },
}

impl CaptchaDecision {
    fn hand_off(reason: HandOffReason, message: impl Into<String>) -> Self {
        Self::HandOff {
            reason,
            message: message.into(),
        }
    }

    /// The JSON-RPC result the host reads.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Solved { solution } => json!({ "solved": true, "solution": solution.as_str() }),
            Self::HandOff { reason, message } => {
                json!({ "solved": false, "reason": reason.as_str(), "message": message })
            }
        }
    }
}

/// The parameters of a `solveCaptcha` host request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
struct SolveParams {
    #[serde(rename = "type", default = "default_type")]
    kind: CaptchaType,
    #[serde(default)]
    site_key: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    image_base64: Option<String>,
    #[serde(rename = "pageUrl", default)]
    page_url: Option<String>,
}

fn default_type() -> CaptchaType {
    CaptchaType::Token
}

/// The configured provider and its configuration (`Ok(None)`: none, the
/// default), or why it is unavailable (a message that names no secret).
pub(crate) type ConfiguredProvider =
    std::result::Result<Option<(CaptchaSolverConfig, Arc<dyn CaptchaSolverProvider>)>, String>;

/// What [`decide`] needs from the run.
#[derive(Clone)]
pub(crate) struct CaptchaContext {
    /// The agent session the daemon's browser host runs for; `None` for a
    /// person's `ah browser` at the terminal.
    pub session_id: Option<String>,
    pub org_id: String,
    /// The daemon's database (grants; the ledger lives beside it).
    pub database: PathBuf,
    /// The profile's site modes; `None` refuses every site.
    pub site_policy: Option<agent_browser_profiles::SitePolicy>,
    /// The provider and its configuration; `Err` when the configuration is
    /// invalid or its secret unreadable (the message names no secret).
    pub provider: ConfiguredProvider,
}

impl std::fmt::Debug for CaptchaContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptchaContext")
            .field("session_id", &self.session_id)
            .field("org_id", &self.org_id)
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

/// The provider of this process's configuration: `[captcha-solver]` of the
/// layers that may name one, its secret read from the vault. `Ok(None)`: no
/// provider (the default).
pub(crate) fn configured_provider() -> ConfiguredProvider {
    let config = crate::config::load_config(None, None, None)
        .map_err(|error| format!("the configuration could not be loaded: {error:#}"))?;
    let layers = config.effective.layers();
    let resolved =
        ah_config_types::captcha_solver::resolve_captcha_solver(layers.iter().map(|layer| {
            (
                ah_config_types::policy_floor::ScopeRef::new(
                    layer.scope.tag.as_str(),
                    layer.scope.tier,
                ),
                &layer.document,
            )
        }))?;
    for ignored in &resolved.ignored {
        tracing::warn!(target: "ah_audit", event = "captcha_solver_config_ignored", "{ignored}");
    }
    let Some(config) = resolved.config else {
        return Ok(None);
    };
    let secret = match &config.credential {
        None => None,
        Some(reference) => {
            let dir = crate::agent::repo_llm_policy::process_credentials_config()
                .and_then(|c| c.storage_dir().map_err(anyhow::Error::from))
                .map_err(|error| format!("the credential store: {error:#}"))?;
            let resolver =
                ah_rest_server::endpoint_brokers::VaultEndpointCredentials::from_environment(dir);
            let secret = ah_rest_server::endpoint_brokers::EndpointCredentials::resolve(
                &resolver, reference,
            )?;
            let raw = Zeroizing::new(
                String::from_utf8(secret.expose().to_vec())
                    .map_err(|_| "the solver's credential is not text".to_string())?,
            );
            Some(Zeroizing::new(secret_value(&raw)))
        }
    };
    let provider: Arc<dyn CaptchaSolverProvider> = match config.adapter {
        CaptchaSolverAdapter::Http => Arc::new(
            HttpCaptchaProvider::new(
                &config.url,
                secret,
                Duration::from_secs(config.timeout_secs),
            )
            .map_err(|error| format!("{error:#}"))?,
        ),
    };
    Ok(Some((config, provider)))
}

/// The secret of a vault service credential: its `secret` field when the
/// payload is the JSON `ah credentials add` seals, else the text itself.
fn secret_value(raw: &str) -> String {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|value| value.get("secret").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| raw.to_string())
}

/// Audit a refusal and answer it.
fn refuse(
    context: &CaptchaContext,
    site: &str,
    attempt_id: &str,
    reason: HandOffReason,
    message: String,
) -> CaptchaDecision {
    tracing::warn!(
        target: "ah_audit",
        event = "captcha_solve_refused",
        attempt_id = %attempt_id,
        session_id = context.session_id.as_deref().unwrap_or("-"),
        site = %site,
        reason = reason.as_str(),
        detail = %message,
        "a captcha was not given to a solver; the person solves it"
    );
    CaptchaDecision::hand_off(reason, message)
}

/// Decide a `solveCaptcha` host request (module docs).
pub(crate) async fn decide(context: &CaptchaContext, params: &Value) -> CaptchaDecision {
    let attempt_id = format!("captcha-{}", uuid::Uuid::new_v4());
    let params: SolveParams = match serde_json::from_value(params.clone()) {
        Ok(params) => params,
        Err(error) => {
            return refuse(
                context,
                "-",
                &attempt_id,
                HandOffReason::Invalid,
                format!("ah.solveCaptcha: {error}"),
            );
        }
    };
    let (site, page_url) = crate::browser_handoff::page_site(params.page_url.as_deref());
    let invalid = |message: &str| {
        refuse(
            context,
            &site,
            &attempt_id,
            HandOffReason::Invalid,
            message.to_string(),
        )
    };
    if params
        .image_base64
        .as_ref()
        .is_some_and(|image| image.len() > MAX_IMAGE_BASE64_CHARS)
    {
        return invalid("the captcha image is too large");
    }
    if params.kind == CaptchaType::Image && params.image_base64.is_none() {
        return invalid("an image captcha needs its image");
    }

    // 1. The site's mode: only an `agent` site is solved.
    let mode =
        params
            .page_url
            .as_deref()
            .and_then(|raw| url::Url::parse(raw).ok())
            .and_then(|url| {
                context
                    .site_policy
                    .as_ref()
                    .and_then(|policy| policy.mode_for_url(&url))
                    .map(|m| m.mode)
            });
    if mode != Some(agent_browser_profiles::SiteMode::Agent) {
        return refuse(
            context,
            &site,
            &attempt_id,
            HandOffReason::SiteMode,
            format!(
                "the site's mode is {}; only an agent-mode site's captchas go to a solver",
                mode.map_or("unknown", |m| m.as_str())
            ),
        );
    }
    // 2. The session, from the daemon.
    let Some(session_id) = context.session_id.clone() else {
        return refuse(
            context,
            &site,
            &attempt_id,
            HandOffReason::NoSession,
            "a solver is used only for an agent session that holds the captcha capability"
                .to_string(),
        );
    };
    // 3. The provider.
    let (config, provider) = match &context.provider {
        Ok(Some(found)) => found.clone(),
        Ok(None) => {
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::NoProvider,
                "no captcha solver is configured".to_string(),
            );
        }
        Err(why) => {
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::ProviderUnavailable,
                format!("the captcha solver is unavailable: {why}"),
            );
        }
    };
    // 4. The session's own grant.
    let cover = match grant_cover(context, &session_id, &site, &attempt_id).await {
        Ok(cover) => cover,
        Err(error) => {
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::NoCapability,
                format!("the session's grants could not be read: {error:#}"),
            );
        }
    };
    use ah_rest_server::handlers::session_capabilities::CaptchaCover;
    let grant_id = match cover {
        CaptchaCover::Covered { grant_id } => grant_id,
        // The workspace policy settled it: its record carries the use and
        // the solve's audit (APR-AREQ9).
        CaptchaCover::CoveredByPolicy { policy_id, .. } => policy_id,
        CaptchaCover::Denied { reason } => {
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::NoCapability,
                reason,
            );
        }
        CaptchaCover::NotGranted => {
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::NoCapability,
                format!("the session holds no captcha capability for {site}"),
            );
        }
        CaptchaCover::HasCancelWindow {
            grant_id,
            window_seconds,
        } => {
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::CancelWindow,
                format!(
                    "the capability that covers the session's captcha ({grant_id}) has a cancel \
                     window of {window_seconds} s, which a captcha cannot wait for"
                ),
            );
        }
    };
    // 5. The monthly cap: check and reserve in one locked step.
    let ledger = SpendLedger::beside(&context.database);
    let reserved = {
        let ledger = ledger.clone();
        let config = config.clone();
        tokio::task::spawn_blocking(move || {
            ledger.reserve(
                &config.provider,
                &config.currency,
                config.monthly_cap_minor,
                config.max_cost_per_solve_minor,
                Utc::now(),
            )
        })
        .await
        .unwrap_or_else(|error| Err(ReserveError::Ledger(anyhow!("the ledger task: {error}"))))
    };
    let reservation = match reserved {
        Ok(reservation) => reservation,
        Err(ReserveError::CapReached {
            spent_minor,
            cap_minor,
        }) => {
            tracing::warn!(
                target: "ah_audit",
                event = "captcha_spend_cap_reached",
                attempt_id = %attempt_id,
                session_id = %session_id,
                provider = %config.provider,
                spent_minor,
                cap_minor,
                reserve_minor = config.max_cost_per_solve_minor,
                currency = %config.currency,
                "a captcha solver's monthly cap has no room for another solve"
            );
            record_on_grant(
                context,
                &grant_id,
                &attempt_id,
                "refused: the monthly cap is spent",
            )
            .await;
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::CapReached,
                format!(
                    "the solver's monthly cap is spent ({spent_minor} of {cap_minor} {} minor \
                     units)",
                    config.currency
                ),
            );
        }
        Err(ReserveError::Ledger(error)) => {
            record_on_grant(
                context,
                &grant_id,
                &attempt_id,
                "refused: the spend ledger failed",
            )
            .await;
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::ProviderUnavailable,
                format!("the spend ledger is unavailable: {error:#}"),
            );
        }
    };
    tracing::info!(
        target: "ah_audit",
        event = "captcha_solve_attempted",
        attempt_id = %attempt_id,
        session_id = %session_id,
        grant_id = %grant_id,
        provider = %config.provider,
        site = %site,
        page_url = %page_url,
        site_key = params.site_key.as_deref().unwrap_or("-"),
        reserved_minor = config.max_cost_per_solve_minor,
        "a captcha was sent to the solver"
    );
    let challenge = CaptchaChallenge {
        kind: params.kind,
        site: site.clone(),
        page_url,
        site_key: params.site_key,
        action: params.action,
        image_base64: params.image_base64,
    };
    let solved = provider.solve(&challenge).await;
    let cost = match &solved {
        Ok(answer) => Some(answer.cost_minor),
        Err(failure) => failure.cost_minor,
    };
    let settled = {
        let ledger = ledger.clone();
        let reservation = reservation.clone();
        tokio::task::spawn_blocking(move || ledger.settle(&reservation, cost)).await
    };
    if !matches!(settled, Ok(Ok(()))) {
        // The reservation stays counted: the ledger errs on spending less.
        tracing::warn!(attempt_id = %attempt_id, "could not settle a captcha solve's cost");
    }
    match solved {
        Ok(answer) => {
            tracing::info!(
                target: "ah_audit",
                event = "captcha_solved",
                attempt_id = %attempt_id,
                session_id = %session_id,
                grant_id = %grant_id,
                provider = %config.provider,
                site = %site,
                cost_minor = answer.cost_minor,
                currency = %config.currency,
                "a captcha solver solved a captcha"
            );
            record_on_grant(
                context,
                &grant_id,
                &attempt_id,
                &format!(
                    "solved by {} for {} {} minor units",
                    config.provider, answer.cost_minor, config.currency
                ),
            )
            .await;
            CaptchaDecision::Solved {
                solution: answer.solution,
            }
        }
        Err(failure) => {
            tracing::warn!(
                target: "ah_audit",
                event = "captcha_solve_failed",
                attempt_id = %attempt_id,
                session_id = %session_id,
                grant_id = %grant_id,
                provider = %config.provider,
                site = %site,
                cost_minor = ?failure.cost_minor,
                detail = %failure.message,
                "a captcha solver failed; the person solves the captcha"
            );
            record_on_grant(
                context,
                &grant_id,
                &attempt_id,
                &format!("the solver failed: {}", failure.message),
            )
            .await;
            CaptchaDecision::hand_off(
                HandOffReason::SolverFailed,
                format!("the captcha solver failed: {}", failure.message),
            )
        }
    }
}

/// The daemon's database, opened for one decision.
async fn open_database(context: &CaptchaContext) -> Result<ah_local_db::Database> {
    if !context.database.exists() {
        bail!(
            "there is no daemon database at {}",
            context.database.display()
        );
    }
    ah_local_db::Database::open_sqlite_path(&context.database, &ah_local_db::PoolConfig::default())
        .await
        .map_err(|error| anyhow!("opening the daemon database: {error}"))
}

fn tenant(context: &CaptchaContext) -> Result<ah_local_db::TenantContext> {
    Ok(ah_local_db::TenantContext::new(
        ah_local_db::TenantId::new(&context.org_id)
            .map_err(|error| anyhow!("the organization id: {error}"))?,
    ))
}

async fn grant_cover(
    context: &CaptchaContext,
    session_id: &str,
    site: &str,
    attempt_id: &str,
) -> Result<ah_rest_server::handlers::session_capabilities::CaptchaCover> {
    let database = open_database(context).await?;
    let tenant = tenant(context)?;
    // The registry the daemon's server resolves the policy under, built the
    // way the server builds it at start (from the connectors its Extension
    // store serves): the workspace policy and the organization cap may name
    // connector keys, and a cap key the registry does not know fails the cap
    // closed (APR-AREQ9). This process has no server state to borrow it from.
    let registry = ah_rest_server::handlers::connector_catalog::load_capability_registry()
        .await?
        .current();
    ah_rest_server::handlers::session_capabilities::reserve_captcha_cover(
        &database, &tenant, &registry, session_id, site, attempt_id,
    )
    .await
    .map_err(|error| anyhow!("{error}"))
}

async fn record_on_grant(context: &CaptchaContext, grant_id: &str, attempt_id: &str, detail: &str) {
    let (Ok(database), Ok(tenant)) = (open_database(context).await, tenant(context)) else {
        tracing::warn!(attempt_id = %attempt_id, "could not record a captcha solve on its grant");
        return;
    };
    ah_rest_server::handlers::session_capabilities::audit_captcha_use(
        &database, &tenant, grant_id, attempt_id, detail,
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ledger_reserves_within_the_cap_and_settles_the_reported_cost() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SpendLedger::beside(&dir.path().join("daemon.sqlite"));
        let now = Utc::now();
        let first = ledger.reserve("p", "USD", 300, 200, now).expect("room for one");
        ledger.settle(&first, Some(150)).unwrap();
        assert_eq!(
            ledger.spend("p", "USD", now).unwrap(),
            MonthSpend {
                spent_minor: 150,
                attempts: 1
            }
        );
        match ledger.reserve("p", "USD", 300, 200, now) {
            Err(ReserveError::CapReached {
                spent_minor: 150,
                cap_minor: 300,
            }) => {}
            other => panic!("past the cap: {other:?}"),
        }
        // Another provider, currency or month has its own spend.
        ledger.reserve("q", "USD", 300, 200, now).expect("another provider");
        ledger.reserve("p", "EUR", 300, 200, now).expect("another currency");
        let next_month = now + chrono::Duration::days(32);
        ledger.reserve("p", "USD", 300, 200, next_month).expect("next month");
        // An unknown cost leaves the reservation spent.
        let unknown = ledger.reserve("r", "USD", 300, 200, now).unwrap();
        ledger.settle(&unknown, None).unwrap();
        assert_eq!(ledger.spend("r", "USD", now).unwrap().spent_minor, 200);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join(SPEND_LEDGER_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn concurrent_reservations_never_pass_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("daemon.sqlite");
        let now = Utc::now();
        let granted: usize = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| {
                    let ledger = SpendLedger::beside(&database);
                    scope.spawn(move || ledger.reserve("p", "USD", 1000, 100, now).is_ok())
                })
                .collect();
            handles.into_iter().map(|h| usize::from(h.join().unwrap())).sum()
        });
        assert_eq!(granted, 10, "exactly the cap's worth of reservations");
        assert_eq!(
            SpendLedger::beside(&database).spend("p", "USD", now).unwrap().spent_minor,
            1000
        );
    }

    #[test]
    fn an_unreadable_ledger_refuses_rather_than_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(SPEND_LEDGER_FILE), b"not json").unwrap();
        let ledger = SpendLedger::beside(&dir.path().join("daemon.sqlite"));
        assert!(matches!(
            ledger.reserve("p", "USD", 1000, 100, Utc::now()),
            Err(ReserveError::Ledger(_))
        ));
    }

    /// A provider that must never be called.
    struct NeverCalled;

    #[async_trait]
    impl CaptchaSolverProvider for NeverCalled {
        async fn solve(
            &self,
            _challenge: &CaptchaChallenge,
        ) -> std::result::Result<ProviderAnswer, ProviderFailure> {
            panic!("the provider must not be called");
        }
    }

    fn context(dir: &Path, session: Option<&str>, modes: Value, provider: bool) -> CaptchaContext {
        let config = CaptchaSolverConfig {
            provider: "fixture".into(),
            adapter: CaptchaSolverAdapter::Http,
            url: "http://127.0.0.1:9/solve".into(),
            credential: None,
            currency: "USD".into(),
            monthly_cap_minor: 1000,
            max_cost_per_solve_minor: 100,
            timeout_secs: 5,
        };
        CaptchaContext {
            session_id: session.map(str::to_string),
            org_id: "default".into(),
            database: dir.join("daemon.sqlite"),
            site_policy: Some(
                agent_browser_profiles::SitePolicy::from_config(Some(&modes)).unwrap(),
            ),
            provider: Ok(provider.then(|| {
                (
                    config,
                    Arc::new(NeverCalled) as Arc<dyn CaptchaSolverProvider>,
                )
            })),
        }
    }

    fn reason(decision: &CaptchaDecision) -> &'static str {
        match decision {
            CaptchaDecision::HandOff { reason, .. } => reason.as_str(),
            CaptchaDecision::Solved { .. } => "solved",
        }
    }

    /// Before any grant is read: an operator-only or read-only site, a
    /// person's run (no session) and no provider all hand off, and nothing
    /// reaches a provider or the ledger.
    #[tokio::test]
    async fn site_modes_session_and_provider_are_checked_before_any_spend() {
        let dir = tempfile::tempdir().unwrap();
        let modes = json!({ "default": "agent", "sites": [
            { "site": "ops.example.invalid", "mode": "operator-only" },
            { "site": "ro.example.invalid", "mode": "read-only" },
        ] });
        let params = |host: &str| json!({ "type": "token", "site_key": "k", "pageUrl": format!("https://{host}/login?x=1") });
        for (label, ctx, host, expected) in [
            (
                "operator-only",
                context(dir.path(), Some("s"), modes.clone(), true),
                "ops.example.invalid",
                "site_mode",
            ),
            (
                "read-only",
                context(dir.path(), Some("s"), modes.clone(), true),
                "ro.example.invalid",
                "site_mode",
            ),
            (
                "no session",
                context(dir.path(), None, modes.clone(), true),
                "shop.example.invalid",
                "no_session",
            ),
            (
                "no provider",
                context(dir.path(), Some("s"), modes.clone(), false),
                "shop.example.invalid",
                "no_provider",
            ),
        ] {
            let decision = decide(&ctx, &params(host)).await;
            assert_eq!(reason(&decision), expected, "{label}");
        }
        assert!(
            !dir.path().join(SPEND_LEDGER_FILE).exists(),
            "nothing was reserved"
        );
        let decision = decide(
            &context(dir.path(), Some("s"), modes, true),
            &json!({ "type": "image", "pageUrl": "https://shop.example.invalid/" }),
        )
        .await;
        assert_eq!(reason(&decision), "invalid_request");
    }

    #[test]
    fn the_answer_never_names_the_secret_and_the_solution_is_not_in_debug() {
        let provider = HttpCaptchaProvider::new(
            "http://127.0.0.1:9/solve",
            Some(Zeroizing::new("s3cr3t-solver-key".into())),
            Duration::from_secs(1),
        )
        .unwrap();
        assert!(!format!("{provider:?}").contains("s3cr3t"));
        let answer = ProviderAnswer {
            solution: Zeroizing::new("tok-123".into()),
            cost_minor: 1,
        };
        assert!(!format!("{answer:?}").contains("tok-123"));
        assert_eq!(secret_value(r#"{"secret":"abc","name":"n"}"#), "abc");
        assert_eq!(secret_value("plain"), "plain");
    }
}
