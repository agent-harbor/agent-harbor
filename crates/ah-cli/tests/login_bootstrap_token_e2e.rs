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
//! * `test_bootstrap_token_tls_fingerprint_pinning_on_ip_endpoint` is the
//!   `tls_mode = "internal-ca"` half (One-Click-Cloud-Launchers.md M2). The
//!   internal CA, the server certificate (SAN: the loopback IP the test
//!   dials) and the pinned token come from the real `ah server tls-internal`
//!   and `ah server bootstrap-token --init --tls-ca-cert-file`; the hub is the
//!   real `ah server start`; the client is the real `ah login`. In front of the
//!   hub sits an HTTPS endpoint on an IP address, [`TlsFront`], presenting the
//!   appliance's real `server-chain.crt`. The test checks that the pin is
//!   honoured (the genuine endpoint succeeds, the CA is saved and referenced
//!   by the catalog entry, the daemon self-enrolls and later logins verify
//!   TLS cleanly) and that it fails closed (an endpoint with another root, a
//!   chain without the pinned root and a token with a wrong fingerprint are
//!   each refused before any HTTP request, leaving the hub unclaimed and the
//!   workstation untouched).
//!
//! Nothing is stubbed except the TLS terminator, and that one is stated
//! plainly: the appliance terminates TLS in nginx
//! (`nix/nixos-modules/ah-load-balancer.nix`), which this test cannot start
//! without root and a NixOS host. [`TlsFront`] is a tokio-rustls acceptor that
//! presents the same certificate chain and copies the decrypted bytes to the
//! hub. What it stands in for is only the TLS framing: the certificate, the
//! hub, the token and the client are the production artefacts, so the code
//! under test (the pin verifier, the CA persistence, the catalog reference) is
//! exercised exactly as on an appliance. The nginx side is covered by
//! `nix/nixos-modules/tests/ah-load-balancer-tls-modes-eval-test.nix`.
//!
//! The state and runtime directories are temp directories
//! standing in for `/var/lib/ah` and `/run/ah-bootstrap`, because the
//! production paths need root and the appliance's data volume; the `ah`
//! binaries take them as `--state-dir` / `--runtime-dir`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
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

// ---------------------------------------------------------------------------
// M2: TLS fingerprint pinning on an IP endpoint
// ---------------------------------------------------------------------------

/// An HTTPS endpoint on a loopback IP address in front of the hub: it presents
/// the certificate chain in `chain_file` and forwards the decrypted bytes to
/// `upstream`. Counts the connections whose TLS handshake completed, which is
/// how a test shows that a refused client never got as far as sending a byte
/// of HTTP.
struct TlsFront {
    addr: SocketAddr,
    completed_handshakes: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl TlsFront {
    async fn start(chain_file: &Path, key_file: &Path, upstream: SocketAddr) -> Result<Self> {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};

        let chain: Vec<CertificateDer<'static>> =
            rustls_pemfile::certs(&mut std::fs::read(chain_file)?.as_slice())
                .collect::<Result<_, _>>()
                .context("parse the certificate chain")?;
        let key: PrivateKeyDer<'static> =
            rustls_pemfile::private_key(&mut std::fs::read(key_file)?.as_slice())
                .context("parse the private key")?
                .context("the key file holds no private key")?;
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .context("TLS versions")?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .context("TLS server configuration")?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let completed_handshakes = Arc::new(AtomicUsize::new(0));
        let counter = completed_handshakes.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                let counter = counter.clone();
                tokio::spawn(async move {
                    // A client that refuses the certificate never completes
                    // the handshake, so this returns an error and nothing is
                    // forwarded.
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    counter.fetch_add(1, Ordering::SeqCst);
                    let Ok(mut hub) = tokio::net::TcpStream::connect(upstream).await else {
                        return;
                    };
                    let _ = tokio::io::copy_bidirectional(&mut tls, &mut hub).await;
                });
            }
        });
        Ok(Self {
            addr,
            completed_handshakes,
            task,
        })
    }

    fn url(&self) -> String {
        format!("https://{}", self.addr)
    }

    fn handshakes(&self) -> usize {
        self.completed_handshakes.load(Ordering::SeqCst)
    }
}

impl Drop for TlsFront {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The first certificate of a PEM chain, as a PEM file of its own (a chain
/// that does not carry the root).
fn write_leaf_only(chain_file: &Path, out: &Path) -> Result<()> {
    let text = std::fs::read_to_string(chain_file)?;
    let end = "-----END CERTIFICATE-----";
    let first = text.find(end).context("the chain holds no certificate")? + end.len();
    std::fs::write(out, format!("{}\n", &text[..first]))?;
    Ok(())
}

/// What `ah login` must not have left behind after a refusal.
fn assert_workstation_untouched(user: &UserHost, log: &TestLog) -> Result<()> {
    let config_path = user.ah_home.join("config.toml");
    assert!(
        ah_cli::server_catalog::load_catalog(&config_path)?.is_empty(),
        "a refused claim writes no catalog entry; {}",
        log.context()
    );
    for dir in ["certs", "keys"] {
        let path = user.ah_home.join(dir);
        let entries = std::fs::read_dir(&path).map(|d| d.count()).unwrap_or(0);
        assert_eq!(
            entries,
            0,
            "a refused claim leaves {dir}/ empty; {}",
            log.context()
        );
    }
    Ok(())
}

/// The hub still holds its unredeemed verifier: the refused attempt consumed
/// nothing.
fn assert_hub_unclaimed(state_dir: &Path, log: &TestLog) {
    assert!(
        state_dir.join("bootstrap/bootstrap-token.hash").exists()
            && !state_dir.join("bootstrap/redeemed.marker").exists(),
        "a refused claim must leave the token unredeemed; {}",
        log.context()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_bootstrap_token_tls_fingerprint_pinning_on_ip_endpoint() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_bootstrap_token_tls_fingerprint_pinning_on_ip_endpoint",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state_dir = root.join("hub-state");
    let runtime_dir = root.join("hub-run");

    // --- First boot, internal-ca mode: the real commands ---------------------
    let admin_home = root.join("hub-admin-home");
    std::fs::create_dir_all(&admin_home)?;
    let tls = std::process::Command::new(ah_bin())
        .args([
            "server",
            "tls-internal",
            "--print-fingerprint",
            "--tls-san",
            "127.0.0.1",
        ])
        .arg("--state-dir")
        .arg(&state_dir)
        .env("HOME", &admin_home)
        .env("AH_HOME", &admin_home)
        .env_remove("AH_HUB_STATE_DIR")
        .env_remove("AH_TLS_SANS")
        .stdin(Stdio::null())
        .output()
        .context("run ah server tls-internal")?;
    assert!(
        tls.status.success(),
        "tls-internal must succeed: {}",
        String::from_utf8_lossy(&tls.stderr)
    );
    let fingerprint = String::from_utf8_lossy(&tls.stdout).trim().to_string();
    assert_eq!(fingerprint.len(), 64, "a SHA-256 in hex: {fingerprint}");
    let tls_dir = state_dir.join("identity/tls-internal");
    let root_ca = tls_dir.join("root-ca.crt");
    let init = run_bootstrap_token(
        &root,
        &state_dir,
        &runtime_dir,
        &[
            "--init",
            "--tls-ca-cert-file",
            root_ca.to_str().context("utf-8 path")?,
        ],
        &mut log,
    )?;
    assert!(
        init.status.success(),
        "--init must succeed; {}",
        log.context()
    );
    let shown = run_bootstrap_token(&root, &state_dir, &runtime_dir, &[], &mut log)?;
    let token = String::from_utf8_lossy(&shown.stdout).trim().to_string();
    assert!(
        token.ends_with(&format!("_fp_{fingerprint}")),
        "internal-ca mode embeds the root's SPKI fingerprint in the token: {token}"
    );

    // --- The hub, and three HTTPS endpoints on a loopback IP ----------------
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
    let upstream: SocketAddr = platform
        .rest_base
        .trim_start_matches("http://")
        .parse()
        .context("the hub's REST address")?;
    let chain = tls_dir.join("server-chain.crt");
    let key = tls_dir.join("server.key");
    let genuine = TlsFront::start(&chain, &key, upstream).await?;

    // Another hub's internal CA: well-formed, SAN 127.0.0.1, different root.
    let other_dir = root.join("other-tls");
    ah_rest_server::tls_internal::ensure_internal_tls(&other_dir, &["127.0.0.1".to_string()])?;
    let impostor = TlsFront::start(
        &other_dir.join("server-chain.crt"),
        &other_dir.join("server.key"),
        upstream,
    )
    .await?;
    // The right server certificate, sent without the root that vouches for it.
    let leaf_only_chain: PathBuf = root.join("leaf-only.crt");
    write_leaf_only(&chain, &leaf_only_chain)?;
    let rootless = TlsFront::start(&leaf_only_chain, &key, upstream).await?;

    // Control: the endpoint is a genuine HTTPS server that no system root
    // vouches for, so a client that trusts only the system roots refuses it.
    assert!(
        reqwest::Client::new()
            .get(format!("{}/api/v1/executors", genuine.url()))
            .send()
            .await
            .is_err(),
        "the internal CA is unknown to the system trust store"
    );

    let user = UserHost::new(&root)?;
    let _daemon_stop = DaemonStop(&user);
    let claim = |server: String, token: String| {
        // `--json` keeps stdout machine-readable; failures go to stderr.
        move |user: &UserHost, log: &mut TestLog| {
            user.run_ah(
                &[
                    "login",
                    "--server",
                    &server,
                    "--bootstrap-token",
                    &token,
                    "--device-name",
                    "workstation-1",
                    "--json",
                ],
                log,
            )
        }
    };

    // --- Fail closed: another root ------------------------------------------
    let refused = claim(impostor.url(), token.clone())(&user, &mut log)?;
    assert!(!refused.status.success(), "{}", log.context());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("does not contain the root CA pinned"),
        "the refusal names the pin: {stderr}"
    );
    assert!(
        !stderr.contains(&token),
        "the token is never echoed: {stderr}"
    );
    assert_eq!(
        impostor.handshakes(),
        0,
        "the client abandoned the handshake"
    );
    assert_hub_unclaimed(&state_dir, &log);
    assert_workstation_untouched(&user, &log)?;

    // --- Fail closed: the right certificate, but no root in the chain -------
    let refused = claim(rootless.url(), token.clone())(&user, &mut log)?;
    assert!(!refused.status.success(), "{}", log.context());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("does not contain the root CA pinned"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(rootless.handshakes(), 0);
    assert_hub_unclaimed(&state_dir, &log);

    // --- Fail closed: the genuine endpoint, a token with another fingerprint --
    let flipped = {
        let mut bytes = fingerprint.clone().into_bytes();
        let last = bytes.len() - 1;
        bytes[last] = if bytes[last] == b'0' { b'1' } else { b'0' };
        let wrong = String::from_utf8(bytes)?;
        token.replace(&fingerprint, &wrong)
    };
    assert_ne!(flipped, token);
    let refused = claim(genuine.url(), flipped)(&user, &mut log)?;
    assert!(!refused.status.success(), "{}", log.context());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("does not contain the root CA pinned"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(genuine.handshakes(), 0, "no byte of HTTP reached the hub");
    assert_hub_unclaimed(&state_dir, &log);
    assert_workstation_untouched(&user, &log)?;

    // --- Fail closed: a malformed pin ----------------------------------------
    let malformed = token.replace(&fingerprint, "not-a-fingerprint");
    let refused = claim(genuine.url(), malformed)(&user, &mut log)?;
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("not a SHA-256 fingerprint"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_hub_unclaimed(&state_dir, &log);

    // --- The match: the pin is verified and the claim succeeds ---------------
    let login = claim(genuine.url(), token.clone())(&user, &mut log)?;
    assert!(
        login.status.success(),
        "a matching pin must succeed; {}",
        log.context()
    );
    assert!(genuine.handshakes() >= 1);
    let json = login_json(&login, &log)?;
    assert_eq!(json["auth"].as_str(), Some("bootstrap_token"));
    assert_eq!(json["server"].as_str(), Some(genuine.url().as_str()));
    let server_name = json["server_name"].as_str().context("server_name")?.to_string();
    assert_eq!(server_name, format!("127.0.0.1-{}", genuine.addr.port()));

    // The CA is stored under <config dir>/certs/<name>.crt and the catalog
    // entry references it.
    let config_path = user.ah_home.join("config.toml");
    let catalog = ah_cli::server_catalog::load_catalog(&config_path)?;
    let entry = catalog.get(&server_name).context("the catalog holds the hub")?;
    assert_eq!(entry.url, genuine.url());
    let ca_file = entry.ca_cert_file.clone().context("the entry references the pinned CA")?;
    assert_eq!(
        ca_file,
        user.ah_home.join("certs").join(format!("{server_name}.crt"))
    );
    let saved = std::fs::read(&ca_file).context("the CA certificate was stored")?;
    assert_eq!(
        ah_rest_server::tls_internal::spki_sha256_hex_of_pem(&saved)?,
        fingerprint,
        "the stored certificate is the pinned root"
    );
    assert!(
        !std::fs::read_to_string(&config_path)?.contains("BEGIN CERTIFICATE"),
        "config.toml references the file; it does not embed the certificate"
    );
    let api_key_file = entry.api_key_file.clone().context("key file")?;
    let api_key = std::fs::read_to_string(&api_key_file)?.trim().to_string();

    // Later connections verify cleanly. Without the saved CA the endpoint is
    // refused; with it the durable key authenticates over TLS.
    let executors = format!("{}/api/v1/executors", genuine.url());
    assert!(reqwest::Client::new().get(&executors).send().await.is_err());
    let trusting = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&saved)?)
        .build()?;
    assert_eq!(
        trusting
            .get(&executors)
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
            .send()
            .await?
            .status(),
        reqwest::StatusCode::OK,
        "the stored root verifies the hub's certificate for the IP address"
    );

    // `ah login --server <name>` (the API-key exchange, over TLS verified
    // against the catalog's CA) works from the saved entry.
    let relogin = user.run_ah(&["login", "--server", &server_name, "--json"], &mut log)?;
    assert!(
        relogin.status.success(),
        "a later login verifies the hub through the saved CA; {}",
        log.context()
    );
    assert_eq!(
        login_json(&relogin, &log)?["auth"].as_str(),
        Some("api_key")
    );

    // The workstation's daemon trusts the CA too: it self-enrolls as the hub's
    // first executor over the same HTTPS address.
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
    assert!(
        has_auto,
        "the daemon must self-enroll over the pinned HTTPS endpoint; registry={:?}; {}",
        user.registry().enrollments,
        log.context()
    );
    let registry = user.registry();
    let auto = registry
        .enrollments
        .iter()
        .find(|row| row.source == EnrollmentSource::Auto)
        .expect("just asserted");
    assert_eq!(auto.remote_server, genuine.url());
    let pool = server_db(&platform.db_path).await?;
    wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;

    // --- Single use, still: the pin does not weaken redemption ---------------
    let replay = claim(genuine.url(), token.clone())(&user, &mut log)?;
    assert!(!replay.status.success());
    assert!(
        String::from_utf8_lossy(&replay.stderr).contains("410"),
        "{}",
        String::from_utf8_lossy(&replay.stderr)
    );

    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}
