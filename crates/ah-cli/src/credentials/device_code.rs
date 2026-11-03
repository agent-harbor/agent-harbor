// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials mint --provider codex --device-code`: a ChatGPT sign-in
//! for a device without a browser (the proxy host above all), with Codex's
//! own device-code flow (`specs/Vault-Account-Credentials-Operations.md`
//! § Minting a credential in an existing account, decision Q85, path 2;
//! `specs/Credential-Minting-and-Sync.md` § ChatGPT Sign-In, item 3).
//!
//! The protocol is the one `codex login --device-auth` speaks
//! (`codex-rs/login/src/device_code_auth.rs`), against the issuer
//! (`https://auth.openai.com`):
//!
//! 1. `POST {issuer}/api/accounts/deviceauth/usercode` with
//!    `{"client_id"}` answers `{device_auth_id, user_code, interval}`; a
//!    `404` means the flow is not enabled (`device_code_unavailable`);
//! 2. the operator opens `{issuer}/codex/device` on any device with a
//!    browser, signs in and enters the user code;
//! 3. `POST {issuer}/api/accounts/deviceauth/token` with `{device_auth_id,
//!    user_code}` is polled every `interval` seconds (`403` / `404` while
//!    pending) until it answers `{authorization_code, code_challenge,
//!    code_verifier}`, for at most 15 minutes;
//! 4. `POST {issuer}/oauth/token`, form-encoded, exchanges the code
//!    (`grant_type=authorization_code`, `redirect_uri =
//!    {issuer}/deviceauth/callback`, the PKCE verifier) for the token set,
//!    stored in Codex's `auth.json` shape.
//!
//! The token is issued to this device: a new token family, so a credential
//! of its own (Q84). Nothing here prints a token; the user code is what the
//! operator types into the browser and is shown on stderr for that.
//!
//! `AH_CODEX_AUTH_ISSUER` replaces the issuer with a server on a loopback
//! host (`http` or `https`), and only in a debug build: a test knob. The
//! issuer receives the authorization code and answers with the tokens, and
//! the URL shown to the operator is its own, so an environment able to
//! point a shipped binary at another issuer could phish the operator's
//! ChatGPT sign-in. A release build refuses the variable rather than
//! honouring it (as `AH_TEST_PROXY_CA_KEY_IN_FILE` is honoured only by a
//! debug build).

use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};

/// The issuer override (see the module documentation).
pub const AUTH_ISSUER_ENV: &str = "AH_CODEX_AUTH_ISSUER";

/// Codex's issuer.
pub const DEFAULT_ISSUER: &str = "https://auth.openai.com";

/// The code of a provider, or a Codex server, without the device-code flow.
pub const DEVICE_CODE_UNAVAILABLE: &str = "device_code_unavailable";

/// How long the operator has to confirm the code (Codex's limit).
pub const MAX_WAIT: Duration = Duration::from_secs(15 * 60);

/// Each request's own limit.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// The issuer to sign in with: [`DEFAULT_ISSUER`], or [`AUTH_ISSUER_ENV`]
/// in a debug build (see the module documentation).
pub fn issuer() -> Result<url::Url> {
    issuer_from(cfg!(debug_assertions), std::env::var(AUTH_ISSUER_ENV).ok())
}

/// [`issuer`] for an explicit build kind and variable value: the default
/// issuer when the variable is unset or empty; otherwise a loopback issuer
/// in a debug build, and a refusal in a release build (nothing is sent to
/// any issuer then).
fn issuer_from(debug_build: bool, value: Option<String>) -> Result<url::Url> {
    let Some(text) = value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
    else {
        return url::Url::parse(DEFAULT_ISSUER).context("the default Codex issuer");
    };
    if !debug_build {
        bail!(
            "{AUTH_ISSUER_ENV} is set, and only a debug (test) build of Agent Harbor honours it: \
             the issuer receives your ChatGPT sign-in. Unset it and run the command again; \
             nothing was sent"
        );
    }
    parse_override(&text)
}

/// A test issuer: `http` or `https` on a loopback host only.
fn parse_override(text: &str) -> Result<url::Url> {
    let url = url::Url::parse(text)
        .with_context(|| format!("{AUTH_ISSUER_ENV}: `{text}` is not a URL"))?;
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    match url.scheme() {
        "https" | "http" if loopback => Ok(url),
        _ => bail!(
            "{AUTH_ISSUER_ENV}: a test issuer must be an http or https URL on a loopback host; \
             got `{text}`"
        ),
    }
}

fn base(issuer: &url::Url) -> String {
    issuer.as_str().trim_end_matches('/').to_string()
}

/// The answer to the user-code request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    /// Where the operator signs in and enters the code.
    pub verification_url: String,
    /// The one-time code the operator enters.
    pub user_code: String,
    device_auth_id: String,
    /// Seconds between polls.
    pub interval: u64,
}

#[derive(Deserialize)]
struct UserCodeAnswer {
    device_auth_id: String,
    #[serde(alias = "usercode")]
    user_code: String,
    #[serde(default)]
    interval: Option<Value>,
}

/// Codex sends the interval as a string; a number is read too.
fn interval_of(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::String(text)) => text.trim().parse().unwrap_or(5),
        Some(Value::Number(number)) => number.as_u64().unwrap_or(5),
        _ => 5,
    }
    .clamp(1, 60)
}

#[derive(Deserialize)]
struct CodeGrant {
    authorization_code: String,
    code_verifier: String,
}

#[derive(Deserialize)]
struct TokenAnswer {
    id_token: String,
    access_token: String,
    refresh_token: String,
}

fn client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .context("build the HTTP client")
}

/// Step 1: ask for a user code.
pub async fn request_device_code(issuer: &url::Url, client_id: &str) -> Result<DeviceCode> {
    let base = base(issuer);
    let response = client()?
        .post(format!("{base}/api/accounts/deviceauth/usercode"))
        .json(&json!({ "client_id": client_id }))
        .send()
        .await
        .context("request a device code from the Codex sign-in server")?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        bail!(
            "{DEVICE_CODE_UNAVAILABLE}: the Codex sign-in server does not offer the device-code \
             flow; sign in with the browser flow instead (`ah credentials mint --provider codex`, \
             or `ah credentials add codex <NAME>`)"
        );
    }
    if !response.status().is_success() {
        bail!(
            "the device-code request was refused (HTTP {})",
            response.status().as_u16()
        );
    }
    let answer: UserCodeAnswer = response.json().await.context("read the device-code answer")?;
    Ok(DeviceCode {
        verification_url: format!("{base}/codex/device"),
        user_code: answer.user_code,
        device_auth_id: answer.device_auth_id,
        interval: interval_of(answer.interval.as_ref()),
    })
}

/// Step 3: wait for the operator's confirmation, at most `max_wait`.
async fn poll_for_code(
    issuer: &url::Url,
    code: &DeviceCode,
    max_wait: Duration,
) -> Result<CodeGrant> {
    let base = base(issuer);
    let client = client()?;
    let started = Instant::now();
    loop {
        let response = client
            .post(format!("{base}/api/accounts/deviceauth/token"))
            .json(&json!({
                "device_auth_id": code.device_auth_id,
                "user_code": code.user_code,
            }))
            .send()
            .await
            .context("poll the Codex sign-in server")?;
        let status = response.status();
        if status.is_success() {
            return response.json().await.context("read the authorization code");
        }
        if status != reqwest::StatusCode::FORBIDDEN && status != reqwest::StatusCode::NOT_FOUND {
            bail!("the device-code sign-in failed (HTTP {})", status.as_u16());
        }
        if started.elapsed() >= max_wait {
            bail!(
                "the code was not confirmed within {} minutes; nothing was stored",
                max_wait.as_secs() / 60
            );
        }
        tokio::time::sleep(Duration::from_secs(code.interval).min(max_wait)).await;
    }
}

/// Step 4: exchange the authorization code for the token set.
async fn exchange(issuer: &url::Url, client_id: &str, grant: &CodeGrant) -> Result<TokenAnswer> {
    let base = base(issuer);
    let redirect_uri = format!("{base}/deviceauth/callback");
    let response = client()?
        .post(format!("{base}/oauth/token"))
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", grant.authorization_code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", client_id),
            ("code_verifier", grant.code_verifier.as_str()),
        ])
        .send()
        .await
        .context("exchange the authorization code")?;
    if !response.status().is_success() {
        bail!(
            "the Codex sign-in server refused the authorization code (HTTP {})",
            response.status().as_u16()
        );
    }
    response.json().await.context("read the token answer")
}

/// The token set in the shape of Codex's `auth.json` (as Codex's
/// `persist_tokens_async` writes it): `auth_mode = "chatgpt"`, the tokens,
/// the ChatGPT account id of the `id_token`, `last_refresh` now.
fn auth_json(tokens: &TokenAnswer) -> Value {
    let account_id =
        ah_credentials::account_limits::facts::jwt_claims(&tokens.id_token).and_then(|claims| {
            claims
                .get("https://api.openai.com/auth")
                .and_then(|auth| auth.get("chatgpt_account_id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
    json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "id_token": tokens.id_token,
            "access_token": tokens.access_token,
            "refresh_token": tokens.refresh_token,
            "account_id": account_id,
        },
        "last_refresh": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })
}

/// Run the whole flow, telling the operator on `prompt` (stderr) where to
/// confirm the code, and return the login in Codex's `auth.json` shape.
pub async fn sign_in(prompt: &mut impl Write) -> Result<Value> {
    let issuer = issuer()?;
    let client_id = ah_credentials::held::CODEX_CLIENT_ID;
    let code = request_device_code(&issuer, client_id).await?;
    writeln!(
        prompt,
        "To sign in this device to ChatGPT, open {} in a browser on any device, sign in, and \
         enter the code {} (it expires in 15 minutes). Continue only if you started this sign-in \
         yourself.",
        code.verification_url, code.user_code
    )?;
    prompt.flush()?;
    let grant = poll_for_code(&issuer, &code, MAX_WAIT).await?;
    let tokens = exchange(&issuer, client_id, &grant).await?;
    if tokens.refresh_token.trim().is_empty() || tokens.access_token.trim().is_empty() {
        return Err(anyhow!(
            "the token answer carries no refresh or access token"
        ));
    }
    Ok(auth_json(&tokens))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_issuer_override_is_a_loopback_server_of_a_debug_build() {
        let set = |text: &str| Some(text.to_string());
        // Unset or empty: the real issuer, in either build.
        for debug in [true, false] {
            assert_eq!(
                issuer_from(debug, None).unwrap().as_str(),
                "https://auth.openai.com/"
            );
            assert_eq!(
                issuer_from(debug, set("  ")).unwrap().as_str(),
                "https://auth.openai.com/"
            );
        }
        // A debug build honours a loopback server only.
        assert!(issuer_from(true, set("http://127.0.0.1:4100")).is_ok());
        assert!(issuer_from(true, set("http://localhost:4100/")).is_ok());
        assert!(issuer_from(true, set("https://[::1]:4100")).is_ok());
        assert!(issuer_from(true, set("https://auth.example.test")).is_err());
        assert!(issuer_from(true, set("http://auth.example.test")).is_err());
        assert!(issuer_from(true, set("https://127.0.0.1.example.test")).is_err());
        assert!(issuer_from(true, set("ftp://127.0.0.1")).is_err());
        assert!(issuer_from(true, set("not a url")).is_err());
        // A release build refuses every override, loopback included, so no
        // environment redirects a shipped binary's sign-in.
        for text in [
            "https://auth.example.test",
            "http://127.0.0.1:4100",
            "https://auth.openai.com",
        ] {
            let error = issuer_from(false, set(text)).unwrap_err().to_string();
            assert!(error.contains("only a debug (test) build"), "{error}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_interval_is_read_as_codex_sends_it() {
        assert_eq!(interval_of(Some(&json!("7"))), 7);
        assert_eq!(interval_of(Some(&json!(3))), 3);
        assert_eq!(interval_of(Some(&json!("soon"))), 5);
        assert_eq!(interval_of(None), 5);
        assert_eq!(interval_of(Some(&json!("0"))), 1);
        assert_eq!(interval_of(Some(&json!(600))), 60);
    }

    /// The stored login is Codex's `auth.json`, which the held-login shape
    /// recognizes, with the account id of the `id_token`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_token_set_is_stored_as_codex_stores_it() {
        use base64::Engine as _;
        let encode = |value: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(value).expect("json"))
        };
        let id_token = format!(
            "{}.{}.sig",
            encode(&json!({"alg": "none"})),
            encode(&json!({"https://api.openai.com/auth": {"chatgpt_account_id": "acct-x"}}))
        );
        let login = auth_json(&TokenAnswer {
            id_token,
            access_token: "fake-access".into(),
            refresh_token: "fake-refresh".into(),
        });
        assert_eq!(login["tokens"]["account_id"], "acct-x");
        assert_eq!(login["auth_mode"], "chatgpt");
        assert!(
            ah_credentials::held::HeldLoginShape::of(ah_credentials::AgentSoftware::Codex, &login)
                .is_some()
        );
    }
}
