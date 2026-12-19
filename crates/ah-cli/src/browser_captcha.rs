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
//! 3. to 5. the server that holds the session's grant (the daemon that
//!    started this helper) decides the rest in one call and reserves the
//!    solve (`ah_rest_server::captcha_ledger::reserve_solve`, through
//!    [`LedgerClient`]): a provider is configured in its layers and not
//!    suspended, the session holds the captcha capability for the site with
//!    no cancel window, and the month's spend leaves room under the
//!    organization's cap and the requesting user's, checked and reserved in
//!    one transaction on the ledger every daemon of the organization spends
//!    through. A server that cannot be reached refuses (`cap_unavailable`):
//!    nothing is spent unreserved. The provider's secret, if it names one,
//!    is read from this helper's vault.
//!
//! Then the provider is called once; the cost it reports settles the
//! reservation on the server, once ([`LedgerClient::settle`]). Otherwise the answer says why, and
//! the host hands the page to the person (`requestHumanAttention`, kind
//! `captcha`), as for any challenge (BRW-AREQ2).
//!
//! The provider's secret and the solution are never logged.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroizing;

/// The host-to-CLI request a script's `ah.solveCaptcha` sends.
pub(crate) const HOST_REQUEST_SOLVE_CAPTCHA: &str = "solveCaptcha";
/// How long one call to the ledger may take.
const LEDGER_CALL_TIMEOUT: Duration = Duration::from_secs(15);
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
// The ledger on the server
// ---------------------------------------------------------------------------

pub(crate) use ah_rest_server::captcha_ledger::{
    ReservationAnswer, ReservedProvider, SettlementAnswer,
};

/// The daemon's captcha ledger, as this helper reaches it: its URL
/// (`AH_CAPTCHA_LEDGER_URL`) and the id and key the daemon registered this
/// helper with, which attest every call (`ah_rest_server::captcha_ledger`).
#[derive(Clone)]
pub(crate) struct LedgerClient {
    url: String,
    helper_id: String,
    key: Arc<Zeroizing<Vec<u8>>>,
    org_id: String,
    session_id: String,
}

impl std::fmt::Debug for LedgerClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerClient")
            .field("url", &self.url)
            .field("helper_id", &self.helper_id)
            .finish_non_exhaustive()
    }
}

impl LedgerClient {
    /// A client of the ledger at `url` for `session_id` of `org_id`, its
    /// calls attested with `key` under registration `helper_id`.
    pub fn new(url: &str, helper_id: &str, key: &[u8], org_id: &str, session_id: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').to_string(),
            helper_id: helper_id.to_string(),
            key: Arc::new(Zeroizing::new(key.to_vec())),
            org_id: org_id.to_string(),
            session_id: session_id.to_string(),
        }
    }

    /// This helper's client: `None` outside a daemon-hosted run, or when the
    /// daemon gave it no ledger URL or registration.
    pub fn from_environment(org_id: &str, session_id: Option<&str>) -> Option<Self> {
        let url = std::env::var(ah_rest_server::captcha_ledger::LEDGER_URL_ENV).ok()?;
        let (id, key) = crate::browser_handoff::daemon_host_attestation_key()?;
        Some(Self::new(&url, id, key, org_id, session_id?))
    }

    async fn post<T: serde::de::DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        let body = serde_json::to_vec(body)?;
        let mac = ah_notification_routing::session_handoff::host_attestation(
            &self.key,
            &self.org_id,
            &self.session_id,
            &ah_rest_server::captcha_ledger::request_message(path, &body),
        );
        let client = reqwest::Client::builder()
            .timeout(LEDGER_CALL_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let response = client
            .post(format!("{}{path}", self.url))
            .header(
                ah_rest_server::captcha_ledger::HELPER_ID_HEADER,
                &self.helper_id,
            )
            .header(ah_rest_server::captcha_ledger::HELPER_MAC_HEADER, mac)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .with_context(|| format!("reaching the captcha ledger at {}", self.url))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            bail!(
                "the captcha ledger answered {status}: {}",
                text.chars().take(300).collect::<String>()
            );
        }
        response.json().await.context("reading the captcha ledger's answer")
    }

    /// Reserve a solve of `site` for attempt `attempt_id`.
    pub async fn reserve(&self, site: &str, attempt_id: &str) -> Result<ReservationAnswer> {
        self.post(
            ah_rest_server::captcha_ledger::RESERVATIONS_PATH,
            &json!({ "site": site, "attemptId": attempt_id }),
        )
        .await
    }

    /// Settle `reservation_id` with `cost_minor` (`None`: no report).
    pub async fn settle(
        &self,
        reservation_id: &str,
        cost_minor: Option<u64>,
        attempt_id: &str,
    ) -> Result<SettlementAnswer> {
        let mut body = json!({ "reservationId": reservation_id, "attemptId": attempt_id });
        if let Some(cost) = cost_minor {
            body["costMinor"] = json!(cost);
        }
        self.post(ah_rest_server::captcha_ledger::SETTLEMENTS_PATH, &body).await
    }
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
    /// The provider is suspended for the organization after an overcharge.
    ProviderSuspended,
    /// A monthly cap is spent.
    CapReached,
    /// The server's ledger could not be reached: nothing is spent
    /// unreserved.
    CapUnavailable,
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
            Self::ProviderSuspended => "provider_suspended",
            Self::CapReached => "cap_reached",
            Self::CapUnavailable => "cap_unavailable",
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

/// Builds the provider the server reserved a solve for, with its secret from
/// this helper's vault ([`provider_from_reservation`]; tests substitute a
/// fixture). `Err`: a message that names no secret.
pub(crate) type ProviderFactory = Arc<
    dyn Fn(&ReservedProvider) -> std::result::Result<Arc<dyn CaptchaSolverProvider>, String>
        + Send
        + Sync,
>;

/// What [`decide`] needs from the run.
#[derive(Clone)]
pub(crate) struct CaptchaContext {
    /// The agent session the daemon's browser host runs for; `None` for a
    /// person's `ah browser` at the terminal.
    pub session_id: Option<String>,
    pub org_id: String,
    /// The daemon's database (the grant's audit trail of each outcome).
    pub database: PathBuf,
    /// The profile's site modes; `None` refuses every site.
    pub site_policy: Option<agent_browser_profiles::SitePolicy>,
    /// The daemon's captcha ledger; `None`: it cannot be reached
    /// (`cap_unavailable`).
    pub ledger: Option<LedgerClient>,
    /// Builds the provider a reservation names.
    pub provider_for: ProviderFactory,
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

/// The provider a reservation names, as the server configures it, with its
/// secret (`credential = "vault:<name>"`) read from this helper's vault.
pub(crate) fn provider_from_reservation(
    reserved: &ReservedProvider,
) -> std::result::Result<Arc<dyn CaptchaSolverProvider>, String> {
    if reserved.adapter != "http" {
        return Err(format!(
            "the solver's adapter {} is not known here",
            reserved.adapter
        ));
    }
    let secret = match &reserved.credential {
        None => None,
        Some(name) => {
            let reference = ah_config_types::data_sources::endpoints::CredentialReference::parse(
                &format!("vault:{name}"),
            )
            .map_err(|why| format!("the solver's credential: {why}"))?;
            let dir = crate::agent::repo_llm_policy::process_credentials_config()
                .and_then(|c| c.storage_dir().map_err(anyhow::Error::from))
                .map_err(|error| format!("the credential store: {error:#}"))?;
            let resolver =
                ah_rest_server::endpoint_brokers::VaultEndpointCredentials::from_environment(dir);
            let secret = ah_rest_server::endpoint_brokers::EndpointCredentials::resolve(
                &resolver, &reference,
            )?;
            let raw = Zeroizing::new(
                String::from_utf8(secret.expose().to_vec())
                    .map_err(|_| "the solver's credential is not text".to_string())?,
            );
            Some(Zeroizing::new(secret_value(&raw)))
        }
    };
    Ok(Arc::new(
        HttpCaptchaProvider::new(
            &reserved.url,
            secret,
            Duration::from_secs(reserved.timeout_secs),
        )
        .map_err(|error| format!("{error:#}"))?,
    ))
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
    // 3. to 5. The server: the provider, the session's grant and the caps,
    // decided and reserved in one call.
    let Some(ledger) = context.ledger.clone() else {
        return refuse(
            context,
            &site,
            &attempt_id,
            HandOffReason::CapUnavailable,
            "the daemon's captcha ledger is not reachable from this run".to_string(),
        );
    };
    let answer = match ledger.reserve(&site, &attempt_id).await {
        Ok(answer) => answer,
        Err(error) => {
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::CapUnavailable,
                format!("the captcha ledger could not reserve the solve: {error:#}"),
            );
        }
    };
    let (reservation_id, grant_id, reserved) = match answer {
        ReservationAnswer::Reserved {
            reservation_id,
            grant_id,
            provider,
            ..
        } => (reservation_id, grant_id, provider),
        ReservationAnswer::Refused {
            reason, message, ..
        } => {
            let reason = match reason.as_str() {
                "no_provider" => HandOffReason::NoProvider,
                "provider_suspended" => HandOffReason::ProviderSuspended,
                "no_capability" => HandOffReason::NoCapability,
                "cancel_window" => HandOffReason::CancelWindow,
                "cap_reached" => HandOffReason::CapReached,
                "cap_unavailable" => HandOffReason::CapUnavailable,
                _ => HandOffReason::ProviderUnavailable,
            };
            return refuse(context, &site, &attempt_id, reason, message);
        }
    };
    let settle = |cost: Option<u64>| {
        let ledger = ledger.clone();
        let reservation_id = reservation_id.clone();
        let attempt_id = attempt_id.clone();
        async move {
            match ledger.settle(&reservation_id, cost, &attempt_id).await {
                Ok(answer) => Some(answer),
                Err(error) => {
                    // The reservation stays counted: the ledger errs on
                    // spending less.
                    tracing::warn!(
                        attempt_id = %attempt_id,
                        "could not settle a captcha solve's cost: {error:#}"
                    );
                    None
                }
            }
        }
    };
    let provider = match (context.provider_for)(&reserved) {
        Ok(provider) => provider,
        Err(why) => {
            // Not called: nothing was charged.
            settle(Some(0)).await;
            return refuse(
                context,
                &site,
                &attempt_id,
                HandOffReason::ProviderUnavailable,
                format!("the captcha solver is unavailable: {why}"),
            );
        }
    };
    tracing::info!(
        target: "ah_audit",
        event = "captcha_solve_attempted",
        attempt_id = %attempt_id,
        session_id = %session_id,
        grant_id = %grant_id,
        provider = %reserved.provider,
        site = %site,
        page_url = %page_url,
        site_key = params.site_key.as_deref().unwrap_or("-"),
        reserved_minor = reserved.max_cost_per_solve_minor,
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
    if settle(cost).await.is_some_and(|answer| answer.overcharged) {
        tracing::warn!(
            target: "ah_audit",
            event = "captcha_overcharged",
            attempt_id = %attempt_id,
            session_id = %session_id,
            provider = %reserved.provider,
            cost_minor = ?cost,
            max_cost_minor = reserved.max_cost_per_solve_minor,
            "a captcha solver charged more than max-cost-per-solve-minor; it is suspended for \
             the organization until an administrator re-enables it"
        );
    }
    match solved {
        Ok(answer) => {
            tracing::info!(
                target: "ah_audit",
                event = "captcha_solved",
                attempt_id = %attempt_id,
                session_id = %session_id,
                grant_id = %grant_id,
                provider = %reserved.provider,
                site = %site,
                cost_minor = answer.cost_minor,
                currency = %reserved.currency,
                "a captcha solver solved a captcha"
            );
            record_on_grant(
                context,
                &grant_id,
                &attempt_id,
                &format!(
                    "solved by {} for {} {} minor units",
                    reserved.provider, answer.cost_minor, reserved.currency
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
                provider = %reserved.provider,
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

// ---------------------------------------------------------------------------
// `ah browser captcha-solver`
// ---------------------------------------------------------------------------

/// `ah browser captcha-solver`.
#[derive(Debug, Clone, clap::Args)]
pub struct CaptchaSolverArgs {
    #[command(subcommand)]
    pub command: CaptchaSolverCommand,
}

/// The `captcha-solver` subcommands.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum CaptchaSolverCommand {
    /// Re-enable a provider an overcharge suspended for the organization
    /// (Browser-Command.md § "Solving a captcha", "Re-enabling a suspended
    /// provider"); needs the person's `org.change` grant
    Reenable {
        /// The provider's name, as `[captcha-solver] provider` names it
        provider: String,
        /// The month (`YYYY-MM`, UTC); this month when absent
        #[arg(long, value_name = "YYYY-MM")]
        month: Option<String>,
        /// Emit JSON
        #[arg(long)]
        json: bool,
    },
}

impl CaptchaSolverArgs {
    /// Run the subcommand against the local daemon, with the credential it
    /// mints for this command on its control socket.
    pub async fn run(self, global_json: bool) -> Result<()> {
        match self.command {
            CaptchaSolverCommand::Reenable {
                provider,
                month,
                json,
            } => {
                let client = crate::data_access_cmd::DaemonUiClient::connect().await?;
                let body = month.map(|month| json!({ "month": month }));
                let path = format!(
                    "/api/v1/captcha-solvers/{}/reenable",
                    urlencoding::encode(&provider)
                );
                let (status, answer) = client
                    .request(
                        reqwest::Method::POST,
                        &path,
                        body.as_ref().or(Some(&json!({}))),
                    )
                    .await?;
                if !status.is_success() {
                    bail!(
                        "{}",
                        answer
                            .get("detail")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("the daemon answered {status}"))
                    );
                }
                let mut out = std::io::stdout();
                if json || global_json {
                    writeln!(out, "{}", serde_json::to_string_pretty(&answer)?)?;
                } else {
                    writeln!(
                        out,
                        "re-enabled the captcha solver {provider} for {}",
                        answer["month"].as_str().unwrap_or("this month")
                    )?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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

    /// A run's context. `ledger`: a ledger URL nothing listens on (the
    /// server is down), or none at all.
    fn context(dir: &Path, session: Option<&str>, modes: Value, ledger: bool) -> CaptchaContext {
        CaptchaContext {
            session_id: session.map(str::to_string),
            org_id: "default".into(),
            database: dir.join("daemon.sqlite"),
            site_policy: Some(
                agent_browser_profiles::SitePolicy::from_config(Some(&modes)).unwrap(),
            ),
            ledger: ledger
                .then(|| LedgerClient::new("http://127.0.0.1:9", "0a", &[7; 32], "default", "s")),
            provider_for: Arc::new(|_| Ok(Arc::new(NeverCalled) as Arc<dyn CaptchaSolverProvider>)),
        }
    }

    fn reason(decision: &CaptchaDecision) -> &'static str {
        match decision {
            CaptchaDecision::HandOff { reason, .. } => reason.as_str(),
            CaptchaDecision::Solved { .. } => "solved",
        }
    }

    /// Before the server is asked: an operator-only or read-only site and a
    /// person's run (no session) hand off; a run whose ledger cannot be
    /// reached refuses `cap_unavailable`; none reaches a provider.
    #[tokio::test]
    async fn site_modes_session_and_ledger_are_checked_before_any_spend() {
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
                "no ledger",
                context(dir.path(), Some("s"), modes.clone(), false),
                "shop.example.invalid",
                "cap_unavailable",
            ),
            (
                "the server cannot be reached",
                context(dir.path(), Some("s"), modes.clone(), true),
                "shop.example.invalid",
                "cap_unavailable",
            ),
        ] {
            let decision = decide(&ctx, &params(host)).await;
            assert_eq!(reason(&decision), expected, "{label}");
        }
        let decision = decide(
            &context(dir.path(), Some("s"), modes, true),
            &json!({ "type": "image", "pageUrl": "https://shop.example.invalid/" }),
        )
        .await;
        assert_eq!(reason(&decision), "invalid_request");
    }

    fn agent_site() -> Value {
        json!({ "default": "agent", "sites": [] })
    }

    fn solve_params() -> Value {
        json!({ "type": "token", "site_key": "k", "pageUrl": "https://shop.example.invalid/login" })
    }

    /// AQ12: with the daemon's server stopped (nothing listens on the
    /// ledger's address), a solve is refused `cap_unavailable` and the
    /// provider is not called: nothing is spent unreserved.
    #[tokio::test]
    async fn captcha_reservation_refuses_when_the_server_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let stopped = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = stopped.local_addr().unwrap().port();
        drop(stopped);
        let mut ctx = context(dir.path(), Some("s"), agent_site(), false);
        ctx.ledger = Some(LedgerClient::new(
            &format!("http://127.0.0.1:{port}"),
            "0a",
            &[7; 32],
            "default",
            "s",
        ));
        let decision = decide(&ctx, &solve_params()).await;
        assert_eq!(reason(&decision), "cap_unavailable");
    }

    /// One HTTP answer `body` to the first request on a loopback port.
    async fn answer_once(body: Value) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = vec![0u8; 16 * 1024];
            let _ = stream.read(&mut buffer).await;
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        url
    }

    /// The server's refusal reaches the script as its reason, and the
    /// provider is not called: a suspended provider sends the page to the
    /// person (`provider_suspended`), as does a spent cap.
    #[tokio::test]
    async fn the_servers_refusal_hands_the_captcha_to_the_person() {
        let dir = tempfile::tempdir().unwrap();
        for (server_reason, expected) in [
            ("provider_suspended", "provider_suspended"),
            ("cap_reached", "cap_reached"),
            ("no_capability", "no_capability"),
            ("something_new", "provider_unavailable"),
        ] {
            let url = answer_once(json!({
                "outcome": "refused", "reason": server_reason, "message": "m"
            }))
            .await;
            let mut ctx = context(dir.path(), Some("s"), agent_site(), false);
            ctx.ledger = Some(LedgerClient::new(&url, "0a", &[7; 32], "default", "s"));
            let decision = decide(&ctx, &solve_params()).await;
            assert_eq!(reason(&decision), expected, "{server_reason}");
        }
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
