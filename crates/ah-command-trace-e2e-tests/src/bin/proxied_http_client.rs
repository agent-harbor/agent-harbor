// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An HTTP client that reaches its URL the way an agent redirected through an
//! environment proxy does: reqwest reads `HTTP_PROXY`/`http_proxy` and
//! `NO_PROXY`/`no_proxy` from the environment, as Codex's own HTTP client
//! does. Used by the capture tests' stand-in agents.
//!
//! Usage: `proxied_http_client <url>`. It POSTs one small JSON request to
//! `<url>`, prints the response status and body, and fails on a non-success
//! status.

#![allow(clippy::print_stdout, clippy::disallowed_methods)]

use anyhow::{Context, Result, anyhow, bail};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let url = std::env::args()
        .nth(1)
        .ok_or_else(|| anyhow!("usage: proxied_http_client <url>"))?;
    // The default client: proxies from the environment, as an agent's.
    let client = reqwest::Client::builder().build().context("build the HTTP client")?;
    let response = client
        .post(&url)
        .header("content-type", "application/json")
        .header("authorization", "Bearer test-key-not-a-real-credential")
        .body(r#"{"model":"gpt-5.5","input":"hi"}"#)
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = response.status();
    let body = response.text().await.context("read the response body")?;
    println!("status={} body={body}", status.as_u16());
    if !status.is_success() {
        bail!("POST {url} answered {status}");
    }
    Ok(())
}
