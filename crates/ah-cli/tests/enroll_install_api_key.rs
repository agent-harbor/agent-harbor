// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The enrollment registry and the staged bootstrap payload use unix modes and
// the tests run the real `ah` binary against a loopback mock server; nothing
// here exercises a Windows-specific path.
#![cfg(unix)]

//! `ah login --api-key-file` in the unattended form (Self-Hosted-Fleet.md
//! §3.2): a headless host that holds a long-lived, revocable API key mints its
//! own single-use bootstrap token at install time instead of being handed one
//! that has expired by the time its unit starts.
//!
//! These scenarios used to drive `ah enroll install --api-key-file`, which was
//! folded into this form (Login-First-Onboarding M6; CLI/login.md
//! § Unattended enrollment and enrollment management). The location options (`--state-dir`,
//! `--control-socket`) are global to `ah login`, so every scenario runs twice:
//! with them before the unattended options and after them.
//!
//! The server is a `wiremock` stand-in for
//! `POST /api/v1/executors/bootstrap-token`, answering in the shape of
//! `MintBootstrapTokenResponse`; the redemption itself is the daemon's and is
//! covered by the bootstrap-token-file tests (`oss_hub_durable_identity_m3`).
//! The stand-in is what makes the properties here observable: it counts the
//! mint requests (an enrolled host must make none) and checks the
//! `Authorization` header of each, and it can refuse a mint with a chosen
//! reason. A real hub exposes neither. The end-to-end path through a real hub
//! — mint, the minted fleet URL, redemption and connection — is
//! `login_enroll_m6::test_login_m6_an_api_key_file_enrolls_the_host`.
//!
//! Tests:
//! - `api_key_install_mints_once_and_later_runs_keep_the_identity`
//! - `api_key_install_reports_a_refused_mint_and_writes_nothing`
//! - `test_login_m6_api_key_mints_once_and_later_runs_keep_the_identity`
//! - `test_login_m6_api_key_reports_a_refused_mint_and_writes_nothing`

#![allow(clippy::disallowed_methods)] // Tests print the log path on failure.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A distinctive API key, so a leak into any output is unambiguous.
const API_KEY: &str = "ahk_test_api_key_9c1f2e7d4b6a";

/// The fleet QUIC URL the mock mint hands back.
const MINTED_FLEET_URL: &str = "https://fleet.example.test:4433";

const MINT_PATH: &str = "/api/v1/executors/bootstrap-token";

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

/// Per-test log file under `target/test-logs` (AGENTS.md test guidelines):
/// everything the test observed goes here, and only its path and size are
/// printed when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let dir = PathBuf::from("target/test-logs/ah-cli/enroll-install-api-key");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        let mut log = Self { path, file };
        log.record(format!("test={name}"));
        log
    }

    fn record(&mut self, message: impl AsRef<str>) {
        use std::io::Write as _;
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }

    /// The path of a companion file (the `ah` process's own tracing log).
    fn companion(&self, suffix: &str) -> PathBuf {
        self.path.with_extension(suffix)
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A JWT-shaped bootstrap token carrying the claims the unattended `ah login`
/// decodes locally (the signature is the server's to check, not the CLI's).
fn bootstrap_token(vm_id: &str) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = serde_json::json!({
        "iss": "ah-enrollment",
        "aud": "ah-executors-enroll",
        "exp": 2_000_000_000_i64,
        "iat": 1_999_999_000_i64,
        "jti": "api-key-install-test-jti",
        "vm_id": vm_id,
        "org_id": "org-example",
    });
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
    format!("{header}.{payload}.test-signature")
}

/// The command an install runs through.
#[derive(Clone, Copy, Debug)]
enum Form {
    /// `ah login --server <URL> --enrollment hub … --state-dir … --control-socket …`:
    /// the location options after the unattended ones.
    LocationLast,
    /// `ah login --state-dir … --control-socket … --server <URL> --enrollment hub …`,
    /// the order the NixOS module uses.
    Login,
}

/// The isolated host one test enrolls: its state directory, a control socket
/// no daemon listens on, and the API key file.
struct Host {
    _root: tempfile::TempDir,
    state_dir: PathBuf,
    control_socket: PathBuf,
    home: PathBuf,
    key_file: PathBuf,
}

impl Host {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).expect("create home");
        let key_file = root.path().join("api-key");
        // Surrounding whitespace, as a secrets manager commonly leaves it.
        std::fs::write(&key_file, format!("\n{API_KEY}\n")).expect("write key file");
        Self {
            state_dir: root.path().join("state"),
            control_socket: root.path().join("control.sock"),
            home,
            key_file,
            _root: root,
        }
    }

    /// Run `ah login --api-key-file … --unless-enrolled` (its options in the
    /// order `form` names) against `server`, with the process's
    /// tracing at `trace` into `ah_log`.
    fn install(&self, form: Form, server: &str, ah_log: &Path, log: &mut TestLog) -> Output {
        let mut command = Command::new(ah_bin());
        command.arg("--log-file").arg(ah_log).args(["--log-level", "trace"]);
        match form {
            Form::LocationLast => {
                command
                    .arg("login")
                    .args(["--server", server])
                    .args(["--enrollment", "hub"])
                    .arg("--state-dir")
                    .arg(&self.state_dir)
                    .arg("--control-socket")
                    .arg(&self.control_socket);
            }
            Form::Login => {
                command
                    .arg("login")
                    .arg("--state-dir")
                    .arg(&self.state_dir)
                    .arg("--control-socket")
                    .arg(&self.control_socket)
                    .args(["--server", server])
                    .args(["--enrollment", "hub"]);
            }
        }
        log.record(format!("form={form:?}"));
        let output = command
            .args(["--identity-provider", "spiffe"])
            .arg("--unless-enrolled")
            .arg("--api-key-file")
            .arg(&self.key_file)
            .env("AH_HOME", &self.home)
            .env("HOME", &self.home)
            .env_remove("AH_EXECUTOR_BOOTSTRAP_TOKEN")
            .env_remove("AH_API_KEY")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run ah");
        log.record(format!(
            "status={:?}\nstdout={}\nstderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        output
    }

    fn registry(&self) -> String {
        std::fs::read_to_string(self.state_dir.join("enrollments.toml")).unwrap_or_default()
    }

    fn bootstrap_payload(&self) -> PathBuf {
        self.state_dir.join("hub").join("bootstrap.json")
    }

    /// Whether any sign-in session was written under this host's home. The
    /// unattended form of `ah login` signs nobody in.
    fn has_session_file(&self) -> bool {
        fn walk(dir: &Path) -> bool {
            std::fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path)
                } else {
                    path.file_name().is_some_and(|name| name == "session.json")
                }
            })
        }
        walk(&self.home)
    }
}

/// Neither the API key nor the minted token may reach stdout, stderr or the
/// process's own log.
fn assert_no_secret_leaks(output: &Output, ah_log: &Path, secrets: &[&str]) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let traced = std::fs::read_to_string(ah_log).unwrap_or_default();
    for secret in secrets {
        assert!(!stdout.contains(secret), "a secret reached stdout");
        assert!(!stderr.contains(secret), "a secret reached stderr");
        assert!(
            !traced.contains(secret),
            "a secret reached the ah log {}",
            ah_log.display()
        );
    }
}

/// Not enrolled: the install mints one token with the key (as
/// `Authorization: ApiKey`), stages it for the daemon and records the minted
/// fleet URL. Enrolled: a second run makes no mint request at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_key_install_mints_once_and_later_runs_keep_the_identity() {
    mints_once_and_later_runs_keep_the_identity(
        Form::LocationLast,
        "api_key_install_mints_once_and_later_runs_keep_the_identity",
    )
    .await;
}

/// The same, with the location options first (the NixOS module's order);
/// the unattended form also signs nobody in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_login_m6_api_key_mints_once_and_later_runs_keep_the_identity() {
    mints_once_and_later_runs_keep_the_identity(
        Form::Login,
        "test_login_m6_api_key_mints_once_and_later_runs_keep_the_identity",
    )
    .await;
}

async fn mints_once_and_later_runs_keep_the_identity(form: Form, test_name: &str) {
    let mut log = TestLog::new(test_name);
    let host = Host::new();
    let token = bootstrap_token("org-example/edge-1");
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(MINT_PATH))
        .and(header(
            "authorization",
            format!("ApiKey {API_KEY}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "executor_id": "org-example/edge-1",
            "bootstrap_token": token,
            "expires_at_unix": 2_000_000_000_i64,
            "fleet_url": MINTED_FLEET_URL,
        })))
        .mount(&server)
        .await;

    let ah_log = log.companion("first.ah.log");
    let output = host.install(form, &server.uri(), &ah_log, &mut log);
    assert!(output.status.success(), "the first install must enroll");
    assert_no_secret_leaks(&output, &ah_log, &[API_KEY, &token]);

    let requests = server.received_requests().await.expect("request recording");
    assert_eq!(requests.len(), 1, "exactly one mint on the first install");
    let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    log.record(format!("mint body={body}"));
    let executor_id = body["executor_id"].as_str().unwrap_or_default();
    assert!(
        !executor_id.is_empty(),
        "the mint names an executor id (the host's default)"
    );

    let registry = host.registry();
    log.record(format!("registry={registry}"));
    assert!(
        registry.contains(&format!("fleet-url = \"{MINTED_FLEET_URL}\"")),
        "with no --fleet-url the row records the fleet URL the mint returned"
    );
    assert!(
        !registry.contains(API_KEY),
        "the key never reaches the registry"
    );
    assert!(
        !registry.contains(&token),
        "the token stays out of the registry"
    );

    let staged: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(host.bootstrap_payload()).unwrap()).unwrap();
    assert_eq!(
        staged["enrollment"]["token"], token,
        "the minted token is staged for the daemon to redeem"
    );
    assert!(
        !std::fs::read_to_string(host.bootstrap_payload()).unwrap().contains(API_KEY),
        "the key is never staged"
    );

    // The daemon's redemption leaves an SVID beside the row; a later start
    // must keep it and never spend a mint.
    let identity = host.state_dir.join("hub").join("hub");
    std::fs::create_dir_all(&identity).unwrap();
    std::fs::write(identity.join("cert.pem"), "cert").unwrap();
    std::fs::write(identity.join("key.pem"), "key").unwrap();

    let ah_log = log.companion("second.ah.log");
    let output = host.install(form, &server.uri(), &ah_log, &mut log);
    assert!(output.status.success(), "a later install must succeed");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("already holds an identity"),
        "a later install reports the identity it kept"
    );
    assert_no_secret_leaks(&output, &ah_log, &[API_KEY, &token]);
    let requests = server.received_requests().await.expect("request recording");
    assert_eq!(
        requests.len(),
        1,
        "an enrolled host makes no mint request on a later start"
    );
    assert!(
        !host.has_session_file(),
        "an unattended install signs nobody in"
    );
}

/// A mint the server refuses fails the install with a message naming the
/// mint and the server's reason, exits nonzero, leaks nothing, and leaves no
/// half-written enrollment behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_key_install_reports_a_refused_mint_and_writes_nothing() {
    reports_a_refused_mint_and_writes_nothing(
        Form::LocationLast,
        "api_key_install_reports_a_refused_mint_and_writes_nothing",
    )
    .await;
}

/// The same, with the location options first (the NixOS module's order).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_login_m6_api_key_reports_a_refused_mint_and_writes_nothing() {
    reports_a_refused_mint_and_writes_nothing(
        Form::Login,
        "test_login_m6_api_key_reports_a_refused_mint_and_writes_nothing",
    )
    .await;
}

async fn reports_a_refused_mint_and_writes_nothing(form: Form, test_name: &str) {
    let mut log = TestLog::new(test_name);
    let host = Host::new();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(MINT_PATH))
        .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "type": "about:blank",
            "title": "Forbidden",
            "status": 403,
            "detail": "the API key may not manage executors",
        })))
        .mount(&server)
        .await;

    let ah_log = log.companion("ah.log");
    let output = host.install(form, &server.uri(), &ah_log, &mut log);
    assert!(
        !output.status.success(),
        "a refused mint must fail the install"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("mint an executor bootstrap token"),
        "the error names the step that failed"
    );
    assert!(
        stderr.contains("may not manage executors"),
        "the error carries the server's reason"
    );
    assert_no_secret_leaks(&output, &ah_log, &[API_KEY]);
    assert!(
        !host.registry().contains("hub"),
        "a failed mint writes no enrollment row"
    );
    assert!(
        !host.bootstrap_payload().exists(),
        "a failed mint stages no token"
    );
    assert!(!host.has_session_file(), "a failed mint signs nobody in");
}
