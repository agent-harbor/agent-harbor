// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! `ah login --server <url> --bootstrap-token <token>`
//! (One-Click-Cloud-Launchers.md § "Initial Admin Bootstrap Token"):
//!
//! * `test_login_with_bootstrap_token_enrolls_workstation` is the whole
//!   onboarding story on real components. The hub's first-boot step is the
//!   real `ah server bootstrap-token --init`; the hub is a real `ah server
//!   start` (REST + fleet QUIC) configured the way the appliance unit configures
//!   it (no API key, no session secret, only the state directory and the
//!   identity `--init` created); the workstation is a real `ah` with its own
//!   HOME. The test then claims the hub with `ah login`, and checks that the
//!   hub is saved in the workstation's catalog, the session is stored, the
//!   durable key authenticates, the per-user daemon self-enrolls as the hub's
//!   first executor, and the token cannot be used a second time.
//!
//! Nothing is stubbed. The state and runtime directories are temp directories
//! standing in for `/var/lib/ah` and `/run/ah-bootstrap`, because the
//! production paths need root and the appliance's data volume; the `ah`
//! binaries take them as `--state-dir` / `--runtime-dir`.

use std::process::Stdio;
use std::time::{Duration, Instant};

use ah_enroll_config::EnrollmentSource;
use anyhow::{Context, Result};
use serde_json::Value;

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    BootstrapHub, ENROLL_TIMEOUT, READY_TIMEOUT, TestLog, UserHost, ah_bin,
    assert_no_enroll_invocation, canonical_root, list_executors_authed, server_db,
    signal_daemon_stop, start_platform_bootstrap_hub, wait_for_claimed_gateway, wait_for_pid_file,
    wait_until,
};

const SUITE: &str = "login-bootstrap-token-e2e";

/// Stops the per-user daemon `ah login` spawned when the test ends, pass or
/// fail, so no daemon outlives its temp HOME.
struct DaemonStop<'a>(&'a UserHost);

impl Drop for DaemonStop<'_> {
    fn drop(&mut self) {
        if self.0.daemon_pid().is_some() {
            let _ = signal_daemon_stop(self.0);
        }
    }
}

/// Run `ah server bootstrap-token <args>` as the appliance would, with the
/// state and runtime directories given on the command line.
fn run_bootstrap_token(
    root: &std::path::Path,
    state_dir: &std::path::Path,
    runtime_dir: &std::path::Path,
    extra: &[&str],
    log: &mut TestLog,
) -> Result<std::process::Output> {
    let home = root.join("hub-admin-home");
    std::fs::create_dir_all(&home).context("create the hub admin HOME")?;
    let output = std::process::Command::new(ah_bin())
        .args(["server", "bootstrap-token"])
        .args(extra)
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--runtime-dir")
        .arg(runtime_dir)
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env_remove("AH_HUB_STATE_DIR")
        .env_remove("AH_BOOTSTRAP_RUNTIME_DIR")
        .stdin(Stdio::null())
        .output()
        .context("run ah server bootstrap-token")?;
    log.record(format!(
        "$ ah server bootstrap-token {}\nstatus={:?}\n--- stderr ---\n{}\n",
        extra.join(" "),
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    ));
    Ok(output)
}

fn login_json(output: &std::process::Output, log: &TestLog) -> Result<Value> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "ah login --json must emit JSON: {stdout}; {}",
            log.context()
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_with_bootstrap_token_enrolls_workstation() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_login_with_bootstrap_token_enrolls_workstation")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");

    // --- First boot on the hub: the real `--init` -------------------------
    let init = run_bootstrap_token(&root, &state_dir, &runtime_dir, &["--init"], &mut log)?;
    assert!(
        init.status.success(),
        "--init must succeed; {}",
        log.context()
    );
    let shown = run_bootstrap_token(&root, &state_dir, &runtime_dir, &[], &mut log)?;
    assert!(
        shown.status.success(),
        "showing the token; {}",
        log.context()
    );
    let token = String::from_utf8_lossy(&shown.stdout).trim().to_string();
    assert!(token.starts_with("bootstrap_v1_"), "token shape: {token}");
    assert!(
        !String::from_utf8_lossy(&init.stdout).contains(&token),
        "--init must not print the token (a unit's output reaches the journal)"
    );
    for file in ["ca.crt", "ca.key", "token.key"] {
        assert!(
            state_dir.join("identity").join(file).is_file(),
            "--init must create identity/{file}"
        );
    }

    // --- The hub, configured as the appliance unit configures it -----------
    let mut platform = start_platform_bootstrap_hub(
        &root,
        &mut log,
        &BootstrapHub {
            state_dir: &state_dir,
            runtime_dir: &runtime_dir,
            extra_env: &[],
        },
    )
    .await?;
    let http = reqwest::Client::new();
    let executors_url = format!("{}/api/v1/executors", platform.rest_base);
    assert_eq!(
        http.get(&executors_url).send().await?.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "an unclaimed hub must refuse credential-less requests"
    );

    let user = UserHost::new(&root)?;
    let _daemon_stop = DaemonStop(&user);

    // --- A wrong token is refused and leaves the workstation untouched -----
    let wrong = format!("bootstrap_v1_{}", "z".repeat(43));
    let rejected = user.run_ah(
        &[
            "login",
            "--server",
            &platform.rest_base,
            "--bootstrap-token",
            &wrong,
            "--json",
        ],
        &mut log,
    )?;
    assert!(
        !rejected.status.success(),
        "a wrong bootstrap token must fail the login; {}",
        log.context()
    );
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        stderr.contains("401"),
        "the failure names the 401: {stderr}"
    );
    assert!(
        !stderr.contains(&wrong),
        "the error must not echo the token: {stderr}"
    );
    let config_path = user.ah_home.join("config.toml");
    assert!(
        ah_cli::server_catalog::load_catalog(&config_path)?.is_empty(),
        "a rejected claim must not write a catalog entry"
    );

    // --- The claim: the whole act ------------------------------------------
    let login = user.run_ah(
        &[
            "login",
            "--server",
            &platform.rest_base,
            "--bootstrap-token",
            &token,
            "--device-name",
            "workstation-1",
            "--json",
        ],
        &mut log,
    )?;
    assert!(
        login.status.success(),
        "ah login --bootstrap-token must succeed; {}",
        log.context()
    );
    let json = login_json(&login, &log)?;
    assert_eq!(json["auth"].as_str(), Some("bootstrap_token"));
    assert_eq!(json["server"].as_str(), Some(platform.rest_base.as_str()));
    let server_name = json["server_name"].as_str().context("server_name")?.to_string();
    assert!(
        !String::from_utf8_lossy(&login.stdout).contains(&token),
        "the login output must not echo the token"
    );

    // --- The [servers.<name>] catalog entry --------------------------------
    let catalog = ah_cli::server_catalog::load_catalog(&config_path)?;
    let entry = catalog
        .get(&server_name)
        .with_context(|| format!("the catalog must hold '{server_name}'; {}", log.context()))?;
    assert_eq!(entry.url, platform.rest_base);
    assert_eq!(
        entry.auth_mode,
        ah_config_types::server::ServerAuthMode::ApiKey
    );
    assert!(entry.enabled);
    assert!(
        entry.api_key.is_none(),
        "the key must not be inlined in config.toml"
    );
    let key_file = entry.api_key_file.clone().context("the entry references a key file")?;
    let api_key = std::fs::read_to_string(&key_file)
        .with_context(|| format!("read the key file {}", key_file.display()))?
        .trim()
        .to_string();
    assert!(
        api_key.starts_with("ahk_"),
        "the durable owner key was stored"
    );
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&key_file)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the key file is private");
    }
    assert!(
        !std::fs::read_to_string(&config_path)?.contains(&api_key),
        "config.toml must not contain the key"
    );

    // --- The session was stored, and never holds the key --------------------
    let session_path = json["session_path"].as_str().context("session_path")?.to_string();
    let session_raw = std::fs::read_to_string(&session_path).context("read the session store")?;
    assert!(!session_raw.contains(&api_key));
    let store = ah_cli::login::session::SessionStore::load(std::path::Path::new(&session_path))?;
    let session = store
        .get(&platform.rest_base)
        .with_context(|| format!("a session for the hub is stored; {}", log.context()))?;
    assert_eq!(session.device_name.as_deref(), Some("workstation-1"));
    assert!(!session.refresh_token.is_empty());

    // --- The credentials work against the hub, with no restart --------------
    assert_eq!(
        http.get(&executors_url)
            .bearer_auth(&session.access_token)
            .send()
            .await?
            .status(),
        reqwest::StatusCode::OK,
        "the stored session authenticates"
    );
    assert_eq!(
        http.get(&executors_url)
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::OK,
        "the durable key authenticates"
    );
    let hub_files = std::fs::read_to_string(state_dir.join("api-keys/owner.hash"))?;
    assert!(!hub_files.contains(&api_key), "the hub keeps only a hash");
    assert!(
        !state_dir.join("bootstrap/bootstrap-token.hash").exists()
            && state_dir.join("bootstrap/redeemed.marker").exists(),
        "the hub consumed the token"
    );

    // --- The workstation's daemon self-enrolled as the first executor -------
    wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false).await.with_context(|| {
        format!(
            "`ah login` must spawn the per-user daemon; {}",
            log.context()
        )
    })?;
    let has_auto = wait_until(ENROLL_TIMEOUT, || {
        user.registry()
            .enrollments
            .iter()
            .any(|row| row.source == EnrollmentSource::Auto)
    })
    .await;
    let registry = user.registry();
    assert!(
        has_auto,
        "the daemon must write a `source = auto` enrollment row; registry={:?}; {}",
        registry.enrollments,
        log.context()
    );
    let auto = registry
        .enrollments
        .iter()
        .find(|row| row.source == EnrollmentSource::Auto)
        .expect("just asserted");
    assert_eq!(auto.remote_server, platform.rest_base);
    assert_eq!(
        auto.fleet_url.as_deref(),
        Some(platform.fleet_url.as_str()),
        "the enrollment dials the hub's fleet gateway; {}",
        log.context()
    );

    let pool = server_db(&platform.db_path).await?;
    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    let serial = gateway.svid_serial.clone().context("claimed rows carry a serial")?;
    let owner: Option<String> =
        sqlx::query_scalar("SELECT owner_user_id FROM issued_svids WHERE serial_hex = ?")
            .bind(&serial)
            .fetch_optional(&pool)
            .await
            .context("query issued_svids")?
            .flatten();
    assert_eq!(
        owner.as_deref(),
        Some("single-user"),
        "the SVID is owned by the deployment owner the claim's session names; {}",
        log.context()
    );
    let deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut listed = None;
    while Instant::now() < deadline {
        let executors = list_executors_authed(&platform.rest_base, Some(&api_key))
            .await
            .unwrap_or_default();
        listed = executors.into_iter().find(|item| {
            item.get("id").and_then(Value::as_str) == Some(gateway.executor_id.as_str())
                && item.get("source").and_then(Value::as_str) == Some("auto")
        });
        if listed.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let listed = listed.with_context(|| {
        format!(
            "the hub must list the workstation as a self-enrolled executor; {}",
            log.context()
        )
    })?;
    assert_eq!(
        listed.get("health").and_then(Value::as_str),
        Some("healthy")
    );
    assert_no_enroll_invocation(&user, &log);

    // --- Single use: the same token cannot claim the hub again ---------------
    let replay = user.run_ah(
        &[
            "login",
            "--server",
            &platform.rest_base,
            "--bootstrap-token",
            &token,
            "--json",
        ],
        &mut log,
    )?;
    assert!(
        !replay.status.success(),
        "a replayed token must fail; {}",
        log.context()
    );
    assert!(
        String::from_utf8_lossy(&replay.stderr).contains("410"),
        "the replay names the 410 Gone: {}",
        String::from_utf8_lossy(&replay.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&key_file)?.trim(),
        api_key,
        "a failed replay must not touch the stored key"
    );

    // --- Later logins need only the stored key ------------------------------
    let relogin = user.run_ah(&["login", "--server", &server_name, "--json"], &mut log)?;
    assert!(
        relogin.status.success(),
        "`ah login --server <name>` works from the saved catalog entry; {}",
        log.context()
    );
    assert_eq!(
        login_json(&relogin, &log)?["auth"].as_str(),
        Some("api_key")
    );

    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}
