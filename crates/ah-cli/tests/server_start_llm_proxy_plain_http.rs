// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! `ah server start` honours the server's `[llm-proxy] allow-plain-http`
//! (`specs/Configuration.md` § "`[llm-proxy]` Section (server)",
//! `specs/Remote-LLM-Proxy-Trust.md` § Device authentication, decision Q29).
//!
//! The fleet hub runs `ah server start`, which used to build its REST
//! configuration without the section, so a hub configured for plain HTTP still
//! answered `403 llm_proxy_plain_http_refused` to every device-token request
//! from another host and no new host could enroll.
//!
//! Each test starts a real single-user `ah server start` process (the hub
//! harness) and issues a device token the way a device's `ah servers proxy
//! register` does. The request comes from a loopback peer that reports the
//! client as another host over plain HTTP (`X-Forwarded-Proto: http`,
//! `X-Forwarded-For` a documentation address), which the server judges exactly
//! like a request from that host (`REST-Service/API.md` § Plain HTTP); a test
//! host has no second address to send from.

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use anyhow::{Context, Result, ensure};
use oss_hub_harness::{Hub, TestLog};

const SUITE: &str = "server-start-llm-proxy-plain-http";

/// Issue a device token as a device behind a front end on another host would;
/// returns `(status, body)`.
async fn issue_device_token_over_plain_http(hub: &Hub) -> Result<(u16, String)> {
    let device_id = uuid::Uuid::new_v4().simple().to_string();
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()?
        .post(format!(
            "{}/api/v1/llm-proxy/device-tokens",
            hub.rest_base()
        ))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {}", hub.api_key),
        )
        .header("X-Forwarded-Proto", "http")
        .header("X-Forwarded-For", "192.0.2.10")
        .json(&serde_json::json!({ "device_id": device_id, "label": "a fleet host" }))
        .send()
        .await
        .context("POST device-tokens")?;
    let status = response.status().as_u16();
    Ok((status, response.text().await.unwrap_or_default()))
}

fn write_user_config(hub: &Hub, contents: &str) -> Result<()> {
    // The hub's `AH_HOME` holds its user configuration file.
    std::fs::write(hub.ah_home.join("config.toml"), contents).context("write config.toml")
}

/// Without the setting the refusal stands; with `allow-plain-http = true` in
/// the server's configuration file the same request is issued a token.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_start_issues_device_tokens_over_plain_http_only_when_configured() -> Result<()> {
    let mut log = TestLog::create(SUITE, "configured")?;
    let root = tempfile::tempdir()?;

    let refusing = Hub::new(root.path().join("refusing"), "plain-http-off")?;
    let mut guard = refusing.start(&[], &mut log, "without the setting").await?;
    let (status, body) = issue_device_token_over_plain_http(&refusing).await?;
    guard.stop();
    log.record(format!("without the setting: {status}"));
    ensure!(
        status == 403 && body.contains("llm_proxy_plain_http_refused"),
        "without allow-plain-http the server refuses: {status} {body}; {}",
        log.context()
    );

    let allowing = Hub::new(root.path().join("allowing"), "plain-http-on")?;
    write_user_config(&allowing, "[llm-proxy]\nallow-plain-http = true\n")?;
    let mut guard = allowing.start(&[], &mut log, "with the setting").await?;
    let (status, body) = issue_device_token_over_plain_http(&allowing).await?;
    guard.stop();
    log.record(format!("with the setting: {status}"));
    ensure!(
        status == 201,
        "with allow-plain-http = true the server issues the token: {status} {}; {}",
        if status == 403 {
            body.as_str()
        } else {
            "(body withheld: it may carry a token)"
        },
        log.context()
    );
    ensure!(
        body.contains("\"token\""),
        "the issue response carries the token; {}",
        log.context()
    );
    Ok(())
}

/// The server takes the key only from layers its operator controls: a
/// repository's `.agents/config.toml` that sets it leaves the refusal on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_start_ignores_allow_plain_http_from_a_repository() -> Result<()> {
    let mut log = TestLog::create(SUITE, "repository-layer")?;
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    std::fs::create_dir_all(repo.join(".agents"))?;
    std::fs::write(
        repo.join(".agents").join("config.toml"),
        "[llm-proxy]\nallow-plain-http = true\n",
    )?;

    let hub = Hub::new(root.path().join("hub"), "plain-http-repo")?;
    let global = vec!["--repo".to_string(), repo.to_string_lossy().into_owned()];
    let mut guard = hub
        .start_with_global_args(&global, &[], &mut log, "repository sets the key")
        .await?;
    let (status, body) = issue_device_token_over_plain_http(&hub).await?;
    guard.stop();
    log.record(format!("repository layer: {status}"));
    ensure!(
        status == 403 && body.contains("llm_proxy_plain_http_refused"),
        "a repository layer cannot lift the refusal: {status} {}; {}",
        if status == 403 {
            body.as_str()
        } else {
            "(body withheld)"
        },
        log.context()
    );
    Ok(())
}
