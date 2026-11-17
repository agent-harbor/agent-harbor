// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Self-Hosted-Fleet M2 operator-enrollment ergonomics:
//! `test_executors_mint_token_then_enroll_install`.
//!
//! Nothing in this test is faked except the LLM (which never runs here at all):
//!
//! * The server is a real `ah server start` **process**, hosting the real REST
//!   listener and the real fleet QUIC service over one shared in-process SVID
//!   CA, and it is configured with an API key (`AH_API_KEY`) so the operator
//!   mint endpoint is actually authenticated. It is started through the shared
//!   [`oss_hub_harness::Hub`], which gives it its own `HOME` and `AH_LOG_FILE`:
//!   under the test harness a daemon refuses to start when its log or state
//!   would land in the invoking user's real data directory.
//! * The capability is minted by the real `ah executors mint-token` **CLI**,
//!   which resolves a `[servers.<name>]` catalog entry (URL + ApiKey auth) and
//!   calls the real `POST /api/v1/executors/bootstrap-token`.
//! * The enrollment daemon is a real `ah server enrollment-agent` **process**,
//!   fed the minted token through the real `ah login --bootstrap-token-file
//!   --fleet-url --unless-enrolled` (the unattended enrollment form that
//!   replaced `ah enroll install`), redeeming it at the real
//!   `POST /api/v1/executors/enroll` and dialing the real fleet QUIC endpoint
//!   with the returned SVID.
//!
//! The assertions read the **server's own database**, from outside every
//! process, so nothing the test constructs can satisfy them: an `issued_svids`
//! row proves the minted token redeemed against the real server, and an
//! `executor_gateways` row whose `svid_serial` equals that row's serial proves a
//! real mTLS QUIC handshake completed — i.e. the executor connected.

use ah_process_output::ReliableOutput;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;
use oss_hub_harness::{CONNECT_TIMEOUT, ExecutorHost, Hub, TestLog, ah_bin, server_db};

/// Operator-chosen executor id. The server namespaces it per tenant; the
/// response carries the namespaced id this test asserts against.
const EXECUTOR_DISPLAY_ID: &str = "op-fleet-m2";

/// The `executor_gateways` columns this test reads (named to defend against a
/// positional decode silently swapping the serial for the node name).
#[derive(Debug, sqlx::FromRow)]
struct GatewayRow {
    owner_node: Option<String>,
    svid_serial: Option<String>,
    lease_deadline: Option<String>,
    epoch: i64,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_executors_mint_token_then_enroll_install() -> Result<()> {
    let mut log = TestLog::create(
        "executors-mint-token-m2",
        "test_executors_mint_token_then_enroll_install",
    )?;

    let tmp = tempfile::tempdir().context("create tempdir")?;

    // ---------------------------------------------------------------------
    // (1) A real `ah server start`: real REST (api-key-authenticated) + real
    //     fleet QUIC, one shared CA. The harness isolates it (its own HOME,
    //     AH_HOME and AH_LOG_FILE), which the primary-state guard requires.
    // ---------------------------------------------------------------------
    let hub = Hub::new(tmp.path().join("hub-home"), "fleet-m2-operator")?;
    let mut server = hub.start(&[], &mut log, "hub start").await?;
    let rest_base = hub.rest_base();
    let fleet_url = hub.fleet_url();
    log.record(format!("rest_base={rest_base} fleet_url={fleet_url}"));

    // ---------------------------------------------------------------------
    // (2) A `[servers.hub]` catalog entry the mint CLI resolves: URL + the
    //     matching API key. Written under the operator's own AH_HOME-resolved
    //     config, apart from the hub's state.
    // ---------------------------------------------------------------------
    let operator_home = tmp.path().join("operator-home");
    std::fs::create_dir_all(&operator_home).context("create operator home")?;
    std::fs::write(
        operator_home.join("config.toml"),
        format!(
            "[servers.hub]\nurl = \"{rest_base}\"\nauth_mode = \"api_key\"\napi_key = \"{}\"\nenabled = true\n",
            hub.api_key
        ),
    )
    .context("write servers catalog entry")?;

    // ---------------------------------------------------------------------
    // (3) Mint through the real `ah executors mint-token` CLI.
    // ---------------------------------------------------------------------
    let mint_out = Command::new(ah_bin())
        .arg("--json")
        .arg("executors")
        .arg("mint-token")
        .arg("--server")
        .arg("hub")
        .arg("--executor-id")
        .arg(EXECUTOR_DISPLAY_ID)
        .arg("--ttl")
        .arg("15m")
        .env("AH_HOME", &operator_home)
        .env("HOME", &operator_home)
        // Must not leak an ambient server key into the CLI's auth resolver; the
        // key must come from the catalog entry.
        .env_remove("AH_API_KEY")
        .env_remove("AH_API_KEY_FILE")
        .stdin(Stdio::null())
        .reliable_output()
        .with_context(|| format!("run ah executors mint-token; {}", log.context()))?;
    log.record(format!(
        "mint-token status={} stdout={} stderr={}",
        mint_out.status,
        String::from_utf8_lossy(&mint_out.stdout),
        String::from_utf8_lossy(&mint_out.stderr),
    ));
    assert!(
        mint_out.status.success(),
        "ah executors mint-token must succeed; stderr={}; {}",
        String::from_utf8_lossy(&mint_out.stderr),
        log.context()
    );
    let mint: serde_json::Value = serde_json::from_slice(&mint_out.stdout)
        .with_context(|| format!("decode mint-token JSON; {}", log.context()))?;
    let executor_id = mint["executor_id"]
        .as_str()
        .with_context(|| format!("mint output carries executor_id; {}", log.context()))?
        .to_string();
    let bootstrap_token = mint["bootstrap_token"]
        .as_str()
        .with_context(|| format!("mint output carries bootstrap_token; {}", log.context()))?
        .to_string();
    assert_eq!(
        mint["fleet_url"].as_str(),
        Some(fleet_url.as_str()),
        "the mint must hand back the configured fleet QUIC URL; {}",
        log.context()
    );
    let expires_at = mint["expires_at_unix"]
        .as_i64()
        .with_context(|| format!("mint output carries expires_at_unix; {}", log.context()))?;
    let ttl = expires_at - chrono::Utc::now().timestamp();
    assert!(
        (0..=900).contains(&ttl),
        "the capability must be within the 15-minute budget, got {ttl}s; {}",
        log.context()
    );
    assert!(
        executor_id.ends_with(EXECUTOR_DISPLAY_ID),
        "the namespaced executor id must carry the operator display id; got {executor_id}; {}",
        log.context()
    );
    log.record(format!("executor_id={executor_id} ttl={ttl}s"));

    // ---------------------------------------------------------------------
    // (4) Install the enrollment row with the minted token via the real
    //     unattended `ah login --bootstrap-token-file`, then start the real
    //     enrollment daemon on its own isolated host. The daemon redeems the
    //     token itself; nothing here fabricates identity material.
    // ---------------------------------------------------------------------
    let host = ExecutorHost::under(tmp.path(), "executor")?;
    let token_file = tmp.path().join("bootstrap.token");
    std::fs::write(&token_file, format!("{bootstrap_token}\n")).context("write token file")?;
    host.enroll_install(&hub, &token_file, &log)?;
    let mut daemon = host.spawn_daemon(&mut log, "enrollment-agent", &[])?;

    // ---------------------------------------------------------------------
    // (5) Assert against the SERVER's durable state.
    // ---------------------------------------------------------------------
    let pool = server_db(&hub.db_path).await?;

    // (5a) The minted token was redeemed at the real server: an SVID row exists
    //      for the namespaced executor id.
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut svid: Option<(String, String)> = None;
    while Instant::now() < deadline {
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT serial_hex, tenant FROM issued_svids
             WHERE vm_id = ? AND revoked_at IS NULL ORDER BY issued_at DESC LIMIT 1",
        )
        .bind(&executor_id)
        .fetch_optional(&pool)
        .await
        .context("query issued_svids")?;
        if row.is_some() {
            svid = row;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let (serial_hex, tenant) = svid.with_context(|| {
        format!(
            "the enrollment daemon must redeem the minted token against the real server; {}",
            log.context()
        )
    })?;
    log.record(format!("issued_svid serial={serial_hex} tenant={tenant}"));

    // (5b) A real mTLS QUIC connection was accepted: `executor_gateways.svid_serial`
    //      is written from the serial the QUIC layer read off the VERIFIED PEER
    //      CERTIFICATE, so this row cannot exist unless the handshake completed
    //      with exactly the SVID the minted token bought — i.e. the executor
    //      connected.
    let deadline = Instant::now() + CONNECT_TIMEOUT;
    let mut gateway: Option<GatewayRow> = None;
    while Instant::now() < deadline {
        let row: Option<GatewayRow> = sqlx::query_as(
            "SELECT owner_node, svid_serial, lease_deadline, epoch
               FROM executor_gateways WHERE executor_id = ?",
        )
        .bind(&executor_id)
        .fetch_optional(&pool)
        .await
        .context("query executor_gateways")?;
        if row
            .as_ref()
            .is_some_and(|row| row.owner_node.is_some() && row.svid_serial.is_some())
        {
            gateway = row;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let gateway = gateway.with_context(|| {
        format!(
            "the real fleet QUIC listener must accept the daemon's mTLS connection; {}",
            log.context()
        )
    })?;
    log.record(format!(
        "gateway owner={:?} serial={:?} epoch={} deadline={:?}",
        gateway.owner_node, gateway.svid_serial, gateway.epoch, gateway.lease_deadline
    ));
    assert_eq!(
        gateway.svid_serial.as_deref(),
        Some(serial_hex.as_str()),
        "the QUIC peer certificate must be the SVID the minted token bought; {}",
        log.context()
    );

    // The daemon is still running: the connection was not traded for a crash.
    assert!(
        daemon.is_running(),
        "the enrollment daemon must still be running; {}",
        log.context()
    );

    // Tear down explicitly so the temp dir can be removed cleanly.
    pool.close().await;
    daemon.stop();
    server.stop();
    Ok(())
}
