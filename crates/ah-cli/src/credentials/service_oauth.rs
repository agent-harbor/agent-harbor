// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OAuth2 acquisition for the department SaaS connectors (Department SaaS
//! Connectors M2): `ah credentials add --service <svc> --kind oauth_subscription`
//! for `quickbooks`, `xero`, `hubspot`, `salesforce`, `google-workspace`,
//! `google-analytics` and `docusign`.
//!
//! The flow ends in an [`OAuthBundle`] — `{ access_token, refresh_token,
//! expires_at, allowed_egress_hosts, … }` — which
//! [`super::service_credentials`] seals into `ah-vault` exactly like any other
//! service credential (own DEK under the RUK → UMK → identity → DEK envelope;
//! no new crypto). From then on the **refresh token lives only in the vault and
//! in the out-of-process broker**: the sandbox is given the placeholder
//! `ah_broker_ref:<svc>:<cred>`, and `ah-credential-broker` refreshes the access
//! token itself.
//!
//! # Two acquisition flows
//!
//! * **Authorization Code + PKCE** (RFC 7636, with a loopback redirect per
//!   RFC 8252 §7.3): the same primitives `ah login --browser` uses
//!   ([`crate::login::pkce`], [`crate::login::browser_flow`]); the code
//!   verifier never leaves this process.
//! * **Device Authorization Grant** (RFC 8628) for a host with no browser, for
//!   the providers that offer it (Google, Salesforce).
//!
//! # The operator prompt discipline
//!
//! Both flows need a human. [`plan_operator_prompt`] decides, *before any
//! network call*, where the prompt may be shown, and never lets the command
//! block headlessly: see [`PromptPlan`].
//!
//! # Provider profiles are configuration, not verified fact
//!
//! The endpoint URLs, default scopes and egress hosts in [`PROFILES`] are taken
//! from each provider's public OAuth documentation (linked on the entries) and
//! have **not** been exercised against the live providers: doing so needs a
//! registered OAuth application per provider, which has not been approved. The
//! tests drive the flows against local mock issuers only.
//!
//! # What is not here
//!
//! The provider profiles, the sealed bundle and the token-endpoint client are
//! `ah_credentials::service_oauth`, re-exported below under their old paths:
//! the egress broker's binding load refreshes a bundle with them, and that load
//! is not the CLI's alone (Department SaaS Connectors M8, slice E1). Only the
//! interactive acquisition and the operator prompt discipline are this
//! module's own.

use std::fmt;
use std::io::Write;
use std::time::{Duration, Instant};

use ah_domain_types::egress_host::validate_egress_host;
use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::Value;
use tokio::net::TcpListener;

pub use ah_credentials::service_oauth::{
    ClientAuth, DeviceDialect, OAUTH_BUNDLE_SCHEMA, OAuthBundle, PROFILES, ProviderProfile,
    TokenAnswer, TokenRequestFailure, now_unix, profile_for, refresh_access_token, url_host,
    validate_endpoint_url,
};
use ah_credentials::service_oauth::{http_client, parse_expires_in, token_request};

use crate::login::browser_flow::{
    BrowserOpener, CALLBACK_TIMEOUT, accept_callback, percent_encode,
};
use crate::login::pkce::PkcePair;

/// The environment variable the OAuth client secret may be supplied in (the
/// flag form leaves it in shell history and `ps`).
pub const OAUTH_CLIENT_SECRET_ENV: &str = "AH_OAUTH_CLIENT_SECRET";

/// The longest the operator has to complete a device-code sign-in (RFC 8628
/// §3.2 `expires_in` is the issuer's own bound; this caps a hostile one).
pub const DEVICE_MAX_WAIT: Duration = Duration::from_secs(15 * 60);

// ---------------------------------------------------------------------------
// The operator prompt discipline
// ---------------------------------------------------------------------------

/// The facts [`plan_operator_prompt`] decides from, read from the process
/// environment by [`OperatorEnv::from_process`] and constructed directly by
/// tests.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OperatorEnv {
    /// `$TMUX` is set: this process runs inside a tmux session.
    pub in_tmux: bool,
    /// `$TMUX_PANE`, when set: the pane this process runs in.
    pub tmux_pane: Option<String>,
    /// Standard input is a terminal: a human is attached to this pane.
    pub stdin_is_tty: bool,
    /// A graphical session or an explicit browser opener is available.
    pub browser_available: bool,
}

impl OperatorEnv {
    /// Read the environment of this process.
    pub fn from_process() -> Self {
        use std::io::IsTerminal as _;
        Self {
            in_tmux: std::env::var_os("TMUX").is_some_and(|v| !v.is_empty()),
            tmux_pane: std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty()),
            stdin_is_tty: std::io::stdin().is_terminal(),
            browser_available: crate::login::pkce::browser_present(),
        }
    }
}

/// The acquisition flow the operator asked for, or the default.
#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
pub enum OAuthFlow {
    /// Authorization Code + PKCE through a browser and a loopback redirect.
    Pkce,
    /// RFC 8628 device authorization: a code typed at the provider's page.
    DeviceCode,
}

/// Where the interactive part of an acquisition may run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PromptPlan {
    /// A human is attached to this terminal: prompt on stderr and, for PKCE,
    /// open the browser.
    Inline {
        /// The flow that will run.
        flow: OAuthFlow,
        /// Whether to launch a browser (false: print the URL only).
        open_browser: bool,
    },
    /// Nobody is attached (the command was started by an agent or a script),
    /// inside a tmux session. Blocking here would hang the caller's tool call
    /// on a prompt nobody can see, so the command **does not start**: it
    /// returns [`OperatorPromptRequired`] naming the one command the operator
    /// runs in a new split of their own window. The agent's pane never sees, and
    /// never waits on, the credential prompt.
    OperatorSplit {
        /// The pane to split (`$TMUX_PANE`), if known.
        pane: Option<String>,
    },
    /// Nobody is attached and there is no tmux to hand the prompt to.
    NoOperator,
}

/// The typed refusal for [`PromptPlan::OperatorSplit`] and
/// [`PromptPlan::NoOperator`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperatorPromptRequired {
    /// A stable id: `operator_prompt_required_tmux` or `operator_prompt_required`.
    pub id: &'static str,
    /// What the operator should do.
    pub advice: String,
}

impl fmt::Display for OperatorPromptRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.id, self.advice)
    }
}

impl std::error::Error for OperatorPromptRequired {}

/// Decide where the OAuth prompt may run. Pure, so every row is a test.
///
/// 1. **A terminal is attached (`stdin` is a TTY):** run inline, even inside
///    tmux. Under `$TMUX` the flow still never writes the prompt to stdout
///    (see [`write_operator_prompt`]).
/// 2. **No terminal, `$TMUX` set:** refuse, with the command for a new split
///    ([`PromptPlan::OperatorSplit`]).
/// 3. **No terminal, no tmux:** refuse ([`PromptPlan::NoOperator`]).
///
/// An explicit `flow` of `Pkce` with no browser available degrades to printing
/// the URL (inline) rather than failing: the operator can open it anywhere.
pub fn plan_operator_prompt(env: &OperatorEnv, flow: Option<OAuthFlow>) -> PromptPlan {
    if env.stdin_is_tty {
        let flow = flow.unwrap_or(if env.browser_available {
            OAuthFlow::Pkce
        } else {
            OAuthFlow::DeviceCode
        });
        return PromptPlan::Inline {
            flow,
            open_browser: flow == OAuthFlow::Pkce && env.browser_available,
        };
    }
    if env.in_tmux {
        return PromptPlan::OperatorSplit {
            pane: env.tmux_pane.clone(),
        };
    }
    PromptPlan::NoOperator
}

/// Quote one word for a POSIX shell: left bare when it has only characters no
/// shell treats specially, else single-quoted with each embedded `'` written as
/// `'\''`.
///
/// The operator is told to paste a command line built from flags an agent
/// chose (`--client-id`, `--scope`, a pane id), so an unquoted value would let
/// a hostile agent hand the operator a command that does more than it says.
pub fn shell_quote(word: &str) -> String {
    let safe = !word.is_empty()
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-./:=@%+,".contains(&b));
    if safe {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// The refusal to return for a plan that cannot run.
///
/// `command` is the command line for the operator to run, already quoted word
/// by word with [`shell_quote`]; in the tmux advice it is quoted once more, as
/// the single argument `tmux split-window` takes.
pub fn operator_prompt_refusal(plan: &PromptPlan, command: &str) -> Option<OperatorPromptRequired> {
    match plan {
        PromptPlan::Inline { .. } => None,
        PromptPlan::OperatorSplit { pane } => {
            let target =
                pane.as_deref().map(|p| format!(" -t {}", shell_quote(p))).unwrap_or_default();
            Some(OperatorPromptRequired {
                id: "operator_prompt_required_tmux",
                advice: format!(
                    "this command needs a human to sign in at the provider and was started \
                     without a terminal, inside tmux. Not waiting for a prompt nobody can see. \
                     In your own tmux window run: tmux split-window -h{target} {}",
                    shell_quote(command)
                ),
            })
        }
        PromptPlan::NoOperator => Some(OperatorPromptRequired {
            id: "operator_prompt_required",
            advice: format!(
                "this command needs a human to sign in at the provider and no terminal is \
                 attached. Run it from a terminal: {command}"
            ),
        }),
    }
}

/// Write an operator-facing prompt (an authorization URL, a device code).
///
/// Always to `prompt` (stderr in production), never stdout: stdout is the
/// command's result channel, which an agent tool captures and `--json`
/// consumers parse. A device user code and an authorization URL are not
/// secrets, but the discipline is that nothing credential-related is routed
/// through the result channel.
pub fn write_operator_prompt(prompt: &mut impl Write, text: &str) -> Result<()> {
    writeln!(prompt, "{text}")?;
    prompt.flush()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Token endpoint client
// ---------------------------------------------------------------------------

/// Parameters of one acquisition.
#[derive(Clone)]
pub struct AcquireParams {
    /// The OAuth client id of the application registered with the provider.
    pub client_id: String,
    /// The OAuth client secret, for confidential clients.
    pub client_secret: Option<String>,
    /// Scopes, or empty for the profile's defaults.
    pub scopes: Vec<String>,
    /// Extra exact egress hosts (the per-tenant API host).
    pub extra_egress_hosts: Vec<String>,
    /// A fixed loopback port for the PKCE redirect, for providers that require
    /// the redirect URI to be registered exactly (`None`: any free port).
    pub redirect_port: Option<u16>,
}

impl fmt::Debug for AcquireParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcquireParams")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "«redacted»"),
            )
            .field("scopes", &self.scopes)
            .field("extra_egress_hosts", &self.extra_egress_hosts)
            .field("redirect_port", &self.redirect_port)
            .finish()
    }
}

/// Where a flow talks to: a profile's endpoints, or a test issuer's.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// Authorization endpoint.
    pub authorize_url: String,
    /// Token endpoint.
    pub token_url: String,
    /// Device-authorization endpoint and dialect.
    pub device: Option<(String, DeviceDialect)>,
}

impl Endpoints {
    /// The profile's own endpoints.
    pub fn of(profile: &ProviderProfile) -> Self {
        Self {
            authorize_url: profile.authorize_url.to_string(),
            token_url: profile.token_url.to_string(),
            device: profile.device_url.map(|(url, dialect)| (url.to_string(), dialect)),
        }
    }
}

fn scopes_or_default(profile: &ProviderProfile, params: &AcquireParams) -> Vec<String> {
    if params.scopes.is_empty() {
        profile.default_scopes.iter().map(ToString::to_string).collect()
    } else {
        params.scopes.clone()
    }
}

/// Assemble the bundle after a successful token answer, applying the egress
/// host rules.
fn finish_bundle(
    profile: &ProviderProfile,
    endpoints: &Endpoints,
    params: &AcquireParams,
    answer: &TokenAnswer,
    realm_id: Option<String>,
    now: u64,
) -> Result<OAuthBundle> {
    let mut hosts: Vec<String> =
        profile.default_egress_hosts.iter().map(ToString::to_string).collect();
    for extra in &params.extra_egress_hosts {
        validate_egress_host(extra)
            .map_err(|reason| anyhow!("--egress-host {extra:?} {reason}"))?;
        if !hosts.contains(extra) {
            hosts.push(extra.clone());
        }
    }
    if hosts.is_empty() {
        let hint = profile.tenant_host_hint.unwrap_or("this provider's API host is per tenant");
        bail!(
            "{} needs the API host to release the token to: {hint}. Pass it with \
             --egress-host <HOST> (an exact host name, never a wildcard)",
            profile.service
        );
    }
    let bundle = OAuthBundle {
        schema: OAUTH_BUNDLE_SCHEMA.to_string(),
        access_token: answer.access_token.clone(),
        refresh_token: answer.refresh_token.clone(),
        expires_at: answer.expires_in.map(|secs| now.saturating_add(secs)),
        allowed_egress_hosts: hosts,
        token_url: endpoints.token_url.clone(),
        client_id: params.client_id.clone(),
        client_secret: params.client_secret.clone(),
        client_auth: profile.client_auth.as_str().to_string(),
        scopes: scopes_or_default(profile, params),
        realm_id,
    };
    bundle.validate()?;
    Ok(bundle)
}

// ---------------------------------------------------------------------------
// Authorization Code + PKCE
// ---------------------------------------------------------------------------

/// Build the authorization URL for the PKCE flow.
pub fn build_authorize_url(
    profile: &ProviderProfile,
    endpoints: &Endpoints,
    params: &AcquireParams,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
) -> String {
    let scope = scopes_or_default(profile, params).join(" ");
    let mut url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}\
         &code_challenge={}&code_challenge_method=S256",
        endpoints.authorize_url,
        percent_encode(&params.client_id),
        percent_encode(redirect_uri),
        percent_encode(&scope),
        percent_encode(state),
        percent_encode(challenge),
    );
    for (key, value) in profile.extra_authorize_params {
        url.push_str(&format!(
            "&{}={}",
            percent_encode(key),
            percent_encode(value)
        ));
    }
    url
}

/// Run Authorization Code + PKCE to completion and return the bundle.
///
/// `opener` is how the authorization URL reaches a browser (`None`: only print
/// it). The prompt goes to `prompt`, never to stdout.
pub async fn acquire_pkce(
    profile: &ProviderProfile,
    endpoints: &Endpoints,
    params: &AcquireParams,
    prompt: &mut impl Write,
    opener: Option<&dyn BrowserOpener>,
) -> Result<OAuthBundle> {
    validate_endpoint_url(&endpoints.authorize_url, "authorization endpoint")?;
    validate_endpoint_url(&endpoints.token_url, "token endpoint")?;
    let pkce = PkcePair::generate();
    let state = PkcePair::generate().verifier;
    let listener = TcpListener::bind(("127.0.0.1", params.redirect_port.unwrap_or(0)))
        .await
        .context("bind loopback redirect listener (is --redirect-port already in use?)")?;
    let port = listener.local_addr().context("loopback listener address")?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");
    let authorize_url = build_authorize_url(
        profile,
        endpoints,
        params,
        &redirect_uri,
        &state,
        &pkce.challenge,
    );
    write_operator_prompt(
        prompt,
        &format!(
            "Sign in to {} to let Agent Harbor read it. Open this URL in a browser if one does \
             not open by itself (continue only if you started this yourself):\n{authorize_url}",
            profile.service
        ),
    )?;
    if let Some(opener) = opener {
        // A failed launch is not fatal: the URL was printed.
        if let Err(error) = opener.open(&authorize_url) {
            write_operator_prompt(prompt, &format!("(could not launch a browser: {error})"))?;
        }
    }
    let callback = tokio::time::timeout(CALLBACK_TIMEOUT, accept_callback(&listener))
        .await
        .map_err(|_| {
            anyhow!("timed out waiting for the browser to complete sign-in; nothing was stored")
        })??;
    if callback.state.as_deref() != Some(state.as_str()) {
        bail!("authorization callback `state` did not match; aborting (possible CSRF)");
    }
    let answer = token_request(
        &endpoints.token_url,
        &[
            ("grant_type", "authorization_code"),
            ("code", callback.code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("code_verifier", pkce.verifier.as_str()),
        ],
        &params.client_id,
        params.client_secret.as_deref(),
        profile.client_auth,
    )
    .await
    .map_err(|failure| {
        anyhow!("the token endpoint did not issue a token ({failure:?}); nothing was stored")
    })?;
    let realm_id = callback.params.get("realmId").cloned();
    finish_bundle(profile, endpoints, params, &answer, realm_id, now_unix())
}

// ---------------------------------------------------------------------------
// Device Authorization Grant
// ---------------------------------------------------------------------------

/// Run the device-authorization grant and return the bundle. Polls at the
/// issuer's interval (clamped to 1..=60 s), honours `slow_down`, and gives up
/// after `max_wait`.
pub async fn acquire_device_code(
    profile: &ProviderProfile,
    endpoints: &Endpoints,
    params: &AcquireParams,
    prompt: &mut impl Write,
    max_wait: Duration,
) -> Result<OAuthBundle> {
    let (device_url, dialect) = endpoints.device.clone().ok_or_else(|| {
        anyhow!(
            "{} does not offer the device-code flow; use --oauth-flow pkce on a machine with a \
             browser",
            profile.service
        )
    })?;
    validate_endpoint_url(&device_url, "device authorization endpoint")?;
    validate_endpoint_url(&endpoints.token_url, "token endpoint")?;
    let client = http_client()?;
    let scope = scopes_or_default(profile, params).join(" ");
    let mut form: Vec<(&str, &str)> = vec![
        ("client_id", params.client_id.as_str()),
        ("scope", scope.as_str()),
    ];
    if dialect == DeviceDialect::Salesforce {
        form.push(("response_type", "device_code"));
    }
    let response = client
        .post(&device_url)
        .header("accept", "application/json")
        .form(&form)
        .send()
        .await
        .context("request a device code")?;
    if !response.status().is_success() {
        bail!(
            "the device-code request was refused (HTTP {})",
            response.status().as_u16()
        );
    }
    let answer: Value = response.json().await.context("read the device-code answer")?;
    let field = |name: &str| answer.get(name).and_then(Value::as_str).map(str::to_string);
    let device_code =
        field("device_code").ok_or_else(|| anyhow!("the device-code answer has no device_code"))?;
    let user_code =
        field("user_code").ok_or_else(|| anyhow!("the device-code answer has no user_code"))?;
    let verification = field("verification_uri")
        .or_else(|| field("verification_url"))
        .ok_or_else(|| anyhow!("the device-code answer has no verification_uri"))?;
    let mut interval = parse_expires_in(answer.get("interval")).unwrap_or(5).clamp(1, 60);
    let issuer_wait = parse_expires_in(answer.get("expires_in")).map(Duration::from_secs);
    let deadline = Instant::now() + issuer_wait.map_or(max_wait, |w| w.min(max_wait));
    write_operator_prompt(
        prompt,
        &format!(
            "To sign in to {}, open {verification} on any device and enter the code {user_code}. \
             Continue only if you started this yourself.",
            profile.service
        ),
    )?;
    let grant = match dialect {
        DeviceDialect::Rfc8628 => "urn:ietf:params:oauth:grant-type:device_code",
        DeviceDialect::Salesforce => "device",
    };
    let code_field = match dialect {
        DeviceDialect::Rfc8628 => "device_code",
        DeviceDialect::Salesforce => "code",
    };
    loop {
        match token_request(
            &endpoints.token_url,
            &[("grant_type", grant), (code_field, device_code.as_str())],
            &params.client_id,
            params.client_secret.as_deref(),
            profile.client_auth,
        )
        .await
        {
            Ok(answer) => {
                return finish_bundle(profile, endpoints, params, &answer, None, now_unix());
            }
            Err(TokenRequestFailure::Pending) => {}
            Err(TokenRequestFailure::SlowDown) => interval = (interval + 5).min(60),
            Err(failure) => {
                bail!("the device-code sign-in failed ({failure:?}); nothing was stored")
            }
        }
        if Instant::now() >= deadline {
            bail!("the code was not confirmed in time; nothing was stored");
        }
        tokio::time::sleep(Duration::from_secs(interval)).await;
    }
}

/// Parse `--secret-file` / `AH_SERVICE_SECRET` content as a bundle when the
/// service is an OAuth connector, so a bundle obtained elsewhere can be
/// imported without a browser.
pub fn bundle_from_secret_text(text: &str) -> Result<OAuthBundle> {
    OAuthBundle::from_json(text.trim())
}

/// A map from `--egress-host` flags to the validated list, de-duplicated.
pub fn collect_egress_hosts(flags: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for host in flags {
        validate_egress_host(host).map_err(|reason| anyhow!("--egress-host {host:?} {reason}"))?;
        if !out.contains(host) {
            out.push(host.clone());
        }
    }
    Ok(out)
}

/// Whether `name` can be one component of a broker placeholder
/// (`ah_broker_ref:<svc>:<cred>`): 1 to 64 ASCII letters, digits, `_` or `-`.
/// The rule is `ah_domain_types::egress_host::is_valid_broker_ref_component`,
/// the one the broker parses placeholders with and the manifest validator
/// checks a connector's declared `service` with; it lives in a crate that
/// builds on Windows, where acquisition must compile and the Unix-only broker
/// does not.
pub fn is_valid_ref_component(name: &str) -> bool {
    ah_domain_types::egress_host::is_valid_broker_ref_component(name)
}

/// The OAuth acquisition options of `ah credentials add|import --service`,
/// flattened into both commands so that clap builds them in a frame of their
/// own (see the comment on `CredentialCommands`).
#[derive(Debug, Clone, Default, clap::Args)]
pub struct OAuthAcquireArgs {
    /// With an OAuth connector `--service` (quickbooks, xero, hubspot,
    /// salesforce, google-workspace, google-analytics, docusign) and
    /// `--kind oauth_subscription`: how to sign in. `pkce` opens a browser and
    /// listens on a loopback redirect; `device-code` prints a code to enter at
    /// the provider (Google and Salesforce only). Default: `pkce` when a
    /// browser is available, else `device-code`.
    #[arg(long, value_enum)]
    pub oauth_flow: Option<OAuthFlow>,
    /// The OAuth client id of the application you registered with the provider.
    #[arg(long, value_name = "ID")]
    pub client_id: Option<String>,
    /// The OAuth client secret, for a confidential application. Prefer the
    /// `AH_OAUTH_CLIENT_SECRET` environment variable: a flag value stays in
    /// shell history and the process list.
    #[arg(
        long,
        value_name = "SECRET",
        env = "AH_OAUTH_CLIENT_SECRET",
        hide_env_values = true
    )]
    pub client_secret: Option<String>,
    /// An exact API host the token may be sent to, in addition to the
    /// provider's own (repeatable). Required for Salesforce (your My Domain
    /// host) and DocuSign (your account's base URI host). Never a wildcard.
    #[arg(long = "egress-host", value_name = "HOST")]
    pub egress_hosts: Vec<String>,
    /// An OAuth scope to request, replacing the provider's read-only defaults
    /// (repeatable).
    #[arg(long = "scope", value_name = "SCOPE")]
    pub scopes: Vec<String>,
    /// A fixed loopback port for the PKCE redirect URI
    /// (`http://127.0.0.1:<PORT>/callback`), for providers that require the
    /// redirect URI to be registered exactly (QuickBooks, Xero). Default: any
    /// free port.
    #[arg(long, value_name = "PORT")]
    pub redirect_port: Option<u16>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(in_tmux: bool, tty: bool, browser: bool) -> OperatorEnv {
        OperatorEnv {
            in_tmux,
            tmux_pane: in_tmux.then(|| "%7".to_string()),
            stdin_is_tty: tty,
            browser_available: browser,
        }
    }

    #[test]
    fn every_profile_obeys_the_manifest_host_rule_and_is_https() {
        assert_eq!(PROFILES.len(), 7);
        let names: Vec<&str> = PROFILES.iter().map(|p| p.service).collect();
        assert_eq!(
            names,
            [
                "quickbooks",
                "xero",
                "hubspot",
                "salesforce",
                "google-workspace",
                "google-analytics",
                "docusign"
            ]
        );
        for profile in PROFILES {
            for url in [profile.authorize_url, profile.token_url] {
                let parsed = url::Url::parse(url).unwrap();
                assert_eq!(parsed.scheme(), "https", "{}: {url}", profile.service);
            }
            if let Some((device, _)) = profile.device_url {
                assert_eq!(url::Url::parse(device).unwrap().scheme(), "https");
            }
            for host in profile.default_egress_hosts {
                validate_egress_host(host)
                    .unwrap_or_else(|e| panic!("{}: {host} {e}", profile.service));
            }
            // A provider with no default API host must say why it needs one.
            assert_eq!(
                profile.default_egress_hosts.is_empty(),
                profile.tenant_host_hint.is_some(),
                "{}",
                profile.service
            );
            assert!(!profile.default_scopes.is_empty(), "{}", profile.service);
            assert!(profile.docs.starts_with("https://"));
            // The token host is a single exact host the broker can allowlist.
            let token_host = url_host(profile.token_url).unwrap();
            validate_egress_host(&token_host).unwrap();
            assert_eq!(
                profile_for(profile.service).unwrap().service,
                profile.service
            );
        }
        assert!(
            profile_for("stripe").is_none(),
            "an api_key service is not an OAuth connector"
        );
    }

    #[test]
    fn the_bundle_round_trips_through_the_payload_and_never_prints_a_secret() {
        let bundle = OAuthBundle {
            schema: OAUTH_BUNDLE_SCHEMA.to_string(),
            access_token: "ACCESS-DUMMY".to_string(),
            refresh_token: Some("REFRESH-DUMMY".to_string()),
            expires_at: Some(1234),
            allowed_egress_hosts: vec!["quickbooks.api.intuit.com".to_string()],
            token_url: "https://oauth.platform.intuit.com/oauth2/v1/tokens/bearer".to_string(),
            client_id: "client".to_string(),
            client_secret: Some("CLIENT-SECRET-DUMMY".to_string()),
            client_auth: "basic".to_string(),
            scopes: vec!["com.intuit.quickbooks.accounting".to_string()],
            realm_id: Some("9130".to_string()),
        };
        bundle.validate().unwrap();
        let rendered = format!(
            "{bundle:?} {:?}",
            AcquireParams {
                client_id: "c".into(),
                client_secret: Some("CLIENT-SECRET-DUMMY".into()),
                scopes: vec![],
                extra_egress_hosts: vec![],
                redirect_port: None,
            }
        );
        for secret in ["ACCESS-DUMMY", "REFRESH-DUMMY", "CLIENT-SECRET-DUMMY"] {
            assert!(
                !rendered.contains(secret),
                "{secret} leaked into {rendered}"
            );
        }
        let payload = serde_json::json!({
            "name": "qbo-oauth", "service": "quickbooks", "kind": "oauth_subscription",
            "secret": bundle.access_token, "oauth": bundle.to_payload_object(),
        });
        // The access token is the credential's `secret`; the refresh token is
        // only inside `oauth`.
        assert!(payload["oauth"].get("access_token").is_none());
        assert_eq!(OAuthBundle::from_payload(&payload).unwrap(), bundle);
        // A tampered bundle fails validation instead of widening the allowlist.
        for mutate in [
            (|b: &mut OAuthBundle| b.allowed_egress_hosts = vec!["*.intuit.com".into()])
                as fn(&mut OAuthBundle),
            |b| b.allowed_egress_hosts = vec![],
            |b| b.allowed_egress_hosts = vec!["QuickBooks.api.intuit.com".into()],
            |b| b.token_url = "http://oauth.platform.intuit.com/x".into(),
            |b| b.token_url = "https://user@oauth.platform.intuit.com/x".into(),
            |b| b.schema = "other".into(),
            |b| b.client_auth = "digest".into(),
            |b| {
                b.access_token.clear();
                b.refresh_token = None;
            },
            |b| b.client_id = " ".into(),
        ] {
            let mut copy = bundle.clone();
            mutate(&mut copy);
            assert!(copy.validate().is_err(), "{copy:?}");
        }
        // Unknown fields are refused, not ignored.
        let mut object = bundle.to_payload_object();
        object["extra"] = Value::Bool(true);
        let tampered = serde_json::json!({"secret": "a", "oauth": object});
        assert!(OAuthBundle::from_payload(&tampered).is_err());
    }

    #[test]
    fn the_operator_prompt_plan_never_blocks_headlessly() {
        // (in_tmux, tty, browser) -> plan
        use OAuthFlow::{DeviceCode, Pkce};
        let inline = |flow, open| PromptPlan::Inline {
            flow,
            open_browser: open,
        };
        assert_eq!(
            plan_operator_prompt(&env(false, true, true), None),
            inline(Pkce, true)
        );
        assert_eq!(
            plan_operator_prompt(&env(false, true, false), None),
            inline(DeviceCode, false)
        );
        // A terminal inside tmux is still an operator: run inline.
        assert_eq!(
            plan_operator_prompt(&env(true, true, true), None),
            inline(Pkce, true)
        );
        // An explicit PKCE with no browser prints the URL instead of failing.
        assert_eq!(
            plan_operator_prompt(&env(false, true, false), Some(Pkce)),
            inline(Pkce, false)
        );
        assert_eq!(
            plan_operator_prompt(&env(false, true, true), Some(DeviceCode)),
            inline(DeviceCode, false)
        );
        // No terminal: never start. Under tmux, hand the prompt to a split.
        assert_eq!(
            plan_operator_prompt(&env(true, false, true), None),
            PromptPlan::OperatorSplit {
                pane: Some("%7".into())
            }
        );
        assert_eq!(
            plan_operator_prompt(&env(false, false, true), None),
            PromptPlan::NoOperator
        );

        let command = "ah credentials add --service quickbooks --credential qbo-oauth --kind oauth_subscription";
        let split = operator_prompt_refusal(
            &plan_operator_prompt(&env(true, false, true), None),
            command,
        )
        .unwrap();
        assert_eq!(split.id, "operator_prompt_required_tmux");
        assert!(
            split.advice.contains("tmux split-window -h -t %7"),
            "{}",
            split.advice
        );
        assert!(split.advice.contains(command));
        let none = operator_prompt_refusal(&PromptPlan::NoOperator, command).unwrap();
        assert_eq!(none.id, "operator_prompt_required");
        assert!(operator_prompt_refusal(&inline(Pkce, true), command).is_none());
    }

    #[test]
    fn egress_host_flags_follow_the_manifest_rule() {
        assert_eq!(
            collect_egress_hosts(&[
                "acme.my.salesforce.com".into(),
                "acme.my.salesforce.com".into()
            ])
            .unwrap(),
            vec!["acme.my.salesforce.com".to_string()]
        );
        for bad in [
            "*.my.salesforce.com",
            "https://acme.my.salesforce.com",
            "Acme.my.salesforce.com",
            "acme",
            "1.2.3.4",
        ] {
            assert!(collect_egress_hosts(&[bad.to_string()]).is_err(), "{bad}");
        }
    }

    #[test]
    fn endpoint_urls_must_be_https_without_userinfo() {
        assert!(validate_endpoint_url("https://oauth2.googleapis.com/token", "t").is_ok());
        for bad in [
            "http://oauth2.googleapis.com/token",
            "https://u:p@oauth2.googleapis.com/",
            "ftp://x.example/",
            "nonsense",
        ] {
            assert!(validate_endpoint_url(bad, "t").is_err(), "{bad}");
        }
        assert_eq!(
            validate_endpoint_url("http://127.0.0.1:9/token", "t").is_ok(),
            cfg!(debug_assertions)
        );
        assert!(validate_endpoint_url("http://evil.example/token", "t").is_err());
    }
}
