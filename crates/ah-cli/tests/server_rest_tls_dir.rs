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
use fleet_connect_harness::{TestLog, UserHost, ah_bin, canonical_root, signal_daemon_stop};

const SUITE: &str = "server-rest-tls-dir";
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

/// `ah voice endpoint` as a device with its own state directory and home.
fn endpoint(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(ah_bin());
    command
        .args(["voice", "endpoint"])
        .args(args)
        .arg("--state-dir")
        .arg(home.join("endpoint"))
        .env("HOME", home)
        .env("AH_HOME", home)
        .stdin(Stdio::null());
    command
}

/// What a device that must not reach the hub says instead of a code. One that
/// does reach it would wait for its pairing, so it is stopped after a while.
fn refused(mut command: Command) -> Result<String> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run ah voice endpoint")?;
    let started = Instant::now();
    while child.try_wait()?.is_none() && started.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let output = child.wait_with_output()?;
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    anyhow::ensure!(
        !printed.contains("Pairing code") && output.status.code().is_some_and(|code| code != 0),
        "it was not refused ({}): {printed} {error}",
        output.status
    );
    Ok(error)
}

/// The hub answered the device: it shows a code, and is stopped there.
fn shows_a_code(mut command: Command) -> Result<()> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("run ah voice endpoint")?;
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(child.stdout.take().context("stdout")?),
        &mut line,
    )?;
    let _ = child.kill();
    let output = child.wait_with_output()?;
    anyhow::ensure!(
        line.starts_with("Pairing code: "),
        "no code: {line:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

/// A voice endpoint reaches an https hub only as its hub link says
/// (`specs/Voice-Apps.md` § "Pairing and signed requests", "The hub's
/// certificate").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_voice_endpoint_verifies_the_hub_as_its_link_says() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let tls = root.join("tls");
    let sans = ["127.0.0.1".to_string(), "localhost".to_string()];
    let fingerprint = ensure_internal_tls(&tls, &sans)?.root_fingerprint;
    let other = ensure_internal_tls(&root.join("other-tls"), &sans)?.root_fingerprint;
    let mut hub = Hub::spawn(
        &root,
        "voice",
        &["--rest-port", "0"],
        &[("AH_REST_TLS_DIR", tls.to_str().context("utf-8 path")?)],
        None,
    )?;
    let port = hub.wait_for_port(Duration::from_secs(180))?;
    let home = root.join("device-home");
    std::fs::create_dir_all(home.join("endpoint"))?;
    let pair = |link: &str| endpoint(&home, &["pair", "--name", "kitchen-board", "--hub", link]);
    let address = format!("https://127.0.0.1:{port}");

    // The link with the hub's own CA: the hub answers, and there is a code.
    let link = format!("{address}#fp={fingerprint}");
    shows_a_code(pair(&link)).with_context(|| hub.printed())?;

    // Another CA's fingerprint, and no mark at all.
    let error = refused(pair(&format!("{address}#fp={other}")))?;
    assert!(error.contains("certificate"), "{error}");
    assert!(
        error.contains(ah_voice_endpoint::hub_tls::COPY_THE_LINK_AGAIN),
        "{error}"
    );
    let error = refused(pair(&address))?;
    assert!(error.contains("#fp="), "{error}");

    // `#public` never asks the machine's own store, even one that trusts this
    // very hub (<https://docs.rs/rustls-native-certs>: `SSL_CERT_FILE`).
    let mut public = pair(&format!("https://localhost:{port}#public"));
    public.env("SSL_CERT_FILE", tls.join(ROOT_CA_CERT_FILE));
    let error = refused(public)?;
    assert!(error.contains("reaching the hub"), "{error}");

    // `status` reads the link of the pairing it kept, and verifies it too.
    let record = |hub: &str| {
        std::fs::write(
            home.join("endpoint").join("endpoint.json"),
            serde_json::json!({ "hub": hub, "endpointId": "ep-1" }).to_string(),
        )
    };
    record(&link)?;
    let error = refused(endpoint(&home, &["status"]))?;
    assert!(error.contains("not paired"), "{error}");
    record(&format!("{address}#fp={other}"))?;
    let error = refused(endpoint(&home, &["status"]))?;
    assert!(error.contains("certificate"), "{error}");
    Ok(())
}

/// A hub that shows one self-signed certificate and no CA after it is known by
/// that certificate, which must still be valid for the address in the link.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_voice_endpoint_knows_a_hub_by_its_one_self_signed_certificate() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let tls = root.join("tls");
    std::fs::create_dir_all(&tls)?;
    let key = rcgen::KeyPair::generate()?;
    let certificate =
        rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()])?.self_signed(&key)?;
    std::fs::write(tls.join(SERVER_CHAIN_FILE), certificate.pem())?;
    let key_file = tls.join(SERVER_KEY_FILE);
    std::fs::write(&key_file, key.serialize_pem())?;
    std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600))?;
    let fingerprint = ah_rest_server::tls_internal::spki_sha256_hex(certificate.der())?;
    let mut hub = Hub::spawn(
        &root,
        "self-signed",
        &["--rest-port", "0"],
        &[("AH_REST_TLS_DIR", tls.to_str().context("utf-8 path")?)],
        None,
    )?;
    let port = hub.wait_for_port(Duration::from_secs(180))?;
    let home = root.join("device-home");
    std::fs::create_dir_all(home.join("endpoint"))?;
    let pair = |host: &str| {
        let link = format!("https://{host}:{port}#fp={fingerprint}");
        endpoint(&home, &["pair", "--name", "hall-board", "--hub", &link])
    };

    shows_a_code(pair("127.0.0.1")).with_context(|| hub.printed())?;
    // The certificate does not name `localhost`.
    let error = refused(pair("localhost"))?;
    assert!(error.contains("certificate"), "{error}");
    Ok(())
}

fn files_below(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_below(&path, found);
        } else {
            found.push(path);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn first_start_init_mints_the_pinned_token_once() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let state = root.join("hub-state");
    let runtime = root.join("hub-runtime");
    let tls = root.join("tls");
    for dir in [&state, &runtime, &tls] {
        std::fs::create_dir_all(dir)?;
    }
    let env = [
        (
            "AH_BOOTSTRAP_RUNTIME_DIR",
            runtime.to_str().context("utf-8")?,
        ),
        ("AH_REST_TLS_DIR", tls.to_str().context("utf-8")?),
    ];

    // First start: nothing exists; the hub creates the certificates and a
    // token pinned to the new root, before it listens.
    let mut hub = Hub::spawn(&root, "first", &["--rest-port", "0"], &env, Some(&state))?;
    hub.wait_for_port(Duration::from_secs(180))?;
    for file in [ROOT_CA_CERT_FILE, SERVER_CHAIN_FILE, SERVER_KEY_FILE] {
        assert!(
            tls.join(file).is_file(),
            "{file} is created: {}",
            hub.printed()
        );
    }
    let token_file = runtime.join("initial-token");
    let token = std::fs::read_to_string(&token_file)
        .with_context(|| format!("the token is staged on the runtime dir; {}", hub.printed()))?
        .trim()
        .to_string();
    let fingerprint =
        ah_rest_server::tls_internal::root_fingerprint_of_file(&tls.join(ROOT_CA_CERT_FILE))?;
    assert!(
        token.ends_with(&format!("_fp_{fingerprint}")),
        "the token pins the new root"
    );
    let mut below_state = Vec::new();
    files_below(&state, &mut below_state);
    for file in below_state {
        let held = std::fs::read(&file).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&held).contains(&token),
            "the plaintext token must not be on the data volume: {}",
            file.display()
        );
    }
    assert!(
        !hub.printed().contains(&token),
        "the token is never printed"
    );

    // A restart before the claim changes nothing: same root, same token.
    let root_before = std::fs::read(tls.join(ROOT_CA_CERT_FILE))?;
    drop(hub);
    let mut again = Hub::spawn(&root, "again", &["--rest-port", "0"], &env, Some(&state))?;
    let port_again = again.wait_for_port(Duration::from_secs(180))?;
    assert_eq!(root_before, std::fs::read(tls.join(ROOT_CA_CERT_FILE))?);
    assert_eq!(token, std::fs::read_to_string(&token_file)?.trim());

    // `ah login --bootstrap-token` pins the root from the token and redeems it.
    let mut log = TestLog::create(SUITE, "first_start_init_mints_the_pinned_token_once")?;
    let user = UserHost::new(&root)?;
    let login = user.run_ah(
        &[
            "login",
            "--server",
            &format!("https://127.0.0.1:{port_again}"),
            "--bootstrap-token",
            &token,
            "--json",
        ],
        &mut log,
    )?;
    let _ = signal_daemon_stop(&user);
    assert!(
        login.status.success(),
        "login against the pinned HTTPS listener must redeem the token; {}; {}",
        String::from_utf8_lossy(&login.stderr),
        again.printed()
    );
    drop(again);

    // A claimed hub is left alone: no new token, same certificates.
    let mut claimed = Hub::spawn(&root, "claimed", &["--rest-port", "0"], &env, Some(&state))?;
    claimed.wait_for_port(Duration::from_secs(180))?;
    assert!(!token_file.exists(), "a claimed hub gets no new token");
    assert_eq!(root_before, std::fs::read(tls.join(ROOT_CA_CERT_FILE))?);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn a_failed_first_start_step_stops_the_start() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let runtime = root.join("hub-runtime");
    std::fs::create_dir_all(&runtime)?;
    let runtime_arg = runtime.to_str().context("utf-8")?.to_string();

    // The state directory is a file: the init cannot proceed, the hub does
    // not listen unclaimed.
    let not_a_dir = root.join("state-is-a-file");
    std::fs::write(&not_a_dir, b"x")?;
    let mut broken = Hub::spawn(
        &root,
        "broken-state",
        &["--rest-port", "0"],
        &[("AH_BOOTSTRAP_RUNTIME_DIR", runtime_arg.as_str())],
        Some(&not_a_dir),
    )?;
    let (status, printed) = broken.wait_for_exit(Duration::from_secs(180))?;
    assert!(!status.success(), "{printed}");
    assert!(!printed.contains(ANNOUNCEMENT), "{printed}");

    // A non-loopback bind with an empty certificate directory and no
    // AH_TLS_SANS cannot get a certificate for the address clients use.
    let state = root.join("hub-state");
    std::fs::create_dir_all(&state)?;
    let tls = root.join("tls-empty");
    std::fs::create_dir_all(&tls)?;
    let mut no_sans = Hub::spawn(
        &root,
        "no-sans",
        &["--rest-host", "0.0.0.0", "--rest-port", "0"],
        &[
            ("AH_BOOTSTRAP_RUNTIME_DIR", runtime_arg.as_str()),
            ("AH_REST_TLS_DIR", tls.to_str().context("utf-8")?),
        ],
        Some(&state),
    )?;
    let (status, printed) = no_sans.wait_for_exit(Duration::from_secs(180))?;
    assert!(!status.success(), "{printed}");
    assert!(printed.contains("AH_TLS_SANS"), "{printed}");
    assert!(
        !tls.join(SERVER_KEY_FILE).exists(),
        "nothing is created for a refused start"
    );
    Ok(())
}

fn run_healthcheck(root: &Path, port: u16, tls: &Path) -> Result<std::process::Output> {
    let home = root.join("healthcheck-home");
    std::fs::create_dir_all(&home)?;
    Command::new(ah_bin())
        .args(["server", "healthcheck", "--timeout", "5"])
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env("AH_REST_HOST", "127.0.0.1")
        .env("AH_REST_PORT", port.to_string())
        .env("AH_REST_TLS_DIR", tls)
        .env_remove("HTTPS_PROXY")
        .env_remove("https_proxy")
        .stdin(Stdio::null())
        .output()
        .context("run ah server healthcheck")
}

/// The real process, as the image's `HEALTHCHECK` runs it: exit 0 against the
/// live TLS hub with the hub's own environment, and exit 1 with exactly one
/// line (and no secret) once the hub is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn healthcheck_process_exit_codes_and_single_line() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let tls = root.join("tls");
    issue(&tls);
    let mut hub = Hub::spawn(
        &root,
        "hc",
        &["--rest-port", "0"],
        &[("AH_REST_TLS_DIR", tls.to_str().context("utf-8")?)],
        None,
    )?;
    let port = hub.wait_for_port(Duration::from_secs(180))?;
    let healthy = run_healthcheck(&root, port, &tls)?;
    assert!(
        healthy.status.success(),
        "{} {}",
        String::from_utf8_lossy(&healthy.stderr),
        hub.printed()
    );
    drop(hub);

    let down = run_healthcheck(&root, port, &tls)?;
    assert_eq!(down.status.code(), Some(1), "{:?}", down);
    let stderr = String::from_utf8_lossy(&down.stderr).trim().to_string();
    assert_eq!(stderr.lines().count(), 1, "one line only: {stderr:?}");
    assert!(stderr.contains("unhealthy:"), "{stderr}");
    assert!(
        !stderr.contains(tls.to_str().unwrap_or("?")),
        "no path of the key material: {stderr}"
    );
    assert!(String::from_utf8_lossy(&down.stdout).trim().is_empty());
    Ok(())
}
