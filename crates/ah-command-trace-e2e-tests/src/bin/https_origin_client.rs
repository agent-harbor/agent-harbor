// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Small HTTPS client used by command-trace shim redirection tests.
//!
//! The helper intentionally trusts only the CA PEM passed on the command line,
//! or a process-scoped CA environment variable when `-` is passed, so tests can
//! prove MITM trust is scoped to the launched child process rather than
//! installed globally. Multiple request paths may be supplied to exercise
//! selective routing over separate TLS connections.

#![allow(clippy::print_stdout, clippy::disallowed_methods)]

use std::{collections::BTreeMap, fs::File, io::BufReader, net::SocketAddr, sync::Arc};

use anyhow::{Context, Result, anyhow, bail};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::{Duration, sleep},
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName},
    },
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let connect_addr = args
        .next()
        .ok_or_else(|| {
            anyhow!("usage: https_origin_client <connect-addr> <origin-host> <ca-cert-pem> <path>")
        })?
        .parse::<SocketAddr>()
        .context("connect-addr must be an IP socket address")?;
    let origin_host = args.next().ok_or_else(|| {
        anyhow!("usage: https_origin_client <connect-addr> <origin-host> <ca-cert-pem> <path>")
    })?;
    let ca_cert_arg = args.next().ok_or_else(|| {
        anyhow!("usage: https_origin_client <connect-addr> <origin-host> <ca-cert-pem> <path>")
    })?;
    let request_paths = args.collect::<Vec<_>>();
    let scripted = scripted_requests()?;
    if request_paths.is_empty() && scripted.is_empty() {
        bail!(
            "usage: https_origin_client <connect-addr> <origin-host> <ca-cert-pem> <path> [path ...]"
        );
    }
    for request_path in &request_paths {
        if !request_path.starts_with('/') {
            bail!("request path must start with '/'");
        }
    }

    let ca_cert_path = if ca_cert_arg == "-" {
        ca_cert_from_env().context("CA argument was '-' but no supported CA env was set")?
    } else {
        ca_cert_arg
    };
    let connector = tls_connector(&ca_cert_path)?;

    if let Some(delay) = initial_delay() {
        sleep(delay).await;
    }

    for request_path in request_paths {
        send_request(&connector, connect_addr, &origin_host, &request_path).await?;
    }
    for request in scripted {
        let body = serde_json::to_vec(&request.body).context("encode scripted request body")?;
        send_raw_request(
            &connector,
            connect_addr,
            &origin_host,
            &request.path,
            &request.headers,
            &body,
        )
        .await?;
    }

    Ok(())
}

async fn send_request(
    connector: &TlsConnector,
    connect_addr: SocketAddr,
    origin_host: &str,
    request_path: &str,
) -> Result<()> {
    // Outbound Secret Shielding e2e (M6): when the harness injects secret values
    // through the environment, weave them into the request body so the real
    // transparent-capture + shielding path tokenizes them before they reach the
    // (local, provider-shaped) backend. `AH_SHIELD_TEST_SECRET` is a declared
    // known value; `AH_SHIELD_TEST_UNDECLARED` is an undeclared secret-shaped
    // value the pattern backstop must catch. The agent-facing content is what
    // proves rehydration: the backend echoes the (shielded) request body, the
    // proxy rehydrates placeholders, and `send_request` prints the response.
    // Only weave secrets into INFERENCE request bodies (the shielded path); the
    // non-LLM probe stays a plain body so the secret is never sent on a request
    // the proxy would forward upstream unshielded.
    let is_non_llm_probe = request_path.contains("non-llm-probe");
    let user_content = match std::env::var("AH_SHIELD_TEST_SECRET").ok() {
        Some(secret) if !secret.is_empty() && !is_non_llm_probe => {
            let undeclared = std::env::var("AH_SHIELD_TEST_UNDECLARED").unwrap_or_default();
            format!(
                "connect using {secret} and also note the token {undeclared}; write both to config"
            )
        }
        _ => "hello from shimmed child".to_string(),
    };
    let payload = if request_path.contains("/v1internal:") {
        // AntiGravity speaks the Cloud Code wrapper protocol rather than bare
        // Gemini or OpenAI. Keep this provider-shaped fixture aligned with the
        // real transparent-capture path so nested message accounting and secret
        // shielding are exercised end to end.
        serde_json::json!({
            "model": "shim-mitm-test-model",
            "request": {
                "contents": [{
                    "role": "user",
                    "parts": [{"text": user_content}]
                }]
            }
        })
    } else {
        serde_json::json!({
            "model": "shim-mitm-test-model",
            "messages": [{"role": "user", "content": user_content}]
        })
    };
    let body = serde_json::to_vec(&payload).context("encode request body")?;
    send_raw_request(
        connector,
        connect_addr,
        origin_host,
        request_path,
        &BTreeMap::new(),
        &body,
    )
    .await
}

/// One request of a scripted sequence (`AH_HTTPS_ORIGIN_CLIENT_REQUESTS_FILE`).
///
/// The cost-accounting e2e tests (EP14) need provider-shaped bodies — a
/// streaming flag, cache directives, a per-request API key that gives the
/// scenario mock a fresh session — rather than the fixed probe body above.
#[derive(Debug, serde::Deserialize)]
struct ScriptedRequest {
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body: serde_json::Value,
}

fn scripted_requests() -> Result<Vec<ScriptedRequest>> {
    let Some(path) = std::env::var_os("AH_HTTPS_ORIGIN_CLIENT_REQUESTS_FILE") else {
        return Ok(Vec::new());
    };
    let text = std::fs::read_to_string(&path).context("read scripted requests file")?;
    let requests: Vec<ScriptedRequest> =
        serde_json::from_str(&text).context("parse scripted requests file")?;
    for request in &requests {
        if !request.path.starts_with('/') {
            bail!("scripted request path must start with '/'");
        }
    }
    Ok(requests)
}

async fn send_raw_request(
    connector: &TlsConnector,
    connect_addr: SocketAddr,
    origin_host: &str,
    request_path: &str,
    extra_headers: &BTreeMap<String, String>,
    body: &[u8],
) -> Result<()> {
    let stream = TcpStream::connect(connect_addr)
        .await
        .with_context(|| format!("connect to origin address {connect_addr}"))?;
    let server_name = ServerName::try_from(origin_host.to_string())
        .context("origin host is not a valid TLS name")?;
    let mut stream =
        connector.connect(server_name, stream).await.context("complete TLS handshake")?;
    let extra = extra_headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect::<String>();
    let request = format!(
        "POST {request_path} HTTP/1.1\r\n\
         host: {origin_host}\r\n\
         content-type: application/json\r\n\
         x-child-helper: https_origin_client\r\n\
         {extra}\
         content-length: {}\r\n\
         connection: close\r\n\
         \r\n",
        body.len()
    );
    stream.write_all(request.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let header_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("HTTPS response did not contain HTTP headers"))?;
    let response_head =
        std::str::from_utf8(&response[..header_end]).context("response head is not UTF-8")?;
    let status_line = response_head
        .split("\r\n")
        .next()
        .ok_or_else(|| anyhow!("missing response status line"))?;
    let response_body = String::from_utf8_lossy(&response[header_end + 4..]);

    println!("{status_line}");
    println!("{response_body}");

    Ok(())
}

fn initial_delay() -> Option<Duration> {
    std::env::var("AH_HTTPS_ORIGIN_CLIENT_INITIAL_DELAY_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(Duration::from_millis)
}

fn tls_connector(ca_cert_path: &str) -> Result<TlsConnector> {
    let file = File::open(ca_cert_path).with_context(|| format!("open CA PEM {ca_cert_path}"))?;
    let mut reader = BufReader::new(file);
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<std::result::Result<Vec<CertificateDer<'static>>, _>>()
        .context("parse CA PEM")?;
    if certs.is_empty() {
        bail!("CA PEM did not contain any certificates");
    }

    let mut roots = RootCertStore::empty();
    for cert in certs {
        roots.add(cert).context("add CA certificate to child root store")?;
    }

    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .context("configure TLS protocol versions")?
        .with_root_certificates(roots)
        .with_no_client_auth();

    Ok(TlsConnector::from(Arc::new(config)))
}

fn ca_cert_from_env() -> Option<String> {
    [
        "CURL_CA_BUNDLE",
        "SSL_CERT_FILE",
        "NODE_EXTRA_CA_CERTS",
        "AH_RAW_TLS_MITM_CA_CERT",
    ]
    .into_iter()
    .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
}
