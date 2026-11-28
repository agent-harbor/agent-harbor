// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A **probe agent** for the remote LLM proxy's end-to-end tests
//! (milestone M5 of `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! It stands in for a real agent CLI where a test must observe what the agent
//! was given rather than what an LLM said. It:
//!
//! 1. records its argv, its whole environment and its working directory;
//! 2. sends one provider request the way a proxied agent does: a `CONNECT`
//!    through `HTTPS_PROXY` (when set) to the provider host, then TLS that
//!    trusts **only** the roots named by the process-scoped trust variables
//!    (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `CURL_CA_BUNDLE`,
//!    `CODEX_CA_CERTIFICATE`), carrying the API key from its environment;
//! 3. writes a JSON report with all of it, plus every file it read or wrote.
//!
//! Without `HTTPS_PROXY` it connects to `--direct-addr` (a test's loopback
//! provider standing in for the provider's own address), so a launch that
//! fell back to direct access is observable without leaving the host; with
//! neither it sends nothing.
//!
//! It also reports the command line and environment of each of its ancestor
//! processes as `/proc` shows them to any process of the same user (Linux),
//! whether the `--check-path` paths exist while it runs, with
//! `--tunnel-target`, the result of a `CONNECT` round trip to that target,
//! and, with `--connect-probe`, whether a direct TCP connection to each
//! address (bypassing `HTTPS_PROXY`) succeeds: what a sandbox lets the agent
//! reach on its own.
//!
//! With `--login-file`, it behaves like an agent that reads its login from a
//! native login file before every attempt (Goose's `tokens.json` for its
//! ChatGPT login, `specs/3rd-Party-Agents/Goose.md` § Credential switching):
//! the file's `access_token` is the bearer and its `account_id` goes in
//! `--account-id-header`; an answer with `--retry-status` is retried, up to
//! `--max-attempts` attempts in all, re-reading the file each time. The
//! report lists every attempt's status and the account id it carried.
//! `--login-token-pointer` and `--login-account-pointer` (JSON pointers,
//! RFC 6901) name where another agent keeps the bearer and the account id
//! (Claude Code's `/claudeAiOauth/accessToken` in `.credentials.json`,
//! grok's `/https:~1~1auth.x.ai::<client>/key` in `auth.json`); every
//! attempt also reports the SHA-256 of the bearer it sent, so a test can
//! tell which login it carried without the report holding the token.
//!
//! With `--refresh-on-status`, an answer with that status is followed,
//! before the retry, by the refresh grant an agent sends to its token host
//! (`--refresh-host`, `--refresh-path`): form-encoded `grant_type=
//! refresh_token` with the login file's refresh token
//! (`--login-refresh-pointer`). The report lists each refresh's status,
//! whether the answer's refresh token is the placeholder's, and the SHA-256
//! of its access token.
//!
//! With `--script PATH`, it plays a scripted session instead of its one
//! request: several provider requests with their own headers and bodies, and
//! the Claude Code transcript entries each one leaves (`run_script`).
//!
//! With `--wait-after PATH`, it stays running once its requests are done
//! until PATH exists (at most two minutes), as an interactive agent stays
//! between turns: a test then sees what its session's consumers received
//! while the session ran.
//!
//! With `--extra-request METHOD:PATH` (repeatable), it then sends each of
//! those requests to the provider host, each on a connection (and a
//! `CONNECT`) of its own, as an agent's session requests are (Claude Code's
//! connector and registry requests, decision Q104), and reports each status.
//!
//! Usage: `remote-proxy-probe-agent --report PATH [--host HOST] [--path PATH]
//! [--api-key-env NAME] [--api-key-header NAME] [--direct-addr ADDR]
//! [--tunnel-target HOST:PORT] [--connect-probe ADDR]... [--check-path PATH]...
//! [--ready-file PATH] [--wait-for PATH] [--login-file PATH]
//! [--account-id-header NAME] [--retry-status CODE] [--max-attempts N]
//! [--login-token-pointer PTR] [--login-account-pointer PTR]
//! [--login-refresh-pointer PTR] [--refresh-on-status CODE]
//! [--refresh-host HOST] [--refresh-path PATH] [--extra-request METHOD:PATH]...
//! [--script PATH] [--wait-after PATH]
//! [-- AGENT-ARGS...]`. `--version` prints a version and exits.

// A test helper binary: it reports on stdout and stderr by design.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// The trust variables a launch may set, in the order they are read.
const TRUST_VARS: &[&str] = &[
    "NODE_EXTRA_CA_CERTS",
    "SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "CODEX_CA_CERTIFICATE",
];

const IO_TIMEOUT: Duration = Duration::from_secs(60);

struct Options {
    report: PathBuf,
    host: String,
    path: String,
    api_key_env: String,
    api_key_header: String,
    direct_addr: Option<SocketAddr>,
    tunnel_target: Option<String>,
    connect_probes: Vec<SocketAddr>,
    paths_to_check: Vec<PathBuf>,
    ready_file: Option<PathBuf>,
    wait_for: Option<PathBuf>,
    login_file: Option<PathBuf>,
    account_id_header: String,
    retry_status: Option<u16>,
    max_attempts: u32,
    login_token_pointer: String,
    login_account_pointer: String,
    login_refresh_pointer: String,
    refresh_on_status: Option<u16>,
    refresh_host: String,
    refresh_path: String,
    /// `--extra-request METHOD:PATH`: further requests to `host`, each on a
    /// connection (and so a `CONNECT`) of its own, after the provider
    /// request.
    extra_requests: Vec<(String, String)>,
    /// `--script PATH`: the session this probe plays instead of its one
    /// request ([`run_script`]).
    script: Option<PathBuf>,
    /// `--wait-after PATH`: stay running after the requests until PATH
    /// exists.
    wait_after: Option<PathBuf>,
    agent_args: Vec<String>,
}

fn parse_options() -> Result<Option<Options>, String> {
    let mut args = std::env::args().skip(1);
    let mut report = None;
    let mut options = Options {
        report: PathBuf::new(),
        host: "api.anthropic.com".to_string(),
        path: "/v1/messages".to_string(),
        api_key_env: "ANTHROPIC_API_KEY".to_string(),
        api_key_header: "x-api-key".to_string(),
        direct_addr: None,
        tunnel_target: None,
        connect_probes: Vec::new(),
        paths_to_check: Vec::new(),
        ready_file: None,
        wait_for: None,
        login_file: None,
        account_id_header: "chatgpt-account-id".to_string(),
        retry_status: None,
        max_attempts: 1,
        login_token_pointer: "/access_token".to_string(),
        login_account_pointer: "/account_id".to_string(),
        login_refresh_pointer: "/refresh_token".to_string(),
        refresh_on_status: None,
        refresh_host: String::new(),
        refresh_path: "/oauth2/token".to_string(),
        extra_requests: Vec::new(),
        script: None,
        wait_after: None,
        agent_args: Vec::new(),
    };
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--version" => return Ok(None),
            "--report" => report = Some(PathBuf::from(value("--report")?)),
            "--script" => options.script = Some(PathBuf::from(value("--script")?)),
            "--wait-after" => options.wait_after = Some(PathBuf::from(value("--wait-after")?)),
            "--host" => options.host = value("--host")?,
            "--path" => options.path = value("--path")?,
            "--api-key-env" => options.api_key_env = value("--api-key-env")?,
            "--api-key-header" => options.api_key_header = value("--api-key-header")?,
            "--tunnel-target" => options.tunnel_target = Some(value("--tunnel-target")?),
            "--connect-probe" => options.connect_probes.push(
                value("--connect-probe")?
                    .parse()
                    .map_err(|error| format!("--connect-probe: {error}"))?,
            ),
            "--check-path" => options.paths_to_check.push(PathBuf::from(value("--check-path")?)),
            "--ready-file" => options.ready_file = Some(PathBuf::from(value("--ready-file")?)),
            "--wait-for" => options.wait_for = Some(PathBuf::from(value("--wait-for")?)),
            "--login-file" => options.login_file = Some(PathBuf::from(value("--login-file")?)),
            "--account-id-header" => options.account_id_header = value("--account-id-header")?,
            "--retry-status" => {
                options.retry_status = Some(
                    value("--retry-status")?
                        .parse()
                        .map_err(|error| format!("--retry-status: {error}"))?,
                );
            }
            "--login-token-pointer" => {
                options.login_token_pointer = value("--login-token-pointer")?;
            }
            "--login-account-pointer" => {
                options.login_account_pointer = value("--login-account-pointer")?;
            }
            "--login-refresh-pointer" => {
                options.login_refresh_pointer = value("--login-refresh-pointer")?;
            }
            "--refresh-on-status" => {
                options.refresh_on_status = Some(
                    value("--refresh-on-status")?
                        .parse()
                        .map_err(|error| format!("--refresh-on-status: {error}"))?,
                );
            }
            "--refresh-host" => options.refresh_host = value("--refresh-host")?,
            "--refresh-path" => options.refresh_path = value("--refresh-path")?,
            "--extra-request" => {
                let spec = value("--extra-request")?;
                let (method, path) = spec
                    .split_once(':')
                    .filter(|(method, path)| !method.is_empty() && path.starts_with('/'))
                    .ok_or("--extra-request takes METHOD:PATH")?;
                options.extra_requests.push((method.to_ascii_uppercase(), path.to_string()));
            }
            "--max-attempts" => {
                options.max_attempts = value("--max-attempts")?
                    .parse::<u32>()
                    .map_err(|error| format!("--max-attempts: {error}"))?
                    .max(1);
            }
            "--direct-addr" => {
                options.direct_addr = Some(
                    value("--direct-addr")?
                        .parse()
                        .map_err(|error| format!("--direct-addr: {error}"))?,
                );
            }
            "--" => {
                options.agent_args = args.collect();
                break;
            }
            other => return Err(format!("unknown option {other}")),
        }
    }
    options.report = report.ok_or("--report is required")?;
    Ok(Some(options))
}

/// The result of the provider request.
#[derive(Default)]
struct Outcome {
    route: String,
    status: Option<u16>,
    body: String,
    error: Option<String>,
    /// The account id the request carried (`--login-file`).
    account_id: Option<String>,
    /// The SHA-256 (hex) of the bearer the request carried (`--login-file`).
    token_sha256: Option<String>,
}

/// What the login file holds now: its bearer, account id and refresh token.
struct LoginFile {
    token: String,
    account_id: Option<String>,
    refresh_token: Option<String>,
}

/// The login file, read now, at the options' pointers.
fn read_login_file(options: &Options, path: &std::path::Path) -> Result<LoginFile, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let login: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    let text = |pointer: &str| {
        login.pointer(pointer).and_then(serde_json::Value::as_str).map(str::to_string)
    };
    let token = text(&options.login_token_pointer).ok_or_else(|| {
        format!(
            "{}: no bearer at {}",
            path.display(),
            options.login_token_pointer
        )
    })?;
    Ok(LoginFile {
        token,
        account_id: text(&options.login_account_pointer),
        refresh_token: text(&options.login_refresh_pointer),
    })
}

/// The SHA-256 of `text`, hex.
fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

/// `--refresh-on-status`: the refresh grant an agent sends to its token host
/// after a credential error, with the login file's refresh token; the
/// answer's status, whether it handed back the placeholder refresh token,
/// and the SHA-256 of the access token it issued.
fn send_refresh(options: &Options, files_read: &mut Vec<PathBuf>) -> serde_json::Value {
    let result = (|| -> Result<(u16, String), String> {
        let path = options.login_file.as_ref().ok_or("--refresh-on-status needs --login-file")?;
        let login = read_login_file(options, path)?;
        let refresh = login
            .refresh_token
            .ok_or_else(|| format!("no refresh token at {}", options.login_refresh_pointer))?;
        let body = format!(
            "grant_type=refresh_token&refresh_token={}",
            refresh.replace('%', "%25").replace('&', "%26").replace('=', "%3D")
        );
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\ncontent-type: \
             application/x-www-form-urlencoded\r\ncontent-length: {length}\r\nconnection: \
             close\r\n\r\n{body}",
            path = options.refresh_path,
            host = options.refresh_host,
            length = body.len(),
        );
        let mut route = String::new();
        exchange_https(
            &options.refresh_host,
            &request,
            options.direct_addr,
            files_read,
            &mut route,
        )
    })();
    match result {
        Ok((status, body)) => {
            let answer: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            serde_json::json!({
                "status": status,
                "refresh_token_is_placeholder":
                    answer["refresh_token"].as_str() == Some("ah-proxy-managed"),
                "access_token_sha256": answer["access_token"].as_str().map(sha256_hex),
            })
        }
        Err(error) => serde_json::json!({ "error": error }),
    }
}

fn main() {
    let options = match parse_options() {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("1.0.0 (remote-proxy-probe-agent)");
            return;
        }
        Err(error) => {
            eprintln!("remote-proxy-probe-agent: {error}");
            std::process::exit(2);
        }
    };
    wait_until_released(&options);
    let mut files_read = Vec::new();
    let tunnel = options.tunnel_target.as_deref().map(open_tunnel);
    let connects: BTreeMap<String, String> = options
        .connect_probes
        .iter()
        .map(|addr| (addr.to_string(), connect_probe(addr)))
        .collect();
    // Every attempt, as an agent's own retry loop makes them.
    let mut attempts = Vec::new();
    let mut refreshes = Vec::new();
    // `--script`: the scripted session replaces the one request.
    let scripted = options.script.as_ref().map(|path| run_script(&options, path, &mut files_read));
    let outcome = if let Some((outcome, steps)) = scripted {
        attempts = steps;
        outcome
    } else {
        loop {
            let outcome = send_request(&options, &mut files_read);
            attempts.push(serde_json::json!({
            "status": outcome.status,
            "account_id": outcome.account_id,
            "token_sha256": outcome.token_sha256,
            // An error answer's body (a credential error's shape); never a
            // successful one's, which can be a long stream.
            "body": outcome.status.filter(|status| *status >= 400).map(|_| outcome.body.clone()),
            "error": outcome.error,
        }));
            if options.refresh_on_status.is_some() && outcome.status == options.refresh_on_status {
                refreshes.push(send_refresh(&options, &mut files_read));
            }
            let retry = options.retry_status.is_some() && outcome.status == options.retry_status;
            if !retry || attempts.len() >= options.max_attempts as usize {
                break outcome;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    // `--wait-after`: the session stays up, as an interactive agent's does
    // between turns.
    if let Some(release) = &options.wait_after {
        wait_for_file(release);
    }
    // `--extra-request`: each status (and an error answer's body).
    let extra_requests: Vec<serde_json::Value> = options
        .extra_requests
        .iter()
        .map(|(method, path)| send_extra_request(&options, method, path, &mut files_read))
        .collect();
    let ancestors = ancestor_processes();
    let env: BTreeMap<String, String> = std::env::vars_os()
        .map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let report = serde_json::json!({
        "argv": std::env::args().collect::<Vec<_>>(),
        "agent_args": options.agent_args,
        "env": env,
        "cwd": std::env::current_dir().ok(),
        "files_read": files_read,
        "files_written": [options.report.clone()],
        "request": {
            "route": outcome.route,
            "status": outcome.status,
            "body": outcome.body,
            "error": outcome.error,
            "account_id": outcome.account_id,
        },
        "attempts": attempts,
        "extra_requests": extra_requests,
        "refreshes": refreshes,
        "tunnel": tunnel,
        "connects": connects,
        "paths": options
            .paths_to_check
            .iter()
            .map(|path| (path.display().to_string(), path.exists()))
            .collect::<BTreeMap<_, _>>(),
        "ancestors": ancestors,
    });
    let written = std::fs::File::create(&options.report).and_then(|mut file| {
        file.write_all(report.to_string().as_bytes())?;
        file.sync_all()
    });
    if let Err(error) = written {
        eprintln!("remote-proxy-probe-agent: writing the report failed: {error}");
        std::process::exit(2);
    }
    // Exit 0 only when the provider answered 2xx, so the launcher's exit code
    // reflects the agent's outcome.
    let ok = outcome.status.is_some_and(|status| (200..300).contains(&status));
    std::process::exit(if ok { 0 } else { 3 });
}

fn send_request(options: &Options, files_read: &mut Vec<PathBuf>) -> Outcome {
    let mut outcome = Outcome::default();
    let result = (|| -> Result<(u16, String), String> {
        let (api_key, account_header) = match &options.login_file {
            Some(path) => {
                if !files_read.contains(path) {
                    files_read.push(path.clone());
                }
                let login = read_login_file(options, path)?;
                outcome.account_id = login.account_id.clone();
                outcome.token_sha256 = Some(sha256_hex(&login.token));
                (
                    format!("Bearer {}", login.token),
                    login
                        .account_id
                        .map(|id| format!("{}: {id}\r\n", options.account_id_header))
                        .unwrap_or_default(),
                )
            }
            None => (
                std::env::var(&options.api_key_env).unwrap_or_default(),
                String::new(),
            ),
        };
        let body =
            r#"{"model":"probe","max_tokens":1,"messages":[{"role":"user","content":"probe"}]}"#;
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\n{header}: {api_key}\r\n{account_header}\
             content-type: application/json\r\ncontent-length: {length}\r\nconnection: \
             close\r\n\r\n{body}",
            path = options.path,
            host = options.host,
            header = options.api_key_header,
            length = body.len(),
        );
        exchange_https(
            &options.host,
            &request,
            options.direct_addr,
            files_read,
            &mut outcome.route,
        )
    })();
    match result {
        Ok((status, body)) => {
            outcome.status = Some(status);
            outcome.body = body;
        }
        Err(error) => outcome.error = Some(error),
    }
    outcome
}

/// Send `request` to `host` over TLS, as a proxied agent does: through
/// `HTTPS_PROXY` (else `--direct-addr`), trusting only the roots of the
/// process-scoped trust variables. The answer's status and body; `route`
/// says how it went.
fn exchange_https(
    host: &str,
    request: &str,
    direct_addr: Option<SocketAddr>,
    files_read: &mut Vec<PathBuf>,
    route: &mut String,
) -> Result<(u16, String), String> {
    let proxy = ["HTTPS_PROXY", "https_proxy"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.trim().is_empty()));
    let mut roots = RootCertStore::empty();
    for name in TRUST_VARS {
        let Some(path) = std::env::var_os(name).map(PathBuf::from) else {
            continue;
        };
        let pem = std::fs::read(&path).map_err(|error| format!("{name}: {error}"))?;
        if !files_read.contains(&path) {
            files_read.push(path);
        }
        for cert in rustls_pemfile::certs(&mut pem.as_slice()).flatten() {
            // A bundle may hold certificates rustls cannot use; skip them.
            let _ = roots.add(cert);
        }
    }
    if roots.is_empty() {
        return Err("no trust variable names a CA certificate".to_string());
    }
    let tcp = match (&proxy, direct_addr) {
        (Some(proxy), _) => {
            *route = format!("proxy {proxy}");
            connect_through_proxy(proxy, host)?
        }
        (None, Some(direct)) => {
            *route = format!("direct {direct}");
            TcpStream::connect_timeout(&direct, IO_TIMEOUT)
                .map_err(|error| format!("direct connect: {error}"))?
        }
        (None, None) => {
            *route = "none".to_string();
            return Err("no HTTPS_PROXY and no --direct-addr: nothing sent".to_string());
        }
    };
    tcp.set_read_timeout(Some(IO_TIMEOUT)).map_err(|error| error.to_string())?;
    tcp.set_write_timeout(Some(IO_TIMEOUT)).map_err(|error| error.to_string())?;
    let mut config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| error.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let server_name = ServerName::try_from(host.to_string()).map_err(|error| error.to_string())?;
    let connection =
        ClientConnection::new(Arc::new(config), server_name).map_err(|error| error.to_string())?;
    let mut tls = StreamOwned::new(connection, tcp);
    tls.write_all(request.as_bytes())
        .map_err(|error| format!("TLS write: {error}"))?;
    tls.flush().map_err(|error| format!("TLS flush: {error}"))?;
    let mut raw = Vec::new();
    match tls.read_to_end(&mut raw) {
        Ok(_) => {}
        // A peer that closes without close_notify still delivered its
        // response; anything else before a head is a failure.
        Err(error) if !raw.is_empty() => {
            let _ = error;
        }
        Err(error) => return Err(format!("TLS read: {error}")),
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "no HTTP status in the response".to_string())?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let chunked = head.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        })
    });
    let body = if chunked {
        decode_chunked(body)
    } else {
        body.to_string()
    };
    Ok((status, body))
}

/// A `Transfer-Encoding: chunked` body, decoded (RFC 9112 §7.1); what does
/// not parse is kept as it was from there on.
fn decode_chunked(mut body: &str) -> String {
    let mut decoded = String::new();
    while let Some((size_line, rest)) = body.split_once("\r\n") {
        let size = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size, 16) else {
            decoded.push_str(body);
            return decoded;
        };
        if size == 0 {
            return decoded;
        }
        // A chunk cut short, or cut inside a character: keep what is there.
        let (Some(chunk), Some(after)) = (rest.get(..size), rest.get(size..)) else {
            decoded.push_str(rest);
            return decoded;
        };
        decoded.push_str(chunk);
        body = after.strip_prefix("\r\n").unwrap_or(after);
    }
    decoded.push_str(body);
    decoded
}

/// Split `user:password@host:port` (the authority of an `http://` proxy URL)
/// into `host:port` and the `Proxy-Authorization` header line the user info
/// becomes, as real clients (curl, reqwest, undici) send it (RFC 7617); empty
/// without user info. A guest relay requires it (decision Q64).
fn split_proxy_userinfo(authority: &str) -> (&str, String) {
    use base64::Engine as _;
    match authority.rsplit_once('@') {
        Some((userinfo, host)) => (
            host,
            format!(
                "Proxy-Authorization: Basic {}\r\n",
                base64::engine::general_purpose::STANDARD.encode(userinfo)
            ),
        ),
        None => (authority, String::new()),
    }
}

/// `CONNECT host:443` through an `http://` proxy; the open tunnel.
fn connect_through_proxy(proxy: &str, host: &str) -> Result<TcpStream, String> {
    let authority = proxy
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| format!("HTTPS_PROXY {proxy} is not an http:// proxy"))?
        .trim_end_matches('/');
    let (authority, proxy_auth) = split_proxy_userinfo(authority);
    let addr: SocketAddr =
        authority.parse().map_err(|error| format!("HTTPS_PROXY {proxy}: {error}"))?;
    let mut tcp = TcpStream::connect_timeout(&addr, IO_TIMEOUT)
        .map_err(|error| format!("proxy connect: {error}"))?;
    tcp.set_read_timeout(Some(IO_TIMEOUT)).map_err(|error| error.to_string())?;
    write!(
        tcp,
        "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n{proxy_auth}\r\n"
    )
    .map_err(|error| format!("proxy write: {error}"))?;
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        match tcp.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            Ok(_) => break,
            Err(error) => return Err(format!("proxy read: {error}")),
        }
        if head.len() > 16 * 1024 {
            return Err("proxy response head too large".to_string());
        }
    }
    let text = String::from_utf8_lossy(&head);
    let status = text.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(format!(
            "proxy refused CONNECT: {}",
            text.lines().next().unwrap_or("")
        ));
    }
    Ok(tcp)
}

/// `CONNECT target` through `HTTPS_PROXY` and read what the target sends
/// first: `{status_line, received}` or `{error}`.
fn open_tunnel(target: &str) -> serde_json::Value {
    let Some(proxy) = ["HTTPS_PROXY", "https_proxy"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.trim().is_empty()))
    else {
        return serde_json::json!({ "error": "no HTTPS_PROXY" });
    };
    let result = (|| -> Result<(String, String), String> {
        let authority = proxy
            .trim()
            .strip_prefix("http://")
            .ok_or_else(|| format!("HTTPS_PROXY {proxy} is not an http:// proxy"))?
            .trim_end_matches('/');
        let (authority, proxy_auth) = split_proxy_userinfo(authority);
        let addr: SocketAddr = authority.parse().map_err(|error| format!("{error}"))?;
        let mut tcp = TcpStream::connect_timeout(&addr, IO_TIMEOUT)
            .map_err(|error| format!("proxy connect: {error}"))?;
        tcp.set_read_timeout(Some(IO_TIMEOUT)).map_err(|error| error.to_string())?;
        write!(
            tcp,
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{proxy_auth}\r\n"
        )
        .map_err(|error| format!("proxy write: {error}"))?;
        let mut head = Vec::new();
        let mut byte = [0_u8; 1];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
            match tcp.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                Ok(_) => break,
                Err(error) => return Err(format!("proxy read: {error}")),
            }
        }
        let status_line = String::from_utf8_lossy(&head).lines().next().unwrap_or("").to_string();
        let mut received = vec![0_u8; 64];
        let read = if status_line.split_whitespace().nth(1) == Some("200") {
            // Round trip: send a line and read what the target answers.
            tcp.write_all(b"ping\n").map_err(|error| format!("tunnel write: {error}"))?;
            tcp.read(&mut received).unwrap_or(0)
        } else {
            0
        };
        received.truncate(read);
        Ok((status_line, String::from_utf8_lossy(&received).into_owned()))
    })();
    match result {
        Ok((status_line, received)) => {
            serde_json::json!({ "status_line": status_line, "received": received })
        }
        Err(error) => serde_json::json!({ "error": error }),
    }
}

/// The command line and environment of every ancestor process (parent
/// first, at most 12, stopping before pid 1) as any process of the same user
/// can read them (`/proc/<pid>/cmdline`, `/proc/<pid>/environ`); an empty
/// list where `/proc` does not exist. An ancestor whose files cannot be read
/// (another user's) is listed with `null` contents.
fn ancestor_processes() -> serde_json::Value {
    #[cfg(target_os = "linux")]
    {
        let split = |pid: u32, name: &str| -> Option<Vec<String>> {
            let raw = std::fs::read(format!("/proc/{pid}/{name}")).ok()?;
            Some(
                raw.split(|byte| *byte == 0)
                    .filter(|part| !part.is_empty())
                    .map(|part| String::from_utf8_lossy(part).into_owned())
                    .collect(),
            )
        };
        // `/proc/<pid>/stat`: "pid (comm) state ppid ..."; comm may contain
        // spaces and parentheses, so parse after the last ')'
        // (https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html).
        let parent_of = |pid: u32| -> Option<u32> {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let rest = &stat[stat.rfind(')')? + 1..];
            rest.split_whitespace().nth(1)?.parse().ok()
        };
        // PID 1 is included: in a PID namespace (the Linux sandbox) it is the
        // sandbox's own first process, which may be the agent's launcher.
        let mut ancestors = Vec::new();
        let mut pid = std::os::unix::process::parent_id();
        while pid >= 1 && ancestors.len() < 12 {
            ancestors.push(serde_json::json!({
                "pid": pid,
                "cmdline": split(pid, "cmdline"),
                "environ": split(pid, "environ"),
            }));
            match parent_of(pid) {
                Some(parent) if pid > 1 => pid = parent,
                _ => break,
            }
        }
        serde_json::Value::Array(ancestors)
    }
    #[cfg(not(target_os = "linux"))]
    {
        serde_json::Value::Array(Vec::new())
    }
}

/// `--ready-file` / `--wait-for`: tell a test the agent is running, then
/// hold the provider request until the test releases it (for example after
/// it revoked the device token mid-session). Gives up after two minutes.
fn wait_until_released(options: &Options) {
    if let Some(ready) = &options.ready_file {
        let _ = std::fs::write(ready, b"ready");
    }
    if let Some(release) = &options.wait_for {
        wait_for_file(release);
    }
}

/// Wait until `release` exists; give up after two minutes.
fn wait_for_file(release: &std::path::Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while !release.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How long a `--connect-probe` waits: long enough for a reachable loopback
/// or gateway address to answer, short enough that a dropped SYN (an egress
/// firewall's answer) does not hold the agent.
const CONNECT_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// `"connected"` when a TCP connection to `addr` opens directly (no proxy),
/// else the error.
fn connect_probe(addr: &SocketAddr) -> String {
    match TcpStream::connect_timeout(addr, CONNECT_PROBE_TIMEOUT) {
        Ok(_) => "connected".to_string(),
        Err(error) => format!("error: {error}"),
    }
}

/// One `--extra-request`: `method` to `path` on the provider host, with the
/// API key of the provider request, on a connection of its own.
fn send_extra_request(
    options: &Options,
    method: &str,
    path: &str,
    files_read: &mut Vec<PathBuf>,
) -> serde_json::Value {
    let api_key = std::env::var(&options.api_key_env).unwrap_or_default();
    let body = if method == "GET" || method == "HEAD" || method == "DELETE" {
        ""
    } else {
        r#"{"jsonrpc":"2.0","id":1,"method":"probe"}"#
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{header}: {api_key}\r\ncontent-type: \
         application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}",
        host = options.host,
        header = options.api_key_header,
        length = body.len(),
    );
    let mut route = String::new();
    match exchange_https(
        &options.host,
        &request,
        options.direct_addr,
        files_read,
        &mut route,
    ) {
        Ok((status, body)) => serde_json::json!({
            "method": method,
            "path": path,
            "status": status,
            "body": body.chars().take(4096).collect::<String>(),
        }),
        Err(error) => serde_json::json!({
            "method": method,
            "path": path,
            "error": error,
        }),
    }
}

/// `--script PATH`: play a session as an agent makes it, request by request,
/// each on a connection (and a `CONNECT`) of its own, and keep a Claude Code
/// transcript of it, as Claude Code does (LRC-AREQ1's transcript fallback).
///
/// The script is JSON:
/// `{"session": "<uuid>", "requests": [{"headers": {...}, "body": {...},
/// "transcript": [<entry>...]}]}`. Each request is a `POST` of `body` to
/// `--path` with `headers` and the API key. After its answer, its
/// `transcript` entries are appended, one JSON line each, to
/// `$HOME/.claude/projects/<cwd with every non-alphanumeric character as
/// "-">/<session>.jsonl` (Claude Code's store layout), each given the
/// session's `sessionId`, the working directory's `cwd` and the time it was
/// written as its `timestamp`. Returns the last
/// request's outcome and every request's status.
fn run_script(
    options: &Options,
    path: &std::path::Path,
    files_read: &mut Vec<PathBuf>,
) -> (Outcome, Vec<serde_json::Value>) {
    let fail = |error: String| {
        (
            Outcome {
                error: Some(error),
                ..Outcome::default()
            },
            Vec::new(),
        )
    };
    let script =
        match std::fs::read_to_string(path)
            .map_err(|error| error.to_string())
            .and_then(|text| {
                serde_json::from_str::<serde_json::Value>(&text).map_err(|e| e.to_string())
            }) {
            Ok(script) => script,
            Err(error) => return fail(format!("--script: {error}")),
        };
    files_read.push(path.to_path_buf());
    // The session id the launcher gave the agent (`--session-id`), as Claude
    // Code names its transcript after it; else the script's.
    let session = options
        .agent_args
        .windows(2)
        .find(|pair| pair[0] == "--session-id")
        .map(|pair| pair[1].clone())
        .or_else(|| script["session"].as_str().map(str::to_string))
        .unwrap_or_else(|| "probe-session".to_string());
    let cwd = std::env::current_dir().unwrap_or_default();
    let slug: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let transcript = home
        .join(".claude")
        .join("projects")
        .join(slug)
        .join(format!("{session}.jsonl"));
    if let Some(dir) = transcript.parent() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            return fail(format!("transcript directory: {error}"));
        }
    }
    let api_key = std::env::var(&options.api_key_env).unwrap_or_default();
    let mut outcome = Outcome::default();
    let mut steps = Vec::new();
    for request in script["requests"].as_array().into_iter().flatten() {
        let body = request["body"].to_string();
        let headers: String = request["headers"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| format!("{name}: {}\r\n", value.as_str().unwrap_or_default()))
            .collect();
        let raw = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\n{header}: {api_key}\r\n{headers}\
             content-type: application/json\r\ncontent-length: {length}\r\nconnection: \
             close\r\n\r\n{body}",
            path = options.path,
            host = options.host,
            header = options.api_key_header,
            length = body.len(),
        );
        outcome = Outcome::default();
        match exchange_https(
            &options.host,
            &raw,
            options.direct_addr,
            files_read,
            &mut outcome.route,
        ) {
            Ok((status, body)) => {
                outcome.status = Some(status);
                outcome.body = body;
            }
            Err(error) => outcome.error = Some(error),
        }
        steps.push(serde_json::json!({"status": outcome.status, "error": outcome.error}));
        let mut lines = String::new();
        for entry in request["transcript"].as_array().into_iter().flatten() {
            let mut entry = entry.clone();
            if let Some(object) = entry.as_object_mut() {
                object.insert("sessionId".into(), session.clone().into());
                object.insert("cwd".into(), cwd.to_string_lossy().into_owned().into());
                // Written now, as Claude Code stamps its entries.
                object.insert(
                    "timestamp".into(),
                    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true).into(),
                );
            }
            lines.push_str(&entry.to_string());
            lines.push('\n');
        }
        if !lines.is_empty() {
            let appended = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&transcript)
                .and_then(|mut file| file.write_all(lines.as_bytes()));
            if let Err(error) = appended {
                outcome.error = Some(format!("transcript: {error}"));
            }
        }
        if !outcome.status.is_some_and(|status| (200..300).contains(&status)) {
            break;
        }
    }
    (outcome, steps)
}
