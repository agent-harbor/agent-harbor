// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Self-Hosted-Fleet M3 durable OSS hub identity:
//! `test_oss_hub_restart_keeps_enrollments`.
//!
//! Nothing is faked: the hub is a real `ah server start` **process** (REST +
//! fleet QUIC over one SVID CA, API-key authenticated, file-backed SQLite), the
//! executor a real `ah server enrollment-agent` **process** enrolled through
//! the real `ah login --bootstrap-token-file`. The hub is stopped and
//! started three times on the same database and identity paths:
//!
//! 1. **Pre-M3 durable configuration** — `--server-identity files` with an
//!    operator-provisioned CA pair (`--server-ca-cert/--server-ca-key`), the
//!    shared `AH_API_KEY`, no `--server-token-key`. An operator mints a token, the
//!    executor redeems it and connects over mTLS.
//! 2. **Upgrade to the M3 configuration** — the pre-M3 hub is stopped the way
//!    systemd stops it (SIGTERM) and restarted in the default identity mode
//!    with the same CA paths plus `--server-token-key` (absent, so generated).
//!    The CA files are reused byte-for-byte, the token key is created `0600`,
//!    and the executor **reconnects with its original SVID**: same certificate
//!    serial, still exactly one `issued_svids` row, its bootstrap token long
//!    spent. The enrollment daemon keeps running: the pre-M3 hub had a
//!    per-process QUIC stateless-reset key, so only the application close the
//!    hub sends every executor on an orderly shutdown tells the executor its
//!    connection is gone (otherwise it would wait out the hours-long QUIC idle
//!    timeout).
//!    Re-running the same declarative install is a no-op. A second token and
//!    an `ah login`-style session are minted.
//! 3. **Crash restart** — the hub is SIGKILLed (no orderly shutdown, so no
//!    application close) and restarted while the daemon keeps running. The
//!    restarted hub's stateless resets carry the same reset key (derived from
//!    the persistent hub key), so the executor learns its connection is gone
//!    and reconnects on its own; the token minted before the restart redeems
//!    after it (persistent token key) and the session stays valid (session
//!    secret derived from that key).
//!
//! "Reconnects" is proven from the server's own database: the
//! `executor_gateways` row's epoch increases past its pre-restart value with
//! `svid_serial` still equal to the one issued in phase 1, and that column is
//! written from the serial on the *verified* QUIC peer certificate.

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use oss_hub_harness::{ExecutorHost, Hub, TestLog, server_db, wait_for_connection};

const SUITE: &str = "oss-hub-durable-identity-m3";

/// How long an orderly (SIGTERM) hub stop may take, closing the fleet
/// connections included; systemd's default stop timeout is 90 s.
const HUB_STOP_GRACE: Duration = Duration::from_secs(90);

const EXECUTOR_DISPLAY_ID: &str = "hub-m3-executor";
const SECOND_EXECUTOR_DISPLAY_ID: &str = "hub-m3-second";

/// `(serial, count)` of the executor's live issued SVIDs.
async fn issued_svids(db_path: &Path, executor_id: &str) -> Result<(Option<String>, i64)> {
    let pool = server_db(db_path).await?;
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT serial_hex FROM issued_svids WHERE vm_id = ? AND revoked_at IS NULL ORDER BY issued_at",
    )
    .bind(executor_id)
    .fetch_all(&pool)
    .await
    .context("query issued_svids")?;
    pool.close().await;
    Ok((rows.first().map(|row| row.0.clone()), rows.len() as i64))
}

/// Wait until the executor holds a gateway lease with `epoch > after_epoch`
/// on the given SVID serial (any serial when `serial` is `None`); returns
/// `(serial, epoch)`.
/// `--server-identity files` setup (generated here, never printed).
fn provision_operator_ca(cert_path: &Path, key_path: &Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, "Operator Fleet CA");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
        rcgen::KeyUsagePurpose::DigitalSignature,
    ];
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    for (path, contents) in [(key_path, key.serialize_pem()), (cert_path, cert.pem())] {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(contents.as_bytes())?;
    }
    Ok(())
}

fn ca_spki(pem: &str) -> Result<Vec<u8>> {
    let der = rustls_pemfile::certs(&mut pem.as_bytes()).next().context("CA PEM")??;
    let (_, cert) =
        x509_parser::parse_x509_certificate(der.as_ref()).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(cert.public_key().raw.to_vec())
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0)
}

/// Run `ah login --bootstrap-token-file` for the executor from a token file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_oss_hub_restart_keeps_enrollments() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_oss_hub_restart_keeps_enrollments")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let ah_home = tmp.path().join("hub-home");
    let identity_dir = tmp.path().join("hub-identity");
    // The executor shares the hub's AH_HOME, as on a one-machine deployment.
    let executor_host = ExecutorHost {
        home: ah_home.clone(),
        state_dir: tmp.path().join("enrollment-daemon"),
        control_sock: tmp.path().join("enroll.sock"),
        pid_file: tmp.path().join("enroll.pid"),
    };
    let enroll_state = executor_host.state_dir.clone();
    for dir in [&identity_dir, &enroll_state] {
        std::fs::create_dir_all(dir)?;
    }
    let ca_cert = identity_dir.join("executor-ca.crt");
    let ca_key = identity_dir.join("executor-ca.key");
    let token_key = identity_dir.join("token-signing.key");
    let hub = Hub::new(ah_home.clone(), "hub-m3")?;
    log.record(format!(
        "rest={} fleet={}",
        hub.rest_base(),
        hub.fleet_url()
    ));

    // ------------------------------------------------------------------
    // (1) Pre-M3 durable configuration: files mode, operator CA, no
    //     --server-token-key (the API-key hub provisions its default key under
    //     its state directory, Self-Hosted-Fleet.md §3.3).
    // ------------------------------------------------------------------
    provision_operator_ca(&ca_cert, &ca_key)?;
    let (ca_cert_bytes, ca_key_bytes) = (std::fs::read(&ca_cert)?, std::fs::read(&ca_key)?);
    let original_spki = ca_spki(&String::from_utf8(ca_cert_bytes.clone())?)?;
    let path = |p: &Path| p.display().to_string();
    let legacy_identity = vec![
        "--server-identity".to_string(),
        "files".to_string(),
        "--server-ca-cert".to_string(),
        path(&ca_cert),
        "--server-ca-key".to_string(),
        path(&ca_key),
    ];
    let mut server = hub.start(&legacy_identity, &mut log, "phase 1 (pre-M3 files mode)").await?;

    let (token, executor_id) = hub.mint_token(EXECUTOR_DISPLAY_ID).await?;
    let token_file = tmp.path().join("bootstrap-token");
    std::fs::write(&token_file, format!("{token}\n"))?;
    executor_host.enroll_install(&hub, &token_file, &log)?;

    let mut daemon = executor_host.spawn_daemon(&mut log, "enrollment-agent-1", &[])?;

    let (serial, epoch1) =
        wait_for_connection(&hub.db_path, &executor_id, None, 0, &mut log).await?;
    let (first_serial, count) = issued_svids(&hub.db_path, &executor_id).await?;
    assert_eq!(
        first_serial.as_deref(),
        Some(serial.as_str()),
        "the QUIC peer is the issued SVID; {}",
        log.context()
    );
    assert_eq!(count, 1);
    let executor_cert = enroll_state.join("hub").join("hub").join("cert.pem");
    let executor_cert_before = std::fs::read(&executor_cert).with_context(|| {
        format!(
            "the executor stores its SVID at {}; {}",
            executor_cert.display(),
            log.context()
        )
    })?;
    assert!(
        !std::fs::read_to_string(enroll_state.join("hub").join("bootstrap.json"))
            .unwrap_or_default()
            .contains(&token),
        "the redeemed token is scrubbed, so re-enrollment is impossible; {}",
        log.context()
    );

    // ------------------------------------------------------------------
    // (2) Upgrade to the M3 configuration: default mode, same CA paths, a
    //     token key generated on this first start.
    // ------------------------------------------------------------------
    // An orderly stop (what systemd does on upgrade). The successor derives its
    // QUIC stateless-reset key from a token key the pre-M3 hub never used (the
    // default key of phase 1 is a different file), so it cannot reset the
    // executor's connection; only the application close this hub sends on
    // shutdown tells the executor (otherwise it waits out the hours-long QUIC
    // idle timeout). The enrollment daemon is NOT restarted: the same process
    // must reconnect with the SVID it already holds — no token, no
    // re-enrollment.
    server.terminate(HUB_STOP_GRACE, &log)?;
    let m3_identity = vec![
        "--server-ca-cert".to_string(),
        path(&ca_cert),
        "--server-ca-key".to_string(),
        path(&ca_key),
        "--server-token-key".to_string(),
        path(&token_key),
    ];
    let mut server = hub
        .start(
            &m3_identity,
            &mut log,
            "phase 2 (upgrade to M3 configuration)",
        )
        .await?;
    assert_eq!(
        std::fs::read(&ca_cert)?,
        ca_cert_bytes,
        "the existing CA certificate is reused unchanged"
    );
    assert_eq!(
        std::fs::read(&ca_key)?,
        ca_key_bytes,
        "the existing CA key is reused unchanged"
    );
    assert_eq!(
        mode(&token_key),
        0o600,
        "the generated token key is private"
    );
    let token_key_bytes = std::fs::read(&token_key)?;

    let (_, epoch2) =
        wait_for_connection(&hub.db_path, &executor_id, Some(&serial), epoch1, &mut log).await?;
    assert_eq!(
        issued_svids(&hub.db_path, &executor_id).await?.1,
        1,
        "no re-enrollment; {}",
        log.context()
    );
    assert_eq!(
        std::fs::read(&executor_cert)?,
        executor_cert_before,
        "the executor kept its SVID"
    );
    assert!(
        daemon.is_running(),
        "the same daemon process reconnected after the orderly hub stop; {}",
        log.context()
    );

    // The declarative install (what the NixOS module runs at every boot) does
    // not touch an enrolled identity, even with a spent token.
    let rerun = executor_host.enroll_install(&hub, &token_file, &log)?;
    assert!(rerun.contains("left unchanged"), "{rerun}");
    assert_eq!(std::fs::read(&executor_cert)?, executor_cert_before);

    let (second_token, second_executor_id) = hub.mint_token(SECOND_EXECUTOR_DISPLAY_ID).await?;
    let session: serde_json::Value = reqwest::Client::new()
        .post(format!("{}/api/v1/auth/api-key/session", hub.rest_base()))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {}", hub.api_key),
        )
        .json(&serde_json::json!({ "device_name": "m3-test", "scopes": [] }))
        .send()
        .await?
        .error_for_status()
        .context("the API-key exchange works without AH_JWT_SECRET once a token key is configured")?
        .json()
        .await?;
    let access_token = session["access_token"].as_str().context("access_token")?.to_string();

    // ------------------------------------------------------------------
    // (3) Plain restart with the same paths.
    // ------------------------------------------------------------------
    server.stop();
    let mut server = hub.start(&m3_identity, &mut log, "phase 3 (restart)").await?;
    assert_eq!(
        std::fs::read(&token_key)?,
        token_key_bytes,
        "the token key is kept across restarts"
    );
    wait_for_connection(&hub.db_path, &executor_id, Some(&serial), epoch2, &mut log).await?;
    assert!(
        daemon.is_running(),
        "the same daemon process reconnected across the hub restart; {}",
        log.context()
    );
    assert_eq!(
        issued_svids(&hub.db_path, &executor_id).await?.1,
        1,
        "no re-enrollment; {}",
        log.context()
    );

    // A token minted before the restart redeems after it.
    let redeemed = reqwest::Client::new()
        .post(format!("{}/api/v1/executors/enroll", hub.rest_base()))
        .json(&serde_json::json!({
            "method": "jwt_token",
            "proof": { "token": second_token },
            "vm_id": second_executor_id,
        }))
        .send()
        .await?;
    let status = redeemed.status();
    let body: serde_json::Value = redeemed.json().await.unwrap_or_default();
    assert!(
        status.is_success(),
        "pre-restart token must redeem after the restart, got {status}; {}",
        log.context()
    );
    let issued_ca = body["ca_cert_pem"].as_str().context("ca_cert_pem")?;
    assert_eq!(
        ca_spki(issued_ca)?,
        original_spki,
        "new SVIDs still chain to the original CA"
    );

    // A session exchanged before the restart is still accepted.
    let probe = reqwest::Client::new()
        .get(format!("{}/api/v1/executors", hub.rest_base()))
        .bearer_auth(&access_token)
        .send()
        .await?;
    assert!(
        probe.status().is_success(),
        "pre-restart session rejected: {}; {}",
        probe.status(),
        log.context()
    );

    daemon.stop();
    server.stop();
    log.record("passed");
    Ok(())
}
