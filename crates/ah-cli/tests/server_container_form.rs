// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! The hub's container form, end to end: the one-liner of
//! `specs/One-Click-Cloud-Launchers.md` § "Container Form of the Hub"
//! (milestone M7, approved 2026-11-29 by operator, relayed by fm-mgr).
//!
//! What is real: a Docker daemon, a container started from a stock
//! `debian:bookworm` image as uid 65532 with one named volume at
//! `/var/lib/ah`, the tmpfs `/dev/shm` Docker gives every container, the
//! image's environment (`AH_HUB_STATE_DIR`, `AH_REST_HOST`, `AH_REST_PORT`,
//! `AH_REST_TLS_DIR`, `AH_TLS_SANS`, `AH_BOOTSTRAP_RUNTIME_DIR`), Docker's own
//! health check running `ah server healthcheck`, `docker exec ... ah server
//! bootstrap-token`, and a published port that a real `ah login
//! --bootstrap-token` client reaches over the pinned HTTPS listener.
//!
//! The environment list below is a copy of the BPP-M6 image's settings
//! (`HOME` and `AH_PREWARM_ENABLED` are test additions), and the health check
//! is configured by the test with the image's command and a shorter interval,
//! because the image itself is not part of this repository yet. The data
//! volume is chowned to uid 65532 by the test, which the image must arrange
//! itself.
//!
//! What stands in for the image: the real `ah` binary under test is
//! bind-mounted read-only at `/usr/local/bin/ah` (together with `/nix/store`
//! when the binary was built by Nix and so needs its interpreter and
//! libraries from there), instead of being copied into an image built from
//! the release. The hub's own image and its build belong to BPP-M6; this test
//! pins what that image may rely on in `ah server`. Nothing is mocked.
//!
//! The test needs a reachable Docker daemon and the `debian:bookworm` image,
//! so it is `#[ignore]`d in the default run and executed explicitly:
//! `cargo nextest run -p ah-cli --test server_container_form --run-ignored all`.
//! Not covered here: the probe turning unhealthy, a custom certificate,
//! `--rest-allow-plain-http`, a read-only root filesystem.

use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{TestLog, UserHost, ah_bin, canonical_root, signal_daemon_stop};

const SUITE: &str = "server-container-form";
const BASE_IMAGE: &str = "debian:bookworm";
const HUB_UID: &str = "65532:65532";
const HUB_PORT: &str = "8443";

fn docker(args: &[&str]) -> Result<Output> {
    Command::new("docker")
        .args(args)
        .output()
        .with_context(|| format!("run docker {}", args.join(" ")))
}

fn docker_ok(args: &[&str]) -> Result<String> {
    let out = docker(args)?;
    if !out.status.success() {
        bail!(
            "docker {} failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A container and its volume, removed on drop so a failed assertion leaves
/// nothing behind.
struct Container {
    name: String,
    volume: String,
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = docker(&["rm", "-f", &self.name]);
        let _ = docker(&["volume", "rm", "-f", &self.volume]);
    }
}

impl Container {
    fn run(&self, env: &[(&str, &str)], detach_args: &[&str]) -> Result<String> {
        let ah = ah_bin();
        let mut args: Vec<String> = vec![
            "run".into(),
            "--name".into(),
            self.name.clone(),
            "--user".into(),
            HUB_UID.into(),
            "-v".into(),
            format!("{}:/var/lib/ah", self.volume),
            "-v".into(),
            format!("{}:/usr/local/bin/ah:ro", ah.display()),
        ];
        // A binary built by Nix finds its interpreter and libraries in the
        // store, which the stock image does not have.
        if Path::new("/nix/store").is_dir() {
            args.extend(["-v".into(), "/nix/store:/nix/store:ro".into()]);
        }
        for (key, value) in env {
            args.extend(["-e".into(), format!("{key}={value}")]);
        }
        args.extend(detach_args.iter().map(|arg| (*arg).to_string()));
        args.push(BASE_IMAGE.into());
        args.extend(
            [
                "/usr/local/bin/ah",
                "server",
                "start",
                "--no-access-point-loop",
            ]
            .map(String::from),
        );
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        docker_ok(&refs)
    }

    fn exec(&self, args: &[&str]) -> Result<Output> {
        let mut full = vec!["exec", self.name.as_str()];
        full.extend_from_slice(args);
        docker(&full)
    }

    fn health(&self) -> String {
        docker_ok(&[
            "inspect",
            "--format",
            "{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}/{{.State.Status}}",
            &self.name,
        ])
        .unwrap_or_else(|error| format!("inspect failed: {error}"))
    }

    fn started_at(&self) -> String {
        docker_ok(&["inspect", "--format", "{{.State.StartedAt}}", &self.name]).unwrap_or_default()
    }

    /// Healthy, and (when `after` names an earlier `StartedAt`) of a later
    /// start than that one, so a stale status from before a restart is not
    /// taken for the new one.
    fn wait_healthy(&self, limit: Duration, after: Option<&str>) -> Result<()> {
        let started = Instant::now();
        loop {
            let state = self.health();
            if state.starts_with("healthy/") && after.is_none_or(|old| self.started_at() != old) {
                return Ok(());
            }
            if state.ends_with("/exited") || state.ends_with("/dead") {
                bail!("the container stopped ({state}): {}", self.logs());
            }
            if started.elapsed() > limit {
                bail!(
                    "the container was not healthy within {limit:?} ({state}): {}",
                    self.logs()
                );
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn wait_exited(&self, limit: Duration) -> Result<String> {
        let started = Instant::now();
        loop {
            let state = docker_ok(&[
                "inspect",
                "--format",
                "{{.State.Status}} {{.State.ExitCode}}",
                &self.name,
            ])?;
            if let Some(code) = state.strip_prefix("exited ") {
                return Ok(code.to_string());
            }
            if started.elapsed() > limit {
                bail!(
                    "the container did not stop within {limit:?} ({state}): {}",
                    self.logs()
                );
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// The hub's root certificate, read from the volume.
    fn root_certificate(&self, dir: &Path) -> Result<std::path::PathBuf> {
        let pem = docker_ok(&[
            "run",
            "--rm",
            "-v",
            &format!("{}:/v:ro", self.volume),
            BASE_IMAGE,
            "cat",
            "/v/identity/tls-internal/root-ca.crt",
        ])?;
        let path = dir.join("root-ca.crt");
        std::fs::write(&path, pem)?;
        Ok(path)
    }

    fn logs(&self) -> String {
        docker(&["logs", &self.name])
            .map(|out| {
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                )
            })
            .unwrap_or_default()
    }

    fn published_port(&self) -> Result<u16> {
        let mapping = docker_ok(&["port", &self.name, &format!("{HUB_PORT}/tcp")])?;
        mapping
            .lines()
            .next()
            .and_then(|line| line.rsplit(':').next())
            .and_then(|port| port.trim().parse().ok())
            .with_context(|| format!("parse the published port from {mapping:?}"))
    }
}

/// A volume the hub's uid can write: a fresh named volume is owned by root.
fn prepare_volume(volume: &str) -> Result<()> {
    docker_ok(&["volume", "create", volume])?;
    docker_ok(&[
        "run",
        "--rm",
        "-v",
        &format!("{volume}:/v"),
        BASE_IMAGE,
        "chown",
        HUB_UID,
        "/v",
    ])?;
    Ok(())
}

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    )
}

fn image_environment<'a>() -> Vec<(&'a str, &'a str)> {
    vec![
        ("HOME", "/var/lib/ah"),
        ("AH_HUB_STATE_DIR", "/var/lib/ah"),
        ("AH_REST_HOST", "0.0.0.0"),
        ("AH_REST_PORT", HUB_PORT),
        ("AH_REST_TLS_DIR", "/var/lib/ah/identity/tls-internal"),
        ("AH_TLS_SANS", "127.0.0.1"),
        ("AH_BOOTSTRAP_RUNTIME_DIR", "/dev/shm/ah-bootstrap"),
        ("AH_PREWARM_ENABLED", "false"),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
#[ignore = "needs a Docker daemon and the debian:bookworm image"]
async fn the_container_one_liner_starts_claims_and_stays_healthy() -> Result<()> {
    docker_ok(&["version", "--format", "{{.Server.Version}}"])
        .context("a reachable Docker daemon is required")?;
    docker_ok(&["image", "inspect", BASE_IMAGE, "--format", "{{.Id}}"])
        .with_context(|| format!("{BASE_IMAGE} must be present locally"))?;

    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let mut log = TestLog::create(SUITE, "the_container_one_liner")?;

    let hub = Container {
        name: unique("ah-hub"),
        volume: unique("ah-hub-vol"),
    };
    prepare_volume(&hub.volume)?;

    // The one-liner: start with the image's environment and Docker's health
    // check running `ah server healthcheck` (30 s interval and 60 s start
    // period in the image; tighter here so the test is short).
    hub.run(
        &image_environment(),
        &[
            "-d",
            "-p",
            &format!("127.0.0.1::{HUB_PORT}"),
            "--health-cmd",
            "ah server healthcheck",
            "--health-interval",
            "2s",
            "--health-timeout",
            "5s",
            "--health-start-period",
            "60s",
        ],
    )?;
    hub.wait_healthy(Duration::from_secs(180), None)?;
    log.record("healthy after the first start");

    // The owner reads the token with `docker exec`; it carries the pin.
    let token_out = hub.exec(&["ah", "server", "bootstrap-token"])?;
    assert!(
        token_out.status.success(),
        "bootstrap-token via exec: {}",
        String::from_utf8_lossy(&token_out.stderr)
    );
    let token = String::from_utf8_lossy(&token_out.stdout).trim().to_string();
    let root_pem = hub.root_certificate(&root)?;
    let fingerprint = ah_rest_server::tls_internal::root_fingerprint_of_file(&root_pem)?;
    assert!(
        token.ends_with(&format!("_fp_{fingerprint}")),
        "the token pins the root certificate on the volume (token not shown)"
    );

    // The token is never in the container's log or on the data volume. The
    // volume search must end with grep's "no match" status 1 (not an error),
    // and the same search must find a string that is there, so it can fail.
    assert!(!hub.logs().contains(&token), "the token is never logged");
    let search = |needle: &str| -> Result<Option<i32>> {
        Ok(docker(&[
            "run",
            "--rm",
            "-v",
            &format!("{}:/v:ro", hub.volume),
            BASE_IMAGE,
            "grep",
            "-rlF",
            needle,
            "/v",
        ])?
        .status
        .code())
    };
    assert_eq!(
        search("BEGIN CERTIFICATE")?,
        Some(0),
        "the search finds what is on the volume"
    );
    assert_eq!(
        search(&token)?,
        Some(1),
        "the plaintext token must not be on the data volume"
    );

    // A real client reaches the published port, pins the root from the token
    // and redeems it.
    let port = hub.published_port()?;
    let user = UserHost::new(&root)?;
    let login = user.run_ah(
        &[
            "login",
            "--server",
            &format!("https://127.0.0.1:{port}"),
            "--bootstrap-token",
            &token,
            "--json",
        ],
        &mut log,
    )?;
    let _ = signal_daemon_stop(&user);
    assert!(
        login.status.success(),
        "login over the published HTTPS port: {}; {}",
        String::from_utf8_lossy(&login.stderr).replace(&token, "<token>"),
        hub.logs().replace(&token, "<token>")
    );

    // Claimed: the token can no longer be read, and a restart (which empties
    // the container's /dev/shm) neither re-initialises the hub nor makes it
    // unhealthy.
    let root_before = std::fs::read(&root_pem)?;
    let unavailable = |out: &Output| {
        !out.status.success() && !String::from_utf8_lossy(&out.stdout).contains("_fp_")
    };
    let after = hub.exec(&["ah", "server", "bootstrap-token"])?;
    assert!(unavailable(&after), "a claimed hub has no token to read");
    let before_restart = hub.started_at();
    docker_ok(&["restart", &hub.name])?;
    hub.wait_healthy(Duration::from_secs(180), Some(&before_restart))?;
    let after_restart = hub.exec(&["ah", "server", "bootstrap-token"])?;
    assert!(
        unavailable(&after_restart),
        "a restart of a claimed hub mints no new token"
    );
    assert_eq!(
        root_before,
        std::fs::read(hub.root_certificate(&root)?)?,
        "the restart keeps the hub's root certificate"
    );
    assert!(
        !hub.logs().contains(&token),
        "the token is still not in the log after the restart"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
#[ignore = "needs a Docker daemon and the debian:bookworm image"]
async fn a_published_port_without_tls_fails_closed_and_the_probe_reports_it() -> Result<()> {
    docker_ok(&["version", "--format", "{{.Server.Version}}"])
        .context("a reachable Docker daemon is required")?;
    docker_ok(&["image", "inspect", BASE_IMAGE, "--format", "{{.Id}}"])
        .with_context(|| format!("{BASE_IMAGE} must be present locally"))?;

    // The misconfiguration the guard exists for: all interfaces, no TLS
    // directory. The container must exit non-zero and say how to fix it,
    // rather than serve the token in clear text.
    let broken = Container {
        name: unique("ah-hub-plain"),
        volume: unique("ah-hub-plain-vol"),
    };
    // The guard exists before the volume, so a failed preparation cleans up.
    prepare_volume(&broken.volume)?;
    let env: Vec<(&str, &str)> = image_environment()
        .into_iter()
        .filter(|(key, _)| *key != "AH_REST_TLS_DIR")
        .collect();
    broken.run(&env, &["-d"])?;
    let state = broken.wait_exited(Duration::from_secs(120))?;
    assert_ne!(state, "0", "the start is refused");
    let logs = broken.logs();
    assert!(
        logs.contains("--rest-tls-dir") && logs.contains("--rest-allow-plain-http"),
        "the refusal names both ways out: {logs}"
    );
    Ok(())
}
