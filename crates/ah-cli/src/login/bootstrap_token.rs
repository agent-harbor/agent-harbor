// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah login --server <url> --bootstrap-token <token>`: claim a freshly booted
//! self-hosted hub as its owner (`specs/One-Click-Cloud-Launchers.md` § "CLI &
//! WebUI Redemption", `specs/CLI/login.md` § "Claiming a new hub").
//!
//! The token is the single-use secret `ah server bootstrap-token` prints on the
//! appliance. Redeeming it (`POST /api/v1/auth/bootstrap-token/redeem`) hands
//! back the owner's durable API key and a first session. This module then, in
//! an order chosen so the one copy of the key is never lost:
//!
//! 1. stores the API key in `<config dir>/keys/<name>.apikey` (`0600`),
//! 2. writes the `[servers.<name>]` catalog entry that references it,
//! 3. stores the session exactly as the API-key login does
//!    ([`super::api_key::complete_sign_in`]), and
//! 4. lets that shared step poke the local daemon, which self-enrolls this
//!    workstation as the hub's first executor.
//!
//! # One flag, two meanings
//!
//! `--bootstrap-token` already names the unattended *executor* enrollment
//! token of `ah executors mint-token` (CLI/login.md § Unattended enrollment).
//! The two are told apart by their prefix: a hub bootstrap token starts with
//! `bootstrap_v1_`, an executor token is a JWT. [`select`] makes that call, so
//! neither form changes meaning for existing users.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_config_types::server::{ServerAuthMode, ServerEntry};
use ah_rest_server::bootstrap_token::{TOKEN_PREFIX, token_fingerprint};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::config::ConfigResult;
use crate::login::LoginArgs;
use crate::login::api_key::{SessionResponse, complete_sign_in, known_exchange_failure};
use crate::login::tls_pin::PinnedTrust;

/// What the hub returns for a successful redemption: the session of the
/// API-key exchange plus the durable key.
#[derive(Deserialize)]
pub(crate) struct RedeemResponse {
    api_key: String,
    #[serde(flatten)]
    session: SessionResponse,
}

/// The hub bootstrap token this invocation carries, when it is one.
///
/// `Ok(None)` means the invocation is not a hub claim (no token, or the token
/// is an executor enrollment token): the caller falls through to the existing
/// forms. A hub token combined with options that belong to another form is an
/// error rather than a silently ignored flag.
pub(crate) fn select(args: &LoginArgs) -> Result<Option<Zeroizing<String>>> {
    // `--unless-enrolled` is the declarative executor form, which must not
    // read the token at all when the enrollment already holds an identity
    // (its token file is deleted after first use), so it is never a hub claim.
    if args.operator.unless_enrolled {
        return Ok(None);
    }
    let inline = args.operator.bootstrap_token.as_deref();
    let from_file = args.operator.bootstrap_token_file.as_deref();
    let raw = match (inline, from_file) {
        (Some(_), Some(_)) => return Ok(None), // the unattended form reports this
        (Some(token), None) => Zeroizing::new(token.to_string()),
        // An unreadable file is not for this form to report: the unattended
        // form names the same file in the same words if it is the one at fault.
        (None, Some(path)) => match std::fs::read_to_string(path) {
            Ok(contents) => Zeroizing::new(contents),
            Err(_) => return Ok(None),
        },
        (None, None) => return Ok(None),
    };
    let token = Zeroizing::new(raw.trim().to_string());
    if !token.starts_with(TOKEN_PREFIX) {
        return Ok(None);
    }

    let mut other_unattended = args.operator.clone();
    other_unattended.bootstrap_token = None;
    other_unattended.bootstrap_token_file = None;
    if other_unattended.is_requested() || args.enrollment.is_some() || args.default_enrollment {
        bail!(
            "a hub bootstrap token claims the hub for its owner and cannot be combined with \
             --identity-*, --fleet-url, --unless-enrolled, --enrollment or --default: those \
             belong to an executor enrollment (`ah executors mint-token`)"
        );
    }
    for (flag, given) in [
        ("--api-key-file", args.api_key_file.is_some()),
        ("--browser", args.browser),
        ("--device-code", args.device_code),
    ] {
        if given {
            bail!("{flag} cannot be combined with --bootstrap-token: the token replaces it");
        }
    }
    Ok(Some(token))
}

/// Where the hub is and what to call it in the catalog.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HubTarget {
    /// The hub's origin without a trailing slash: the catalog URL and the
    /// session-store key.
    pub url: String,
    /// The `[servers.<name>]` key.
    pub name: String,
}

/// Resolve `--server` for a hub claim: a raw `https://` URL, or `http://` only
/// to a loopback host. A bootstrap token mints the owner's key, so sending it
/// in clear text over a network would hand the hub to whoever watches the
/// wire; the loopback exception is for a hub reached over an SSH tunnel and
/// for tests.
pub(crate) fn resolve_target(server: Option<&str>) -> Result<HubTarget> {
    let Some(server) = server else {
        bail!("--bootstrap-token needs --server <URL> naming the hub to claim");
    };
    let parsed = url::Url::parse(server.trim()).map_err(|_| {
        anyhow::anyhow!(
            "--server must be the hub's https:// URL when claiming it with a bootstrap token \
             (got a name or an unparsable value)"
        )
    })?;
    let host = parsed.host_str().context("the hub URL has no host")?.to_string();
    match parsed.scheme() {
        "https" => {}
        "http" if host_is_loopback(&parsed) => {}
        "http" => bail!(
            "refusing to send a bootstrap token to {host} over plain http: use the hub's \
             https:// URL (or an SSH tunnel to a loopback address)"
        ),
        other => bail!("unsupported scheme '{other}': use the hub's https:// URL"),
    }
    let default_port = parsed.port().is_none();
    let sanitized: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = match parsed.port() {
        Some(port) if !default_port => format!("{sanitized}-{port}"),
        _ => sanitized,
    };
    let url = parsed.as_str().trim_end_matches('/').to_string();
    Ok(HubTarget { url, name })
}

fn host_is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// What a claim produced, for the caller to print.
pub(crate) struct Claimed {
    pub target: HubTarget,
    pub key_file: PathBuf,
    pub outcome: crate::login::SignInOutcome,
}

/// Redeem `token` at the hub `target`, and set this workstation up as its owner.
pub(crate) async fn claim(
    target: HubTarget,
    token: &str,
    device_name: String,
    credentials_dir: &Path,
    config: &ConfigResult,
) -> Result<Claimed> {
    // The `_fp_<sha256>` suffix pins the hub's internal TLS root
    // (`tls_mode = "internal-ca"`): the redemption connection is verified
    // against the pin and nothing else, so no other certificate, however
    // well signed, receives the token. A pinned token over plain `http://`
    // (the loopback SSH-tunnel form) has no handshake to pin; the tunnel's
    // far end is the hub itself.
    let pin = match token_fingerprint(token).flatten() {
        Some(fingerprint) if target.url.starts_with("https://") => {
            Some(PinnedTrust::new(&fingerprint)?)
        }
        Some(fingerprint) => {
            // Still refuse a malformed pin: it signals a damaged token.
            PinnedTrust::new(&fingerprint)?;
            None
        }
        None => None,
    };

    let session_and_key = redeem(&target.url, token, &device_name, pin.as_ref()).await?;
    let RedeemResponse { api_key, session } = session_and_key;
    let api_key = Zeroizing::new(api_key);

    // From here the key exists nowhere but this process. Every failure below
    // names the key file (written first) so the owner is never locked out.
    let config_path = crate::server_catalog::user_config_path(config);
    let key_file = crate::server_catalog::store_api_key_file(&config_path, &target.name, &api_key)
        .context("the hub accepted the token but its API key could not be stored")?;
    // The verified root is saved beside the key and referenced by the entry,
    // so every later `ah` and daemon connection verifies the hub's certificate
    // against it without any flag. The key file is already safe, so a failure
    // here names both.
    let ca_cert_file = match pin.as_ref().and_then(PinnedTrust::verified_root_pem) {
        Some(pem) => {
            let path = crate::server_catalog::store_ca_cert_file(&config_path, &target.name, &pem)
                .with_context(|| {
                    format!(
                        "the hub was claimed and its API key is saved in {}, but its CA \
                         certificate could not be stored",
                        key_file.display()
                    )
                })?;
            // This process's own later connections (the daemon poke, the
            // session store) must trust it before the catalog is re-read.
            ah_rest_client::trust::register_server_ca_pem(&target.url, pem.as_bytes())
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            Some(path)
        }
        None => None,
    };
    let entry = ServerEntry {
        url: target.url.clone(),
        fallback_urls: Vec::new(),
        auth_mode: ServerAuthMode::ApiKey,
        api_key: None,
        api_key_file: Some(key_file.clone()),
        user_id: None,
        enabled: true,
        ca_cert_file,
    };
    let reload = crate::server_catalog::daemon_reload_base_url(config);
    crate::server_catalog::run_add(&config_path, &target.name, entry, reload.as_deref())
        .await
        .with_context(|| {
            format!(
                "the hub was claimed and its API key is saved in {}, but the server could not \
                 be added to the catalog: register it with `ah servers add {} {} \
                 --api-key-file {}`",
                key_file.display(),
                target.name,
                target.url,
                key_file.display()
            )
        })?;
    let outcome = complete_sign_in(&target.url, session, device_name, credentials_dir)
        .await
        .with_context(|| {
            format!(
                "the hub was claimed and saved as '{}', but storing the session failed: \
                 run `ah login --server {}` to sign in",
                target.name, target.name
            )
        })?;
    Ok(Claimed {
        target,
        key_file,
        outcome,
    })
}

/// `POST /api/v1/auth/bootstrap-token/redeem`, with fixed CLI messages for the
/// statuses an operator can act on (the server's prose is never echoed).
pub(crate) async fn redeem(
    url: &str,
    token: &str,
    device_name: &str,
    pin: Option<&PinnedTrust>,
) -> Result<RedeemResponse> {
    let endpoint = format!("{url}/api/v1/auth/bootstrap-token/redeem");
    let timeout = Duration::from_secs(30);
    let client = match pin {
        Some(pin) => pin.http_client(timeout)?,
        // First contact without a pin: a catalog CA registered for this address
        // (a re-login to a hub that already pinned one) is still trusted.
        None => ah_rest_client::trust::client_builder(url)
            .timeout(timeout)
            .build()
            .context("build the bootstrap-token HTTP client")?,
    };
    let response = match client
        .post(&endpoint)
        .json(&serde_json::json!({ "bootstrap_token": token, "device_name": device_name }))
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            // A handshake the pin refused is reported in the pin's words, and
            // fails closed: nothing was sent.
            if let Some(message) = pin.and_then(|pin| {
                let host = url::Url::parse(url).ok()?.host_str()?.to_string();
                pin.refusal_message(&host)
            }) {
                bail!("{message}");
            }
            return Err(error).with_context(|| format!("POST {endpoint}"));
        }
    };
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if status.is_success() {
        return serde_json::from_slice(&body).context("decode the bootstrap-token response");
    }
    match status {
        reqwest::StatusCode::UNAUTHORIZED => bail!(
            "the hub at {url} did not accept the bootstrap token (HTTP 401): copy it again from \
             `sudo ah server bootstrap-token` on the hub"
        ),
        reqwest::StatusCode::GONE => bail!(
            "the hub at {url} was already claimed: its bootstrap token is single-use (HTTP 410). \
             Sign in with the owner's API key: `ah login --server {url} --api-key-file <PATH>`"
        ),
        reqwest::StatusCode::NOT_FOUND => bail!(
            "the hub at {url} has no pending bootstrap token (HTTP 404): it is not a \
             bootstrap-token hub, or first boot has not run `ah server bootstrap-token --init`"
        ),
        _ => {}
    }
    if let Some(message) = known_exchange_failure(url, &body) {
        bail!("{message} (HTTP {status})");
    }
    bail!(
        "claiming {url} failed: HTTP {status}: {}",
        crate::login::oauth_error_summary(&body)
    )
}

#[cfg(test)]
mod tests {
    //! The options are parsed through the real `ah` command tree, so what is
    //! pinned is what a user's argv reaches. The parse runs on the stack `ah`
    //! itself parses on ([`crate::try_parse_on_ah_main_stack`]): the whole
    //! command tree does not fit the 2 MiB of a test thread in a debug build.

    use super::*;

    const HUB_TOKEN: &str = "bootstrap_v1_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG";

    fn login(argv: &[&str]) -> LoginArgs {
        let mut full = vec!["ah", "login"];
        full.extend_from_slice(argv);
        match crate::try_parse_on_ah_main_stack(full).expect("the argv parses").command {
            Some(crate::Commands::Login(args)) => args,
            _ => panic!("`ah login` parsed as another command"),
        }
    }

    #[test]
    fn a_hub_token_selects_the_claim_whether_inline_or_in_a_file() {
        let inline = login(&[
            "--server",
            "https://ah.example.com",
            "--bootstrap-token",
            HUB_TOKEN,
        ]);
        assert_eq!(
            select(&inline).unwrap().as_deref().map(String::as_str),
            Some(HUB_TOKEN)
        );

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("token");
        std::fs::write(&file, format!("\n  {HUB_TOKEN}  \n")).unwrap();
        let from_file = login(&[
            "--server",
            "https://ah.example.com",
            "--bootstrap-token-file",
            file.to_str().unwrap(),
        ]);
        assert_eq!(
            select(&from_file).unwrap().as_deref().map(String::as_str),
            Some(HUB_TOKEN),
            "the file's surrounding whitespace is trimmed"
        );
    }

    #[test]
    fn other_tokens_and_forms_are_left_to_the_existing_logins() {
        // An executor enrollment token (a JWT) keeps its unattended meaning.
        let executor = login(&["--bootstrap-token", "header.payload.signature"]);
        assert!(select(&executor).unwrap().is_none());
        // A plain sign-in carries no token at all.
        assert!(select(&login(&["--server", "https://ah.example.com"])).unwrap().is_none());
        // The declarative form must not read a token file that is already
        // gone (its enrollment holds an identity), nor be mistaken for a claim.
        let declarative = login(&[
            "--bootstrap-token-file",
            "/nonexistent/ah-test-token",
            "--unless-enrolled",
        ]);
        assert!(select(&declarative).unwrap().is_none());
        // An unreadable file is reported by the form that owns the flag.
        let unreadable = login(&["--bootstrap-token-file", "/nonexistent/ah-test-token"]);
        assert!(select(&unreadable).unwrap().is_none());
    }

    #[test]
    fn a_hub_token_refuses_the_options_of_other_forms() {
        for extra in [
            &["--fleet-url", "https://fleet.example.com:9443"][..],
            &["--identity-provider", "files"],
            &["--enrollment", "hub"],
            &["--default"],
            &["--api-key-file", "/tmp/key"],
            &["--browser"],
            &["--device-code"],
        ] {
            let mut argv = vec!["--bootstrap-token", HUB_TOKEN];
            argv.extend_from_slice(extra);
            let error = select(&login(&argv)).expect_err(&format!("{extra:?} must be refused"));
            assert!(
                !format!("{error:#}").contains(HUB_TOKEN),
                "the token is never echoed"
            );
        }
        // Options of the claim itself are accepted.
        let ok = login(&[
            "--server",
            "https://ah.example.com",
            "--bootstrap-token",
            HUB_TOKEN,
            "--device-name",
            "laptop",
            "--json",
        ]);
        assert!(select(&ok).unwrap().is_some());
    }

    #[test]
    fn https_hubs_resolve_with_a_host_name() {
        let target = resolve_target(Some("https://ah.example.com/")).unwrap();
        assert_eq!(
            target,
            HubTarget {
                url: "https://ah.example.com".into(),
                name: "ah.example.com".into()
            }
        );
        let with_port = resolve_target(Some("https://10.0.0.5:8443")).unwrap();
        assert_eq!(with_port.name, "10.0.0.5-8443");
    }

    #[test]
    fn plain_http_is_loopback_only() {
        assert!(resolve_target(Some("http://127.0.0.1:3000")).is_ok());
        assert!(resolve_target(Some("http://localhost:3000")).is_ok());
        assert!(resolve_target(Some("http://[::1]:3000")).is_ok());
        let error = resolve_target(Some("http://203.0.113.9")).unwrap_err();
        assert!(format!("{error:#}").contains("plain http"), "{error:#}");
    }

    #[test]
    fn a_catalog_name_or_nothing_is_refused() {
        assert!(resolve_target(None).is_err());
        assert!(resolve_target(Some("my-hub")).is_err());
        assert!(resolve_target(Some("ftp://hub.example.com")).is_err());
    }
}
