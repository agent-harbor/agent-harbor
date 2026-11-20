// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OAuth 2.0 Authorization Code + PKCE (RFC 7636) **client** for
//! `ah login --browser` (milestone M13).
//!
//! This is the local-browser acquisition mode (design §"Local browser + PKCE
//! (`--browser`)"). It drives the platform endpoints added in M13:
//!
//! - `GET  /api/v1/auth/authorize` — opened in the user's browser; after the
//!   user signs in the platform redirects to a loopback URL carrying the
//!   authorization `code` + echoed `state`.
//! - `POST /api/v1/auth/token`     — exchanges `code` + `code_verifier` +
//!   `redirect_uri` for the standard JWT token pair.
//!
//! ## Loopback redirect (RFC 8252 §7.3)
//!
//! The CLI binds an ephemeral loopback TCP listener (`127.0.0.1:0`), embeds its
//! address in the `redirect_uri`, opens the authorize URL in the browser, and
//! waits for the browser to hit the loopback listener with `?code=…&state=…`.
//! It then replies to the browser with a small "you may close this window" page
//! and proceeds to the token exchange. The PKCE `code_verifier` never leaves the
//! CLI, so even a malicious local listener cannot complete the exchange.
//!
//! ## Driving the flow without a real browser
//!
//! "Opening the browser" is abstracted behind [`BrowserOpener`]. Production uses
//! [`SystemBrowserOpener`], which either runs the command named in the
//! `AH_LOGIN_BROWSER_CMD` environment variable (passing the authorize URL as its
//! final argument) or falls back to the platform's default URL opener. Tests
//! (and headless automation) set `AH_LOGIN_BROWSER_CMD` to a tiny HTTP client
//! (e.g. `curl -sL`) so the loopback round-trip is exercised end-to-end with no
//! GUI — this is the documented mechanism the M13 e2e uses to simulate the
//! browser callback.
//!
//! Reference: RFC 7636 <https://www.rfc-editor.org/rfc/rfc7636>; RFC 8252
//! (OAuth for Native Apps) <https://www.rfc-editor.org/rfc/rfc8252>.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::pkce::PkcePair;

/// Path of the PKCE authorize endpoint.
pub const AUTHORIZE_PATH: &str = "/api/v1/auth/authorize";
/// Path of the PKCE token-exchange endpoint.
pub const TOKEN_PATH: &str = "/api/v1/auth/token";

/// OAuth client identifier advertised for the public Agent Harbor CLI.
pub const CLI_CLIENT_ID: &str = "ah-cli";

/// Environment variable that, when set, names a command the CLI runs (with the
/// authorize URL appended as the final argument) instead of opening a GUI
/// browser. Used by the M13 e2e to drive the loopback without a real browser.
pub const BROWSER_CMD_ENV: &str = "AH_LOGIN_BROWSER_CMD";

/// How long to wait for the browser to deliver the authorization code before
/// giving up (and suggesting the device flow).
pub(crate) const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// Request body for `POST /api/v1/auth/token` (snake_case; matches the
/// platform's `TokenRequest`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct TokenRequest {
    grant_type: &'static str,
    code: String,
    code_verifier: String,
    redirect_uri: String,
    client_id: &'static str,
}

/// Success body for the token endpoint (the standard `ah-auth` token pair).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
}

/// Abstraction over "open this URL in the user's browser" so the loopback flow
/// can be driven in tests / headless automation without a GUI.
/// `Send + Sync` because the whole sign-in flow is spawned onto the runtime by
/// the onboarding wizard, and an opener held across an await would otherwise
/// make that future `!Send`. Every opener is stateless or internally
/// synchronized, so this costs nothing.
pub trait BrowserOpener: Send + Sync {
    /// Open `url`. Returns once the browser has been launched (not once the
    /// user finishes); the loopback listener observes completion.
    fn open(&self, url: &str) -> Result<()>;
}

/// Production opener: run `$AH_LOGIN_BROWSER_CMD <url>` if set, otherwise hand
/// the URL to the OS default browser.
pub struct SystemBrowserOpener;

impl BrowserOpener for SystemBrowserOpener {
    fn open(&self, url: &str) -> Result<()> {
        if let Some(cmd) = std::env::var_os(BROWSER_CMD_ENV) {
            let cmd = cmd.to_string_lossy().to_string();
            let cmd = cmd.trim();
            if cmd.is_empty() {
                bail!("{BROWSER_CMD_ENV} is set but empty");
            }
            // Split on whitespace so callers can pass flags (e.g. "curl -sL").
            let mut parts = cmd.split_whitespace();
            let program = parts.next().ok_or_else(|| anyhow!("empty browser command"))?;
            let mut command = std::process::Command::new(program);
            command.args(parts);
            command.arg(url);
            // Detach: we only need the GET to reach the loopback listener; we do
            // not block on the opener's exit (a real browser keeps running).
            command.spawn().with_context(|| format!("spawn browser command '{cmd}'"))?;
            return Ok(());
        }
        open_default_browser(url)
    }
}

/// Best-effort hand-off to the OS default browser without taking a heavy GUI
/// dependency: `open` on macOS, `xdg-open` on Linux/BSD, `cmd /c start` on
/// Windows. Failure is surfaced so the caller can fall back to the device flow.
fn open_default_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]).arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };

    command.spawn().with_context(|| format!("open default browser for {url}"))?;
    Ok(())
}

/// The result of the loopback callback: the authorization code and the `state`
/// the browser echoed back (validated against the one we sent).
pub(crate) struct Callback {
    pub(crate) code: String,
    pub(crate) state: Option<String>,
    /// Every query parameter of the callback, for providers that return more
    /// than `code` and `state` (QuickBooks adds `realmId`, the company id).
    pub(crate) params: std::collections::HashMap<String, String>,
}

/// Drive the Authorization-Code + PKCE browser flow against `base_url` to
/// completion, returning the issued token pair.
///
/// Steps: generate a PKCE pair, bind a loopback listener, open the authorize
/// URL (carrying `code_challenge`, `state`, and the loopback `redirect_uri`),
/// await the browser callback, validate `state`, and exchange the code +
/// verifier for tokens.
pub async fn run_browser_flow(base_url: &str, opener: &dyn BrowserOpener) -> Result<TokenResponse> {
    let pkce = PkcePair::generate();
    // Opaque CSRF token bound into the authorize request and re-checked on the
    // callback (RFC 6749 §10.12).
    let state = PkcePair::generate().verifier; // 43 chars of URL-safe entropy.

    // Bind the loopback listener first so we know the redirect port.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind loopback redirect listener")?;
    let addr = listener.local_addr().context("loopback listener addr")?;
    let redirect_uri = format!("http://127.0.0.1:{}/callback", addr.port());

    let authorize_url = build_authorize_url(base_url, &redirect_uri, &state, &pkce.challenge);

    // Open the browser (or the test's stand-in) at the authorize URL.
    opener.open(&authorize_url)?;

    // Await the redirect carrying the authorization code.
    let callback = tokio::time::timeout(CALLBACK_TIMEOUT, accept_callback(&listener))
        .await
        .map_err(|_| {
            anyhow!("timed out waiting for the browser to complete sign-in; try `ah login --device-code`")
        })??;

    // CSRF: the browser must echo the exact state we sent.
    if callback.state.as_deref() != Some(state.as_str()) {
        bail!("authorization callback `state` did not match; aborting (possible CSRF)");
    }

    exchange_code(base_url, &callback.code, &pkce.verifier, &redirect_uri).await
}

/// Compose the authorize URL with the OAuth + PKCE query parameters.
fn build_authorize_url(base_url: &str, redirect_uri: &str, state: &str, challenge: &str) -> String {
    format!(
        "{}{}?response_type=code&client_id={}&redirect_uri={}&state={}\
         &code_challenge={}&code_challenge_method=S256",
        base_url.trim_end_matches('/'),
        AUTHORIZE_PATH,
        CLI_CLIENT_ID,
        percent_encode(redirect_uri),
        percent_encode(state),
        percent_encode(challenge),
    )
}

/// Accept a single loopback connection, parse the `GET /callback?…` request
/// line, reply with a friendly close-this-window page, and return the parsed
/// `code` + `state`.
pub(crate) async fn accept_callback(listener: &TcpListener) -> Result<Callback> {
    loop {
        let (mut stream, _peer) = listener.accept().await.context("accept loopback callback")?;
        let target = match read_request_target(&mut stream).await? {
            Some(t) => t,
            None => {
                // Empty/garbage request; ignore and keep listening.
                continue;
            }
        };

        // Only the `/callback` path carries the code; ignore favicon etc.
        let (path, query) = split_target(&target);
        if path != "/callback" {
            write_http_response(&mut stream, "404 Not Found", "text/plain", "Not found.")
                .await
                .ok();
            continue;
        }

        let params = parse_query(query);
        if let Some(err) = params.get("error") {
            write_http_response(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                "Sign-in failed; you may close this window.",
            )
            .await
            .ok();
            bail!(
                "authorization server returned error: {}",
                callback_oauth_error_summary(err)
            );
        }

        let code = params.get("code").cloned();
        let state = params.get("state").cloned();

        match code {
            Some(code) if !code.is_empty() => {
                write_http_response(
                    &mut stream,
                    "200 OK",
                    "text/html; charset=utf-8",
                    "<html><body><h3>Agent Harbor sign-in complete.</h3>\
                     <p>You may close this window and return to the terminal.</p>\
                     </body></html>",
                )
                .await
                .ok();
                return Ok(Callback {
                    code,
                    state,
                    params,
                });
            }
            _ => {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "text/plain",
                    "Missing authorization code; you may close this window.",
                )
                .await
                .ok();
                bail!("authorization callback did not include a code");
            }
        }
    }
}

fn callback_oauth_error_summary(value: &str) -> String {
    super::safe_oauth_error_code(value)
        .map(|code| format!("oauth error {code}"))
        .unwrap_or_else(|| super::REDACTED_RESPONSE_BODY.to_string())
}

/// Read just enough of the HTTP request to extract the request target (the
/// path and query from the `GET <target> HTTP/1.1` line). Reads up to 8 KiB,
/// which comfortably covers a loopback redirect URL.
async fn read_request_target(stream: &mut TcpStream) -> Result<Option<String>> {
    let mut buf = vec![0u8; 8192];
    let mut filled = 0usize;
    loop {
        // Stop once we have the end of the request line (first CRLF) or the
        // headers terminator, whichever comes first.
        if let Some(pos) = find_subsequence(&buf[..filled], b"\r\n") {
            let line = String::from_utf8_lossy(&buf[..pos]);
            return Ok(parse_request_line(&line));
        }
        if filled == buf.len() {
            // Request line longer than 8 KiB: malformed for our purposes.
            return Ok(None);
        }
        let n = stream.read(&mut buf[filled..]).await.context("read loopback request")?;
        if n == 0 {
            // Connection closed before a full line; treat as garbage.
            let line = String::from_utf8_lossy(&buf[..filled]);
            return Ok(parse_request_line(&line));
        }
        filled += n;
    }
}

/// Parse `GET /callback?code=… HTTP/1.1` → `/callback?code=…`.
fn parse_request_line(line: &str) -> Option<String> {
    let mut parts = line.split_whitespace();
    let method = parts.next()?;
    if !method.eq_ignore_ascii_case("GET") {
        return None;
    }
    parts.next().map(|t| t.to_string())
}

/// Write a minimal HTTP/1.1 response and flush.
async fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    stream.write_all(response.as_bytes()).await.context("write loopback response")?;
    stream.flush().await.context("flush loopback response")?;
    Ok(())
}

/// Exchange the authorization code + PKCE verifier for the JWT token pair.
pub(crate) async fn exchange_code(
    base_url: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<TokenResponse> {
    let url = format!("{}{}", base_url.trim_end_matches('/'), TOKEN_PATH);
    let req = TokenRequest {
        grant_type: "authorization_code",
        code: code.to_string(),
        code_verifier: verifier.to_string(),
        redirect_uri: redirect_uri.to_string(),
        client_id: CLI_CLIENT_ID,
    };
    // Trusts the CA the server's catalog entry names (`ca_cert_file`).
    let resp = ah_rest_client::trust::client_builder(base_url)
        .build()
        .context("build the token-exchange HTTP client")?
        .post(&url)
        .json(&req)
        .send()
        .await
        .context("POST token exchange")?;
    let status = resp.status();
    let bytes = resp.bytes().await.context("read token response")?;
    if status.is_success() {
        return serde_json::from_slice(&bytes).context("decode token-exchange success body");
    }
    // Surface only the OAuth error code; server bodies commonly contain echoed
    // request fields or provider diagnostics and must not enter terminal logs.
    let err = super::oauth_error_summary(&bytes);
    bail!("token exchange failed (HTTP {status}): {err}");
}

// ----------------------------------------------------------------------------
// Small URL / query helpers (kept local to avoid a url-crate dependency just
// for query parsing on the hot-but-tiny callback path).
// ----------------------------------------------------------------------------

/// Split a request target into (path, query) where query excludes the `?`.
fn split_target(target: &str) -> (&str, &str) {
    match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    }
}

/// Parse `a=b&c=d` into a map, percent-decoding values.
fn parse_query(query: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

/// RFC 3986 unreserved-set percent-encoding for query-parameter values.
pub(crate) fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Percent-decode a query component (`+` is NOT treated as space; the platform
/// emits `%20`-style encoding and our own `state`/`code` are url-safe base64).
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Find the first occurrence of `needle` in `haystack`.
fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::StatusCode, response::IntoResponse, routing::post};
    use tokio::{net::TcpListener, task::JoinHandle};

    fn write_test_log(test_name: &str, message: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "agent-harbor-ah-cli-browser-flow-{test_name}-{}-{nonce}.log",
            std::process::id(),
        ));
        std::fs::write(&path, message).expect("write test log");
        path
    }

    async fn start_bad_token_server() -> (String, JoinHandle<()>) {
        async fn bad_token() -> impl IntoResponse {
            (
                StatusCode::BAD_REQUEST,
                "token exchange failed: access_token=sk-browser-leaked refresh_token=rt-browser-leaked code_verifier=verifier-leaked",
            )
        }

        let app = Router::new().route(TOKEN_PATH, post(bad_token));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base_url, handle)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn authorize_url_has_pkce_params() {
        let url = build_authorize_url(
            "https://platform.example/",
            "http://127.0.0.1:5000/callback",
            "the-state",
            "the-challenge",
        );
        assert!(url.contains("/api/v1/auth/authorize?"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("client_id=ah-cli"));
        assert!(url.contains("code_challenge=the-challenge"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=the-state"));
        // redirect_uri is percent-encoded.
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A5000%2Fcallback"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_request_line_extracts_target() {
        assert_eq!(
            parse_request_line("GET /callback?code=abc&state=xyz HTTP/1.1"),
            Some("/callback?code=abc&state=xyz".to_string())
        );
        assert_eq!(parse_request_line("POST /callback HTTP/1.1"), None);
        assert_eq!(parse_request_line("garbage"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn query_parsing_and_decoding() {
        let params = parse_query("code=ab%2Dc&state=x%20y");
        assert_eq!(params.get("code").map(String::as_str), Some("ab-c"));
        assert_eq!(params.get("state").map(String::as_str), Some("x y"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn percent_roundtrip_for_loopback_uri() {
        let uri = "http://127.0.0.1:54321/callback";
        assert_eq!(percent_decode(&percent_encode(uri)), uri);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn split_target_separates_path_and_query() {
        assert_eq!(split_target("/callback?a=1"), ("/callback", "a=1"));
        assert_eq!(split_target("/callback"), ("/callback", ""));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn token_exchange_error_redacts_sensitive_response_body() {
        let (base_url, handle) = start_bad_token_server().await;

        let err = exchange_code(
            &base_url,
            "auth-code",
            "pkce-verifier",
            "http://127.0.0.1:12345/callback",
        )
        .await
        .expect_err("token exchange should fail");
        let rendered = err.to_string();

        handle.abort();
        let _ = handle.await;

        assert!(rendered.contains("token exchange failed (HTTP 400 Bad Request)"));
        assert!(!rendered.contains("sk-browser-leaked"));
        assert!(!rendered.contains("rt-browser-leaked"));
        assert!(!rendered.contains("verifier-leaked"));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn loopback_error_query_redacts_unsafe_oauth_error() {
        let log_path = write_test_log(
            "loopback_error_query_redacts_unsafe_oauth_error",
            "Testing OAuth callback error redaction\n",
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let client = tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream
                .write_all(
                    b"GET /callback?error=access_token%3Dsk-loopback-leaked%26refresh_token%3Drt-loopback-leaked HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                .await
                .unwrap();
        });

        let err = match accept_callback(&listener).await {
            Ok(_) => panic!("unsafe OAuth callback error should fail without leaking its value"),
            Err(err) => err,
        };
        let rendered = err.to_string();

        client.await.unwrap();

        assert!(rendered.contains("authorization server returned error"));
        assert!(rendered.contains(super::super::REDACTED_RESPONSE_BODY));
        assert!(!rendered.contains("sk-loopback-leaked"));
        assert!(!rendered.contains("rt-loopback-leaked"));
        std::fs::write(&log_path, "OAuth callback error redaction completed\n")
            .expect("write test log");
    }
}
