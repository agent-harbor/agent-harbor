// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! `ah server start --rest-tls-dir` and the plain-HTTP guard
//! (`specs/CLI/server.md` § "OPTIONS (REST TLS and first-start init)",
//! milestone M7, approved 2026-11-29 by operator, relayed by fm-mgr).
//!
//! Nothing is mocked: the certificates come from the production
//! `ensure_internal_tls`, the hub is the real `ah server start` process, and
//! the client is a real HTTPS client that trusts only the hub's root. The
//! state and runtime directories are temp directories standing in for
//! `/var/lib/ah` and `/dev/shm/ah-bootstrap`, because the production paths
//! need root. A key owned by another user cannot be created without root;
//! that check is covered by reading `ah_rest_server::tls_serve`.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_rest_server::tls_internal::{
    ROOT_CA_CERT_FILE, SERVER_CHAIN_FILE, SERVER_KEY_FILE, ensure_internal_tls,
};
use anyhow::{Context, Result};

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{ah_bin, canonical_root};

const ANNOUNCEMENT: &str = "[ah-rest-server] Server listening on port ";

struct Hub {
    child: Child,
    output: PathBuf,
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Hub {
    fn spawn(
        root: &Path,
        name: &str,
        args: &[&str],
        env: &[(&str, &str)],
        state_dir: Option<&Path>,
    ) -> Result<Self> {
        let home = root.join(format!("{name}-home"));
        std::fs::create_dir_all(home.join("sockets"))?;
        let output = root.join(format!("{name}.out"));
        let file = std::fs::File::create(&output)?;
        let mut command = Command::new(ah_bin());
        command
            .args([
                "--log-level",
                "info",
                "server",
                "start",
                "--no-access-point-loop",
            ])
            .args(args)
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("AH_DAEMON_PID_FILE", home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", root.join(format!("{name}.sock")))
            .env("AH_SOCKET_DIR", home.join("sockets"))
            .env("AH_DAEMON_DB_PATH", home.join("server.sqlite"))
            .env("AH_PREWARM_ENABLED", "false")
            .env_remove("RUST_LOG")
            .env_remove("AH_HUB_STATE_DIR")
            .env_remove("AH_REST_TLS_DIR")
            .env_remove("AH_REST_HOST")
            .env_remove("AH_REST_PORT")
            .env_remove("AH_API_KEY")
            .env_remove("AH_JWT_SECRET");
        if let Some(state_dir) = state_dir {
            command.env("AH_HUB_STATE_DIR", state_dir);
        }
        let child = command
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::from(file.try_clone()?))
            .stderr(Stdio::from(file))
            .spawn()
            .context("spawn ah server start")?;
        Ok(Self { child, output })
    }

    fn printed(&self) -> String {
        std::fs::read_to_string(&self.output).unwrap_or_default()
    }

    /// The REST port once announced; `Err` carries the output when the hub
    /// exited first or the limit passed.
    fn wait_for_port(&mut self, limit: Duration) -> Result<u16> {
        let started = Instant::now();
        loop {
            let printed = self.printed();
            if let Some(rest) = printed.split(ANNOUNCEMENT).nth(1) {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                if let Ok(port) = digits.parse() {
                    return Ok(port);
                }
            }
            if let Some(status) = self.child.try_wait()? {
                anyhow::bail!("the hub exited ({status}) before listening: {printed}");
            }
            if started.elapsed() > limit {
                anyhow::bail!("the hub did not listen within {limit:?}: {printed}");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The exit status and output of a start expected to refuse.
    fn wait_for_exit(&mut self, limit: Duration) -> Result<(std::process::ExitStatus, String)> {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok((status, self.printed()));
            }
            if started.elapsed() > limit {
                anyhow::bail!("the hub kept running: {}", self.printed());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn issue(dir: &Path) {
    ensure_internal_tls(dir, &["127.0.0.1".to_string(), "localhost".to_string()])
        .expect("issue the internal certificates");
}

fn init_state(root: &Path) -> Result<(PathBuf, PathBuf)> {
    let state = root.join("hub-state");
    let runtime = root.join("hub-runtime");
    std::fs::create_dir_all(&state)?;
    std::fs::create_dir_all(&runtime)?;
    let home = root.join("hub-admin-home");
    std::fs::create_dir_all(&home)?;
    let output = Command::new(ah_bin())
        .args(["server", "bootstrap-token", "--init", "--state-dir"])
        .arg(&state)
        .arg("--runtime-dir")
        .arg(&runtime)
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env_remove("AH_HUB_STATE_DIR")
        .env_remove("AH_BOOTSTRAP_RUNTIME_DIR")
        .stdin(Stdio::null())
        .output()
        .context("run ah server bootstrap-token --init")?;
    anyhow::ensure!(
        output.status.success(),
        "bootstrap-token --init failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok((state, runtime))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn rest_tls_dir_serves_https_and_refuses_bad_files() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let tls = root.join("tls");
    issue(&tls);
    let tls_arg = tls.to_str().context("utf-8 path")?;

    // HTTPS: answers with the dir's certificate, plain HTTP is not served on
    // the same port, and a client that does not trust the hub's root is
    // refused.
    let mut hub = Hub::spawn(
        &root,
        "https",
        &["--rest-port", "0"],
        &[("AH_REST_TLS_DIR", tls_arg)],
        None,
    )?;
    let port = hub.wait_for_port(Duration::from_secs(180))?;
    let trusting = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(&std::fs::read(
            tls.join(ROOT_CA_CERT_FILE),
        )?)?)
        .no_proxy()
        .build()?;
    let healthz = trusting
        .get(format!("https://localhost:{port}/api/v1/healthz"))
        .send()
        .await
        .with_context(|| format!("HTTPS request; {}", hub.printed()))?;
    assert!(healthz.status().is_success(), "{}", hub.printed());
    let plain = reqwest::Client::builder().no_proxy().build()?;
    assert!(
        plain
            .get(format!("http://127.0.0.1:{port}/api/v1/healthz"))
            .send()
            .await
            .is_err()
            || !plain
                .get(format!("http://127.0.0.1:{port}/api/v1/healthz"))
                .send()
                .await?
                .status()
                .is_success(),
        "the TLS port must not answer plain HTTP"
    );
    let strict = reqwest::Client::builder().no_proxy().build()?;
    assert!(
        strict
            .get(format!("https://localhost:{port}/api/v1/healthz"))
            .send()
            .await
            .is_err(),
        "a client without the hub's root must be refused"
    );
    drop(hub);

    // Bad files stop the start, naming the reason.
    let key = tls.join(SERVER_KEY_FILE);
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o640))?;
    let mut wide = Hub::spawn(
        &root,
        "wide",
        &["--rest-port", "0"],
        &[("AH_REST_TLS_DIR", tls_arg)],
        None,
    )?;
    let (status, printed) = wide.wait_for_exit(Duration::from_secs(180))?;
    assert!(!status.success(), "{printed}");
    assert!(printed.contains("0600"), "{printed}");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;

    let missing = root.join("missing-tls");
    std::fs::create_dir_all(&missing)?;
    let mut absent = Hub::spawn(
        &root,
        "absent",
        &["--rest-port", "0"],
        &[("AH_REST_TLS_DIR", missing.to_str().context("utf-8")?)],
        None,
    )?;
    let (status, printed) = absent.wait_for_exit(Duration::from_secs(180))?;
    assert!(!status.success(), "{printed}");
    assert!(printed.contains(SERVER_KEY_FILE), "{printed}");

    let other = root.join("other-tls");
    issue(&other);
    let swapped = root.join("swapped-tls");
    std::fs::create_dir_all(&swapped)?;
    std::fs::copy(tls.join(SERVER_CHAIN_FILE), swapped.join(SERVER_CHAIN_FILE))?;
    std::fs::copy(other.join(SERVER_KEY_FILE), swapped.join(SERVER_KEY_FILE))?;
    std::fs::set_permissions(
        swapped.join(SERVER_KEY_FILE),
        std::fs::Permissions::from_mode(0o600),
    )?;
    let mut mismatched = Hub::spawn(
        &root,
        "mismatched",
        &["--rest-port", "0"],
        &[("AH_REST_TLS_DIR", swapped.to_str().context("utf-8")?)],
        None,
    )?;
    let (status, printed) = mismatched.wait_for_exit(Duration::from_secs(180))?;
    assert!(!status.success(), "{printed}");
    assert!(printed.contains("does not belong"), "{printed}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn non_loopback_bootstrap_hub_needs_tls_or_the_plain_http_flag() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let (state, runtime) = init_state(&root)?;
    let runtime_arg = runtime.to_str().context("utf-8")?.to_string();
    let env = [("AH_BOOTSTRAP_RUNTIME_DIR", runtime_arg.as_str())];

    // Off loopback with a bootstrap state and no TLS: refused.
    let mut refused = Hub::spawn(
        &root,
        "plain-refused",
        &["--rest-host", "0.0.0.0", "--rest-port", "0"],
        &env,
        Some(&state),
    )?;
    let (status, printed) = refused.wait_for_exit(Duration::from_secs(180))?;
    assert!(!status.success(), "{printed}");
    assert!(printed.contains("--rest-allow-plain-http"), "{printed}");

    // The flag allows it.
    let mut allowed = Hub::spawn(
        &root,
        "plain-allowed",
        &[
            "--rest-host",
            "0.0.0.0",
            "--rest-port",
            "0",
            "--rest-allow-plain-http",
        ],
        &env,
        Some(&state),
    )?;
    allowed.wait_for_port(Duration::from_secs(180))?;
    drop(allowed);

    // Loopback needs neither.
    let mut loopback = Hub::spawn(&root, "loopback", &["--rest-port", "0"], &env, Some(&state))?;
    loopback.wait_for_port(Duration::from_secs(180))?;
    Ok(())
}
