// Copyright 2026 Schelling Point Lab Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print SKIP/diagnostic lines via eprintln!.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! Credential-Automation M15 **Tier 2a** — cached soft credentials propagate
//! across hosts through the blind vault relay and serve warm starts with no
//! login ceremony (`specs/Credential-Automation.md` §Testing Strategy,
//! `specs/Credential-Minting-and-Sync.md` §"End-to-End Verification with
//! `ah ask`" item 3).
//!
//! Exact milestone test names (`Credential-Automation.milestones.org` §M15):
//!
//! * [`e2e_live_cached_soft_credentials_propagate_and_serve_ah_ask`] — the LIVE
//!   gate. Behind `AH_LIVE_SOFT_CRED_TESTS=1` (or `AH_LIVE_CRED_TESTS=1`) plus
//!   the operator's decrypted `soft_secret_refs`, it propagates the REAL cached
//!   soft credentials and verifies them against the real providers with
//!   authenticated probes and `ah ask`. It reads its secrets only through
//!   `live_secret::SoftSecrets`, which cannot name or read a hard reference,
//!   and **self-skips** (via `skip_void!`, recorded by the skip tracker) when
//!   the gate is off or no soft secret is present.
//! * [`e2e_hermetic_cached_soft_credentials_propagate_without_login_ceremony`]
//!   — the HERMETIC counterpart, run on every PR. It drives the very same
//!   [`propagate_and_verify`] pipeline over INVENTED soft credentials that the
//!   in-process `ah-cred-test-server` accepts, so the propagation code path is
//!   proven in CI without real secrets. It never self-skips.
//!
//! # The pipeline (one code path for both tests)
//!
//! 1. **Relay** — a real in-process `ah-rest-server` (`RestHarness`, single-user
//!    mode, API-key auth) serving the M21 blind vault-object relay
//!    (`/api/v1/vault/objects`, opaque ciphertext only — CM4).
//! 2. **Source host** — an isolated `AH_HOME`: `ah credentials init`, then each
//!    shareable soft credential is sealed through the real CLI: setup tokens
//!    with `ah credentials mint --from-stdin`, static keys
//!    with `ah credentials add --service` (secret via `AH_SERVICE_SECRET`, never
//!    argv), and each browser session is normalized into a `SessionBundle`,
//!    checked `Migratable`, and written as an Agent Browser Profile (metadata +
//!    Chromium cookie DB). Device-bound bundles are structurally refused here
//!    and never reach the relay. `ah servers add` registers the relay and
//!    `ah credentials push` uploads.
//! 3. **Target executor** — a second isolated `AH_HOME` with NO hard
//!    credentials mounted (its `AH_CRED_LIVE_DIR` is an empty directory, and the
//!    run asserts no file under its home carries a hard-ref name). It shares
//!    the source's wrapped UMK (the device-2 enrollment equivalent the M4/M21
//!    sync e2e uses) and runs `ah credentials pull`, which materializes the
//!    tokens into the registry and the sessions into Agent Browser Profiles.
//!    A **rotating lineage** (`*-consumer-lineage`) never travels: a rotating
//!    login is never sealed for every device of a vault (decision Q59 of
//!    `specs/Remote-LLM-Proxy.md`), so the run asserts that no object of it
//!    reached the relay and mints it on the target itself (`ah credentials
//!    mint --from-stdin`), which is its single holder.
//! 4. **Verify** — every propagated credential is read back from the TARGET's
//!    registry / vault / profile cookie DB and presented to its provider by an
//!    authenticated probe (redirects are never followed: a 3xx is a login
//!    ceremony and fails the run). The live run additionally runs
//!    `ah ask --service <svc> --browser-profile <profile>` for chat-service
//!    sessions and `ah ask --only-agents --include claude` for the setup token.
//!    The ceremony witness then asserts no login ceremony happened.
//!
//! # Mocks and substitutions (justification)
//!
//! * The hermetic test's **provider** is `ah-cred-test-server`
//!   (`soft_probe`: `/api/whoami` + the login-ceremony counter). Real
//!   providers cannot be reached without real secrets, and the mock is the
//!   only place that can *witness* that no login page was ever hit. Everything
//!   between the provider and the credential — the `ah` binary, the vault, the
//!   relay server, the registry bridge, the cookie store — is the production
//!   code, unmocked.
//! * The hermetic test does **not** run `ah ask`: its browser services target
//!   the real chat sites (`claude.ai`, `chatgpt.com`, …) and the agents talk to
//!   the real provider APIs, with no supported redirect to a mock. Adding a
//!   test-only base-URL override to production `ah ask` would widen its attack
//!   surface for a test. The hermetic run therefore verifies with the same
//!   authenticated probes the live run uses; the `ah ask` stage is exercised
//!   only by the live gate.
//! * Device-2 enrollment is the shared-wrapped-UMK copy also used by
//!   `vault_sync_e2e.rs`; the full enrollment ceremony is covered by its own
//!   suites and is not what Tier 2a verifies.
//!
//! All hermetic fixtures are invented (`fixture-…` values, loopback hosts).
//! In the live run no secret is printed: credential values only travel through
//! stdin / env to the `ah` children and request headers to the probes, and the
//! per-test log records commands and statuses, never values.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ah_cred_test_server::live_secret::{SoftLiveGate, soft_live_gate_from_env};
use ah_cred_test_server::quarantine::{
    FlakeClassifier, ProviderError, QuarantineLedger, RetryOutcome, RetryPolicy,
    run_with_retry_and_quarantine,
};
use ah_cred_test_server::registry::{
    SecretTier, SoftSecretKind, TestAccountsRegistry, classify_secret_ref,
};
use ah_cred_test_server::soft_probe::{AcceptedCookie, SoftCredentialAcceptance};
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use browser_credentials_migration::CookieWriter as _;
use browser_credentials_migration::session::{
    DeviceBoundPolicy, Fingerprint, Migratability, SessionBundle, plan_migration,
};
use ci_skip_tracker::skip_void;
use serde_json::{Value, json};
use wait_timeout::ChildExt as _;

/// The vault passphrase both hosts share (the device-2 equivalent).
const PASSPHRASE: &str = "tier2a-soft-propagation-passphrase";
/// The `[servers.<name>]` catalog name the relay is registered under.
const RELAY_NAME: &str = "tier2a-relay";
/// Upper bound for one `ah credentials …` invocation.
const CLI_TIMEOUT: Duration = Duration::from_secs(120);
/// Upper bound for one live `ah ask` invocation.
const ASK_TIMEOUT: Duration = Duration::from_secs(600);

// =============================================================================
// Per-test log (test-writing guidelines: one log per test, path on failure)
// =============================================================================

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-tier2a-{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::write(&path, format!("tier2a {name}\n")).expect("create test log");
        Self { path }
    }

    fn record(&self, text: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open test log");
        writeln!(file, "{}", text.as_ref()).expect("append test log");
    }

    /// `log: <path> (<bytes> bytes)` for assertion messages.
    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("{}", self.context());
        } else {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// =============================================================================
// Pipeline inputs
// =============================================================================

/// How an authenticated probe presents a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProbeAuth {
    /// `Authorization: Bearer <credential>` (or the named header, when set).
    Key { header: Option<String> },
    /// The `Cookie` header built from the target profile's cookie DB.
    Cookies,
}

/// One authenticated probe: a GET that must answer 2xx without a redirect.
#[derive(Debug, Clone)]
struct ProbeSpec {
    url: String,
    auth: ProbeAuth,
}

/// The material of one soft credential. `Debug` never prints a value.
#[derive(Clone)]
enum SoftMaterial {
    /// A long-lived issued token minted as `ah credentials mint --provider <p>`.
    IssuedToken {
        provider: &'static str,
        account: String,
        token: String,
    },
    /// A rotating lineage (`auth.json` content). It has a single holder, the
    /// target executor: it is minted there with `ah credentials mint
    /// --from-stdin` and never crosses the relay (decision Q59 of
    /// `specs/Remote-LLM-Proxy.md`).
    RotatingLineage {
        provider: &'static str,
        account: String,
        auth_json: String,
    },
    /// A static key sealed as a named service credential.
    StaticKey {
        service: String,
        credential: String,
        kind: &'static str,
        secret: String,
    },
    /// A Playwright `storageState` browser session.
    BrowserSession {
        profile: String,
        storage_state: Value,
        /// The `ah ask --service` this session serves (live only).
        ask_service: Option<&'static str>,
    },
}

impl std::fmt::Debug for SoftMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SoftMaterial::IssuedToken {
                provider, account, ..
            } => {
                write!(f, "IssuedToken({provider}/{account})")
            }
            SoftMaterial::RotatingLineage {
                provider, account, ..
            } => {
                write!(f, "RotatingLineage({provider}/{account})")
            }
            SoftMaterial::StaticKey {
                service,
                credential,
                ..
            } => {
                write!(f, "StaticKey({service}/{credential})")
            }
            SoftMaterial::BrowserSession { profile, .. } => write!(f, "BrowserSession({profile})"),
        }
    }
}

/// One soft credential to propagate, with how to verify it on the target.
#[derive(Debug, Clone)]
struct SoftCredentialSpec {
    /// Stable label for reports (the secret_ref name or a fixture name).
    label: String,
    material: SoftMaterial,
    probe: Option<ProbeSpec>,
}

/// The `ah ask` verifications a run performs (live only; see module docs).
#[derive(Debug, Clone, Default)]
struct AskPlan {
    /// The prompt for every `ah ask`; `None` disables the `ah ask` stage.
    prompt: Option<String>,
}

/// Observes whether any login ceremony happened during the run.
trait CeremonyWitness {
    /// `(login ceremonies reached, tokens minted)` so far.
    fn snapshot(&self) -> (u64, u64);
}

/// The hermetic mock's witness, read in process.
struct MockWitness(ah_cred_test_server::AppState);

impl CeremonyWitness for MockWitness {
    fn snapshot(&self) -> (u64, u64) {
        let report = self.0.ceremony_report();
        (report.login_ceremonies, report.mint_count)
    }
}

/// What the run did.
#[derive(Debug, Default)]
struct PipelineOutcome {
    pushed: Vec<String>,
    pulled: Vec<String>,
    materialized: Vec<String>,
    refused_device_bound: Vec<String>,
    /// Rotating lineages minted on the target executor, their single holder.
    seeded_on_target: Vec<String>,
    verified_by_probe: Vec<String>,
    verified_by_ask: Vec<String>,
}

// =============================================================================
// Hosts: isolated AH homes driving the real `ah` binary
// =============================================================================

/// One simulated host: its own `HOME` / `AH_HOME` / config / profiles.
struct Host {
    name: &'static str,
    _root: tempfile::TempDir,
    home: PathBuf,
    /// The decrypted-secret directory this host would see: always EMPTY — no
    /// host in this pipeline has cred-live material mounted.
    empty_cred_live_dir: PathBuf,
}

impl Host {
    fn new(name: &'static str) -> Self {
        let root = tempfile::tempdir().expect("host tempdir");
        let home = root.path().join("home");
        let empty_cred_live_dir = root.path().join("cred-live-empty");
        for dir in [&home, &empty_cred_live_dir] {
            std::fs::create_dir_all(dir).expect("mkdir host dir");
        }
        Self {
            name,
            _root: root,
            home,
            empty_cred_live_dir,
        }
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home.join("credentials")
    }

    fn profiles_dir(&self) -> PathBuf {
        self.home.join("browser-profiles")
    }

    fn credentials_config(&self) -> ah_credentials::CredentialsConfig {
        ah_credentials::CredentialsConfig {
            storage_path: Some(self.credentials_dir()),
            ..Default::default()
        }
    }

    /// An `ah` command fully isolated to this host. Every ambient credential
    /// and live-gate variable of the test process is removed, so nothing but
    /// what the pipeline hands over reaches the child.
    fn ah(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.args(args)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.home)
            .env("_AH_TEST_HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles_dir())
            .env("CODEX_HOME", self.home.join("codex-home"))
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env("AH_CRED_LIVE_DIR", &self.empty_cred_live_dir)
            .env_remove("AH_LIVE_CRED_TESTS")
            .env_remove("AH_LIVE_SOFT_CRED_TESTS")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("XAI_API_KEY")
            .env_remove("AH_SERVICE_SECRET")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Run `cmd` (from [`Self::ah`]) with optional stdin, bounded by
    /// `timeout`; returns `(success, stdout)`. The command line and exit status
    /// go to the log; stdout / stderr go to the log only when `log_output`
    /// (never for invocations whose output could echo a secret).
    fn run(
        &self,
        mut cmd: Command,
        what: &str,
        stdin: Option<&str>,
        timeout: Duration,
        log: &TestLog,
        log_output: bool,
    ) -> (bool, String) {
        if stdin.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn ah ({what}): {e}"));
        if let Some(text) = stdin {
            let mut pipe = child.stdin.take().expect("child stdin");
            pipe.write_all(text.as_bytes()).expect("write child stdin");
        }
        // Drain stdout/stderr on threads so a chatty child cannot block on a
        // full pipe while we wait for it.
        let mut out = child.stdout.take().expect("child stdout");
        let mut err = child.stderr.take().expect("child stderr");
        let out_t = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut out, &mut s);
            s
        });
        let err_t = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut err, &mut s);
            s
        });
        let status = match child.wait_timeout(timeout).expect("wait ah") {
            Some(status) => Some(status),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        };
        let stdout = out_t.join().unwrap_or_default();
        let stderr = err_t.join().unwrap_or_default();
        let ok = status.map(|s| s.success()).unwrap_or(false);
        log.record(format!(
            "== [{}] {what}: {}",
            self.name,
            match status {
                Some(s) => format!("exit {s}"),
                None => format!("TIMED OUT after {}s", timeout.as_secs()),
            }
        ));
        if log_output {
            log.record(format!("stdout:\n{stdout}\nstderr:\n{stderr}"));
        }
        (ok, stdout)
    }

    /// Run an `ah credentials …` step that must succeed; returns stdout.
    fn must(&self, args: &[&str], log: &TestLog) -> String {
        let (ok, out) = self.run(self.ah(args), &args.join(" "), None, CLI_TIMEOUT, log, true);
        assert!(
            ok,
            "[{}] `ah {}` failed; {}",
            self.name,
            args.join(" "),
            log.context()
        );
        out
    }
}

/// Parse an `ah … --json` stdout.
fn json_stdout(out: &str, what: &str, log: &TestLog) -> Value {
    serde_json::from_str(out.trim())
        .unwrap_or_else(|e| panic!("{what} must print JSON ({e}); {}", log.context()))
}

fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

// =============================================================================
// The relay: a real in-process ah-rest-server
// =============================================================================

struct Relay {
    harness: RestHarness,
    api_key: String,
    objects_dir: tempfile::TempDir,
}

impl Relay {
    /// Start a single-user `ah-rest-server` with API-key auth. Its blind
    /// relay stores objects under a per-run directory
    /// (`AH_VAULT_OBJECTS_DIR`, read per request by the handler); the tests
    /// in this file are `#[serial]` so no two runs share the variable.
    async fn start() -> Self {
        let objects_dir = tempfile::tempdir().expect("relay objects dir");
        // Set before the server starts serving; the tests are serialized and
        // nextest runs each in its own process.
        std::env::set_var("AH_VAULT_OBJECTS_DIR", objects_dir.path());
        let api_key = format!("tier2a-relay-key-{}", uuid::Uuid::new_v4());
        let harness = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("REST bind addr"),
                api_key: Some(api_key.clone()),
                jwt_secret: Some(format!("tier2a-session-secret-{}", uuid::Uuid::new_v4())),
                deployment_mode: DeploymentMode::SingleUser,
                acp: AcpConfig {
                    enabled: false,
                    bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
                    ..AcpConfig::default()
                },
                ..ah_rest_server::ServerConfig::default()
            },
        )
        .await;
        Self {
            harness,
            api_key,
            objects_dir,
        }
    }

    fn url(&self) -> &str {
        &self.harness.rest_url
    }

    /// Every stored object's raw on-disk JSON (ciphertext envelope).
    fn stored_blobs(&self) -> Vec<String> {
        fn walk(dir: &Path, out: &mut Vec<String>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else if let Ok(text) = std::fs::read_to_string(&path) {
                    out.push(text);
                }
            }
        }
        let mut out = Vec::new();
        walk(self.objects_dir.path(), &mut out);
        out
    }

    /// Register this relay in `host`'s server catalog (`ah servers add`).
    fn register_on(&self, host: &Host, log: &TestLog) {
        let key_file = host.home.join(format!("{RELAY_NAME}.apikey"));
        std::fs::write(&key_file, format!("{}\n", self.api_key)).expect("write relay key");
        let key_file = key_file.to_string_lossy().to_string();
        host.must(
            &[
                "servers",
                "add",
                RELAY_NAME,
                self.url(),
                "--api-key-file",
                &key_file,
            ],
            log,
        );
    }
}

// =============================================================================
// Source-side sealing
// =============================================================================

/// Write `bundle` as an Agent Browser Profile named `profile` under
/// `profiles_dir` (metadata + Chromium cookie DB), the on-disk shape
/// `ah credentials push` seals.
fn write_session_profile(profiles_dir: &Path, profile: &str, bundle: &SessionBundle) {
    agent_browser_profiles::validate_profile_name(profile).expect("valid profile name");
    let profile_dir = profiles_dir.join(profile);
    let chromium_default = profile_dir.join("browsers").join("chromium").join("Default");
    std::fs::create_dir_all(&chromium_default).expect("mkdir profile");
    let now = chrono::Utc::now();
    let metadata = agent_browser_profiles::ProfileMetadata {
        schema_version: 2,
        profile_name: profile.to_string(),
        description: Some("Tier-2a cached soft browser session".to_string()),
        created_at: now,
        updated_at: now,
        created_by: vec!["tier2a-soft-propagation".to_string()],
        login_expectations: vec![agent_browser_profiles::LoginExpectation {
            origins: bundle.origins.clone(),
            username: None,
        }],
        ..Default::default()
    };
    metadata
        .write_to(profile_dir.join("metadata.json"))
        .expect("write profile metadata");
    browser_credentials_migration::chromium::ChromiumCookieStore::new(&chromium_default)
        .write_cookies(&bundle.to_cookies(now.timestamp()))
        .expect("write profile cookies");
}

/// Mint every rotating lineage of `specs` on `target`, the executor that
/// uses it and its single holder, with `ah credentials mint --from-stdin`.
/// A rotating login is never sealed for every device of a vault, so it cannot
/// travel through the relay (decision Q59 of `specs/Remote-LLM-Proxy.md`);
/// seeding it on the executor is the supported route. Returns the labels.
fn seed_on_target(target: &Host, specs: &[SoftCredentialSpec], log: &TestLog) -> Vec<String> {
    let mut seeded = Vec::new();
    for spec in specs {
        let SoftMaterial::RotatingLineage {
            provider,
            account,
            auth_json,
        } = &spec.material
        else {
            continue;
        };
        let args = [
            "credentials",
            "mint",
            "--provider",
            provider,
            "--account",
            account,
            "--from-stdin",
        ];
        let (ok, _) = target.run(
            target.ah(&args),
            &format!("mint rotating {provider}/{account} on its executor"),
            Some(auth_json),
            CLI_TIMEOUT,
            log,
            false,
        );
        assert!(ok, "seed {} failed; {}", spec.label, log.context());
        seeded.push(spec.label.clone());
    }
    seeded
}

/// Seal every spec on `source` except the rotating lineages, which only the
/// target holds ([`seed_on_target`]). Returns the labels of device-bound
/// sessions that were structurally refused (never written, never pushed).
fn seal_on_source(source: &Host, specs: &[SoftCredentialSpec], log: &TestLog) -> Vec<String> {
    let mut refused = Vec::new();
    for spec in specs {
        match &spec.material {
            SoftMaterial::IssuedToken {
                provider,
                account,
                token,
            } => {
                let args = [
                    "credentials",
                    "mint",
                    "--provider",
                    provider,
                    "--account",
                    account,
                    "--from-stdin",
                ];
                let (ok, _) = source.run(
                    source.ah(&args),
                    &format!("mint {provider}/{account}"),
                    Some(&format!("{token}\n")),
                    CLI_TIMEOUT,
                    log,
                    false,
                );
                assert!(ok, "seal {} failed; {}", spec.label, log.context());
            }
            // A rotating lineage has one holder, the target executor; the
            // source never holds it ([`seed_on_target`]).
            SoftMaterial::RotatingLineage { .. } => {}
            SoftMaterial::StaticKey {
                service,
                credential,
                kind,
                secret,
            } => {
                let args = [
                    "credentials",
                    "--json",
                    "add",
                    "--service",
                    service,
                    "--credential",
                    credential,
                    "--kind",
                    kind,
                ];
                let mut cmd = source.ah(&args);
                cmd.env("AH_SERVICE_SECRET", secret);
                let (ok, _) = source.run(
                    cmd,
                    &format!("add --service {service} --credential {credential}"),
                    None,
                    CLI_TIMEOUT,
                    log,
                    false,
                );
                assert!(ok, "seal {} failed; {}", spec.label, log.context());
            }
            SoftMaterial::BrowserSession {
                profile,
                storage_state,
                ..
            } => {
                let bundle = SessionBundle::from_storage_state(
                    storage_state,
                    source.name,
                    Fingerprint::default(),
                    &DeviceBoundPolicy::default(),
                )
                .unwrap_or_else(|e| panic!("{}: not a storageState ({e})", spec.label));
                if bundle.migratability != Migratability::Migratable
                    || !plan_migration(&bundle).allowed
                {
                    log.record(format!(
                        "refused {} ({:?}): re-auth on target",
                        spec.label, bundle.migratability
                    ));
                    refused.push(spec.label.clone());
                    continue;
                }
                write_session_profile(&source.profiles_dir(), profile, &bundle);
            }
        }
    }
    refused
}

// =============================================================================
// Target-side reads (from what the PULL materialized, never from the source)
// =============================================================================

/// The registry credential JSON the target holds for `account`.
async fn target_registry_credential(target: &Host, account: &str) -> Option<Value> {
    let config = target.credentials_config();
    let registry = ah_credentials::storage::load_registry(&config).await.ok()?;
    let entry = registry.accounts.iter().find(|a| a.name == account)?;
    ah_credentials::storage::read_account_credentials(&config, entry, Some(PASSPHRASE))
        .await
        .ok()
}

/// The first string value under any of `keys`, searched depth-first.
fn find_string(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(Value::String(s)) = map.get(*key) {
                    return Some(s.clone());
                }
            }
            map.values().find_map(|v| find_string(v, keys))
        }
        Value::Array(items) => items.iter().find_map(|v| find_string(v, keys)),
        _ => None,
    }
}

/// The service-credential secret the target's vault holds.
fn target_service_secret(target: &Host, service: &str, credential: &str) -> Option<String> {
    let mut vault = ah_vault::Vault::open(target.credentials_dir());
    vault.unlock(PASSPHRASE).ok()?;
    let plaintext = vault.open_object(&ah_vault::svc_object_id(credential, service)).ok()?;
    let payload: Value = serde_json::from_slice(&plaintext).ok()?;
    payload.get("secret").and_then(Value::as_str).map(str::to_string)
}

/// The `Cookie` header the target's materialized profile sends to `url`
/// (domain-suffix + path-prefix match, persistent cookies not yet expired).
fn target_cookie_header(target: &Host, profile: &str, url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let path = parsed.path().to_string();
    let store = browser_credentials_migration::chromium::ChromiumCookieStore::new(
        target
            .profiles_dir()
            .join(profile)
            .join("browsers")
            .join("chromium")
            .join("Default"),
    );
    let now = chrono::Utc::now().timestamp();
    let pairs: Vec<String> = store
        .read_all_cookies_decrypted()
        .ok()?
        .into_iter()
        .filter(|c| {
            let domain = c.domain.trim_start_matches('.').to_ascii_lowercase();
            (host == domain || host.ends_with(&format!(".{domain}")))
                && path.starts_with(&c.path)
                && match c.expires {
                    browser_credentials_migration::CookieExpiry::AtUnixSeconds(ts) => ts > now,
                    browser_credentials_migration::CookieExpiry::Session => true,
                }
        })
        .filter_map(|c| match c.value {
            browser_credentials_migration::CookieValue::Plaintext(v) if !v.is_empty() => {
                Some(format!("{}={v}", c.name))
            }
            _ => None,
        })
        .collect();
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

/// The credential the target presents for `spec`, resolved from the target.
async fn target_presented_credential(target: &Host, spec: &SoftCredentialSpec) -> Option<String> {
    match &spec.material {
        SoftMaterial::IssuedToken { account, .. } => {
            let cred = target_registry_credential(target, account).await?;
            find_string(&cred, &["CLAUDE_CODE_OAUTH_TOKEN", "token", "access_token"])
        }
        SoftMaterial::RotatingLineage { account, .. } => {
            let cred = target_registry_credential(target, account).await?;
            find_string(&cred, &["access_token"])
        }
        SoftMaterial::StaticKey {
            service,
            credential,
            ..
        } => target_service_secret(target, service, credential),
        SoftMaterial::BrowserSession { profile, .. } => {
            let url = &spec.probe.as_ref()?.url;
            target_cookie_header(target, profile, url)
        }
    }
}

/// One authenticated probe. A redirect is never followed: providers answer an
/// unauthenticated request with a redirect to their login page, which is the
/// login ceremony Tier 2a must not trigger.
async fn probe_once(probe: &ProbeSpec, credential: &str) -> Result<(), ProviderError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| ProviderError::Hard(format!("build probe client: {e}")))?;
    let request = match &probe.auth {
        ProbeAuth::Key { header: None } => client.get(&probe.url).bearer_auth(credential),
        ProbeAuth::Key { header: Some(name) } => client.get(&probe.url).header(name, credential),
        ProbeAuth::Cookies => client.get(&probe.url).header("cookie", credential),
    };
    let response = request
        .send()
        .await
        .map_err(|e| FlakeClassifier::new().classify(format!("probe request: {e}")))?;
    let status = response.status();
    if status.is_redirection() {
        return Err(ProviderError::Hard(format!(
            "probe was redirected ({status}) — a login ceremony was triggered"
        )));
    }
    if status.is_success() {
        return Ok(());
    }
    Err(FlakeClassifier::new().classify(format!("probe answered {status}")))
}

/// `ah ask` verifications on the target (live only).
async fn ask_checks(
    target: &Host,
    specs: &[SoftCredentialSpec],
    plan: &AskPlan,
    log: &TestLog,
) -> Result<Vec<String>, String> {
    let Some(prompt) = plan.prompt.as_deref() else {
        return Ok(Vec::new());
    };
    let mut verified = Vec::new();
    for spec in specs {
        let mut cmd = match &spec.material {
            SoftMaterial::BrowserSession {
                profile,
                ask_service: Some(service),
                ..
            } => target.ah(&[
                "ask",
                "--service",
                service,
                "--browser-profile",
                profile,
                "--json",
                prompt,
            ]),
            SoftMaterial::IssuedToken {
                provider: "claude",
                account,
                ..
            } => {
                // The agent consumes the materialized setup token the way
                // `ah agent start --account` hands it over.
                let cred = target_registry_credential(target, account)
                    .await
                    .ok_or_else(|| format!("{}: no materialized registry entry", spec.label))?;
                let token = find_string(&cred, &["CLAUDE_CODE_OAUTH_TOKEN", "token"])
                    .ok_or_else(|| format!("{}: materialized entry holds no token", spec.label))?;
                let mut cmd = target.ah(&[
                    "ask",
                    "--only-agents",
                    "--include",
                    "claude",
                    "--json",
                    prompt,
                ]);
                cmd.env("CLAUDE_CODE_OAUTH_TOKEN", token);
                cmd
            }
            _ => continue,
        };
        cmd.env_remove("AH_SERVICE_SECRET");
        let (ok, out) = target.run(
            cmd,
            &format!("ask via {}", spec.label),
            None,
            ASK_TIMEOUT,
            log,
            true,
        );
        if !ok || out.trim().is_empty() {
            return Err(format!(
                "`ah ask` via {} did not answer; {}",
                spec.label,
                log.context()
            ));
        }
        verified.push(spec.label.clone());
    }
    Ok(verified)
}

/// Every file name under `dir`, recursively.
fn file_names_under(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                out.push(name.to_string());
            }
        }
    }
    out
}

// =============================================================================
// The pipeline
// =============================================================================

/// Seal `specs` on a source host, push them through the real blind relay,
/// pull and materialize them on a target executor with no hard credentials,
/// and verify each one there without a login ceremony. Panics (with the log
/// path) on any failure; never green-washes a skipped verification.
async fn propagate_and_verify(
    specs: &[SoftCredentialSpec],
    ask: &AskPlan,
    witness: Option<&dyn CeremonyWitness>,
    log: &TestLog,
) -> PipelineOutcome {
    let mut outcome = PipelineOutcome::default();
    let before = witness.map(CeremonyWitness::snapshot);

    // --- 1. Relay -------------------------------------------------------------
    let relay = Relay::start().await;
    log.record(format!("relay at {}", relay.url()));

    // --- 2. Source host: seal + push -------------------------------------------
    let source = Host::new("source");
    source.must(
        &["credentials", "init", "--device-name", "tier2a-source"],
        log,
    );
    outcome.refused_device_bound = seal_on_source(&source, specs, log);
    relay.register_on(&source, log);
    let push = ["credentials", "--json", "push", "--server", RELAY_NAME];
    let report = json_stdout(&source.must(&push, log), "push", log);
    outcome.pushed = string_list(&report["pushed"]);
    assert!(
        !outcome.pushed.is_empty(),
        "push uploaded nothing; {}",
        log.context()
    );

    // The relay is blind: no stored blob contains any credential value. Every
    // spec must contribute at least one checkable value, so the check cannot
    // pass vacuously.
    for spec in specs {
        assert!(
            !secret_values(&spec.material).is_empty(),
            "{} has no value long enough for the leak checks",
            spec.label
        );
    }
    let blobs = relay.stored_blobs();
    assert!(
        !blobs.is_empty(),
        "the relay stored nothing; {}",
        log.context()
    );
    for spec in specs {
        for value in secret_values(&spec.material) {
            assert!(
                blobs.iter().all(|b| !b.contains(&value)),
                "relay holds plaintext of {}; {}",
                spec.label,
                log.context()
            );
        }
    }

    // --- 3. Target executor: share the wrapped UMK, pull ------------------------
    let target = Host::new("target");
    let target_vault = target.credentials_dir().join("vault");
    std::fs::create_dir_all(&target_vault).expect("mkdir target vault");
    std::fs::copy(
        source.credentials_dir().join("vault").join("umk.json"),
        target_vault.join("umk.json"),
    )
    .expect("share the wrapped UMK with the target");
    relay.register_on(&target, log);
    let report = json_stdout(
        &target.must(
            &["credentials", "--json", "pull", "--server", RELAY_NAME],
            log,
        ),
        "pull",
        log,
    );
    outcome.pulled = string_list(&report["pulled"]);
    outcome.materialized = string_list(&report["registry"]["materialized"]);
    let mut pushed_sorted = outcome.pushed.clone();
    pushed_sorted.sort();
    let mut pulled_sorted = outcome.pulled.clone();
    pulled_sorted.sort();
    assert_eq!(
        pushed_sorted,
        pulled_sorted,
        "the target must pull exactly what was pushed; {}",
        log.context()
    );

    // A rotating lineage never travels: no object of its account was pushed
    // or pulled, and the target executor, its single holder, mints it itself.
    for spec in specs {
        if let SoftMaterial::RotatingLineage {
            provider, account, ..
        } = &spec.material
        {
            let id = ah_vault::object_id(account, provider);
            assert!(
                !outcome.pushed.contains(&id) && !outcome.pulled.contains(&id),
                "{} reached the relay; {}",
                spec.label,
                log.context()
            );
        }
    }
    outcome.seeded_on_target = seed_on_target(&target, specs, log);

    // The target registry lists the token accounts; device-bound sessions were
    // never materialized as profiles.
    let list = json_stdout(
        &target.must(&["credentials", "--json", "list"], log),
        "list",
        log,
    );
    let listed: Vec<String> = list["accounts"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x["name"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    for spec in specs {
        match &spec.material {
            SoftMaterial::IssuedToken { account, .. }
            | SoftMaterial::RotatingLineage { account, .. } => assert!(
                listed.contains(account),
                "target registry lacks {} ({account}); {}",
                spec.label,
                log.context()
            ),
            SoftMaterial::BrowserSession { profile, .. } => {
                let exists = target.profiles_dir().join(profile).join("metadata.json").is_file();
                let refused = outcome.refused_device_bound.contains(&spec.label);
                assert_eq!(
                    exists,
                    !refused,
                    "target profile {profile}: materialized={exists}, refused={refused}; {}",
                    log.context()
                );
            }
            SoftMaterial::StaticKey { .. } => {}
        }
    }

    // No hard credential is mounted on the target: nothing under its home (or
    // its cred-live dir) carries a hard-ref name.
    let hard_refs = TestAccountsRegistry::embedded().secret_refs_of(SecretTier::Hard);
    let names = file_names_under(&target.home);
    let names_dir = file_names_under(&target.empty_cred_live_dir);
    for name in names.iter().chain(&names_dir) {
        assert!(
            !hard_refs.contains(name) && classify_secret_ref(name) != Some(SecretTier::Hard),
            "target executor holds a hard credential file {name}; {}",
            log.context()
        );
    }

    // What the target holds right after the pull. A login ceremony (or a
    // refresh it forced) would rewrite these entries; step 5 checks they did
    // not change while the credentials were in use.
    let mut materialized_snapshot: BTreeMap<String, Option<Value>> = BTreeMap::new();
    for spec in specs {
        if let SoftMaterial::IssuedToken { account, .. }
        | SoftMaterial::RotatingLineage { account, .. } = &spec.material
        {
            materialized_snapshot.insert(
                account.clone(),
                target_registry_credential(&target, account).await,
            );
        }
    }

    // --- 4. Verify on the target ---------------------------------------------------
    let retry = RetryPolicy::default();
    let mut ledger = QuarantineLedger::new();
    let mut failures: Vec<String> = Vec::new();
    for spec in specs {
        if outcome.refused_device_bound.contains(&spec.label) {
            continue;
        }
        let Some(probe) = spec.probe.clone() else {
            continue;
        };
        let Some(credential) = target_presented_credential(&target, spec).await else {
            failures.push(format!(
                "{}: target holds no materialized credential",
                spec.label
            ));
            continue;
        };
        let result = run_with_retry_and_quarantine(&spec.label, &retry, &mut ledger, |_| {
            let probe = probe.clone();
            let credential = credential.clone();
            async move { probe_once(&probe, &credential).await }
        })
        .await;
        match result {
            RetryOutcome::Ok(()) => outcome.verified_by_probe.push(spec.label.clone()),
            RetryOutcome::Quarantined { last_reason, .. } => {
                failures.push(format!("{}: quarantined ({last_reason})", spec.label));
            }
            RetryOutcome::HardFailure(reason) => failures.push(format!("{}: {reason}", spec.label)),
        }
    }
    match ask_checks(&target, specs, ask, log).await {
        Ok(verified) => outcome.verified_by_ask = verified,
        Err(e) => failures.push(e),
    }
    assert!(
        failures.is_empty(),
        "verification failed: {failures:?}; {}",
        log.context()
    );

    // Every propagated credential was verified one way or the other.
    for spec in specs {
        if outcome.refused_device_bound.contains(&spec.label) {
            continue;
        }
        assert!(
            outcome.verified_by_probe.contains(&spec.label)
                || outcome.verified_by_ask.contains(&spec.label),
            "{} propagated but has no probe or `ah ask` verification configured; {}",
            spec.label,
            log.context()
        );
    }

    // --- 5. No login ceremony ---------------------------------------------------------
    for (account, before) in &materialized_snapshot {
        let after = target_registry_credential(&target, account).await;
        assert!(
            before.is_some() && after == *before,
            "target registry entry {account} was missing or rewritten during verification \
             (a login ceremony / re-mint); {}",
            log.context()
        );
    }
    if let (Some(witness), Some(before)) = (witness, before) {
        let after = witness.snapshot();
        assert_eq!(
            after,
            before,
            "a login ceremony / re-mint happened during the warm-start run \
             (ceremonies, mints) before={before:?} after={after:?}; {}",
            log.context()
        );
    }
    log.record(format!("outcome: {outcome:?}"));

    // The per-test log (kept on failure) records commands, statuses and the
    // `ah` JSON reports, never a credential value.
    let log_text = std::fs::read_to_string(&log.path).expect("read test log");
    for spec in specs {
        for value in secret_values(&spec.material) {
            assert!(
                !log_text.contains(&value),
                "the test log holds a credential value of {}; {}",
                spec.label,
                log.context()
            );
        }
    }
    outcome
}

/// Shortest value the substring leak checks look for. Real `storageState`s
/// carry short non-secret cookies (`1`, `true`, consent flags) that occur in
/// base64 ciphertext or a log by chance; a credential is never that short.
const MIN_LEAK_CHECK_LEN: usize = 12;

/// The secret values inside `material` that the blind-relay and log leak
/// checks look for (see [`MIN_LEAK_CHECK_LEN`]).
fn secret_values(material: &SoftMaterial) -> Vec<String> {
    let mut values = raw_secret_values(material);
    values.retain(|v| v.len() >= MIN_LEAK_CHECK_LEN);
    values
}

/// Every raw secret value inside `material`.
fn raw_secret_values(material: &SoftMaterial) -> Vec<String> {
    match material {
        SoftMaterial::IssuedToken { token, .. } => vec![token.clone()],
        SoftMaterial::RotatingLineage { auth_json, .. } => serde_json::from_str::<Value>(auth_json)
            .ok()
            .and_then(|v| find_string(&v, &["access_token"]))
            .into_iter()
            .collect(),
        SoftMaterial::StaticKey { secret, .. } => vec![secret.clone()],
        SoftMaterial::BrowserSession { storage_state, .. } => storage_state["cookies"]
            .as_array()
            .map(|c| c.iter().filter_map(|x| x["value"].as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
    }
}

// =============================================================================
// LIVE: real soft secrets (self-skips without them)
// =============================================================================

/// `AH_CRED_LIVE_<REF>_<SUFFIX>`, e.g. `AH_CRED_LIVE_CLAUDE_SETUP_TOKEN_PROBE_URL`.
fn live_ref_env(secret_ref: &str, suffix: &str) -> Option<String> {
    let key = format!(
        "AH_CRED_LIVE_{}_{suffix}",
        secret_ref.to_ascii_uppercase().replace('-', "_")
    );
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// The `ah ask --service` a live browser-session ref serves.
fn ask_service_for(secret_ref: &str) -> Option<&'static str> {
    [
        ("claude-", "claude"),
        ("chatgpt-", "chatgpt"),
        ("gemini-", "gemini"),
        ("grok-", "grok"),
    ]
    .into_iter()
    .find(|(prefix, _)| secret_ref.starts_with(prefix))
    .map(|(_, service)| service)
}

/// Build the live pipeline input from the soft gate's readable secrets.
fn live_specs(gate: &SoftLiveGate) -> Vec<SoftCredentialSpec> {
    let registry = TestAccountsRegistry::embedded();
    let secrets = gate.secrets().expect("a running soft gate exposes its secrets");
    let mut specs = Vec::new();
    for r in secrets.refs() {
        let value =
            secrets.read(r).unwrap_or_else(|e| panic!("read soft secret {}: {e}", r.name()));
        let provider = registry
            .accounts
            .iter()
            .find(|a| a.id == r.account_id())
            .map(|a| a.provider.clone())
            .unwrap_or_else(|| r.account_id().to_string());
        let account = format!("tier2a-{}", r.account_id());
        let key_probe = live_ref_env(r.name(), "PROBE_URL").map(|url| ProbeSpec {
            url,
            auth: ProbeAuth::Key {
                header: live_ref_env(r.name(), "PROBE_HEADER"),
            },
        });
        let material = match r.kind() {
            SoftSecretKind::LongLivedIssuedToken => match r.account_id() {
                "claude" => SoftMaterial::IssuedToken {
                    provider: "claude",
                    account,
                    token: value.expose().to_string(),
                },
                other => panic!("no mint path for long-lived token of account {other}"),
            },
            SoftSecretKind::RotatingToken => match r.account_id() {
                "codex" => SoftMaterial::RotatingLineage {
                    provider: "codex",
                    account,
                    auth_json: value.expose().to_string(),
                },
                other => panic!("no mint path for rotating lineage of account {other}"),
            },
            SoftSecretKind::StaticKey => SoftMaterial::StaticKey {
                service: provider,
                credential: r.name().to_string(),
                kind: if r.name().ends_with("-pat") {
                    "bearer-token"
                } else {
                    "api-key"
                },
                secret: value.expose().to_string(),
            },
            SoftSecretKind::SessionBundle => SoftMaterial::BrowserSession {
                profile: format!("tier2a-{}", r.name()),
                storage_state: serde_json::from_str(value.expose())
                    .unwrap_or_else(|e| panic!("{} must hold storageState JSON ({e})", r.name())),
                ask_service: ask_service_for(r.name()),
            },
        };
        let probe = match &material {
            SoftMaterial::BrowserSession { .. } => {
                live_ref_env(r.name(), "PROBE_URL").map(|url| ProbeSpec {
                    url,
                    auth: ProbeAuth::Cookies,
                })
            }
            _ => key_probe,
        };
        specs.push(SoftCredentialSpec {
            label: r.name().to_string(),
            material,
            probe,
        });
    }
    specs
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn e2e_live_cached_soft_credentials_propagate_and_serve_ah_ask() {
    let _env = env_snapshot::EnvSnapshot::take();
    let gate = soft_live_gate_from_env();
    if !gate.run() {
        let msg = gate
            .skip_message()
            .unwrap_or_else(|| "SKIP live soft credential suite: gate disabled".to_string());
        eprintln!("{msg}");
        skip_void!(&msg);
    }

    // --- Live path (trusted runner with soft refs only; never reached in CI/dev) ---
    let log = TestLog::new("live");
    let specs = live_specs(&gate);
    log.record(format!(
        "live soft refs: {:?}",
        specs.iter().map(|s| s.label.as_str()).collect::<Vec<_>>()
    ));
    let ask = AskPlan {
        prompt: Some(
            std::env::var("AH_CRED_LIVE_ASK_PROMPT")
                .unwrap_or_else(|_| "Reply with the single word: ready".to_string()),
        ),
    };
    // Against real providers the witness is the probes themselves (a redirect
    // to a login page fails the run) plus the registry staying unchanged.
    let outcome = propagate_and_verify(&specs, &ask, None, &log).await;
    eprintln!(
        "Tier 2a live: pushed {} object(s); seeded on the executor {:?}; verified by probe {:?}, \
         by ah ask {:?}; refused device-bound {:?}",
        outcome.pushed.len(),
        outcome.seeded_on_target,
        outcome.verified_by_probe,
        outcome.verified_by_ask,
        outcome.refused_device_bound
    );
}

// =============================================================================
// HERMETIC: invented soft credentials against ah-cred-test-server
// =============================================================================

/// The invented soft credentials, covering every soft kind Tier 2a carries.
fn hermetic_specs(mock_base: &str) -> (Vec<SoftCredentialSpec>, SoftCredentialAcceptance) {
    let host = url::Url::parse(mock_base)
        .expect("mock url")
        .host_str()
        .expect("host")
        .to_string();
    let whoami = format!("{mock_base}/api/whoami");
    let key_probe = |header: Option<&str>| {
        Some(ProbeSpec {
            url: whoami.clone(),
            auth: ProbeAuth::Key {
                header: header.map(str::to_string),
            },
        })
    };
    let session = |name: &str, value: &str, domain: &str| {
        json!({
            "cookies": [{
                "name": name, "value": value, "domain": domain, "path": "/",
                "expires": (chrono::Utc::now() + chrono::Duration::days(30)).timestamp() as f64,
                "httpOnly": true, "secure": false, "sameSite": "Lax"
            }],
            "origins": [{ "origin": format!("http://{domain}"), "localStorage": [] }]
        })
    };
    let setup_token = "sk-ant-oat01-FIXTURE-TIER2A-SETUP-TOKEN-000111";
    let lineage_access = "fixture-tier2a-codex-access";
    let api_key = "fixture-tier2a-static-api-key-222333";
    let pat = "fixture-tier2a-pat-444555";
    let cookie_value = "fixture-tier2a-session-666777";
    let specs = vec![
        SoftCredentialSpec {
            label: "fixture-claude-setup-token".to_string(),
            material: SoftMaterial::IssuedToken {
                provider: "claude",
                account: "tier2a-claude".to_string(),
                token: setup_token.to_string(),
            },
            probe: key_probe(None),
        },
        SoftCredentialSpec {
            label: "fixture-codex-consumer-lineage".to_string(),
            material: SoftMaterial::RotatingLineage {
                provider: "codex",
                account: "tier2a-codex".to_string(),
                auth_json: json!({
                    "OPENAI_API_KEY": null,
                    "tokens": {
                        "id_token": "fixture-tier2a-codex-id",
                        "access_token": lineage_access,
                        "refresh_token": "fixture-tier2a-codex-refresh",
                        "account_id": "fixture-tier2a-account"
                    },
                    "last_refresh": "2026-10-01T00:00:00Z"
                })
                .to_string(),
            },
            probe: key_probe(None),
        },
        SoftCredentialSpec {
            label: "fixture-cursor-api-key".to_string(),
            material: SoftMaterial::StaticKey {
                service: "cursor".to_string(),
                credential: "fixture-cursor-api-key".to_string(),
                kind: "api-key",
                secret: api_key.to_string(),
            },
            probe: key_probe(Some("x-api-key")),
        },
        SoftCredentialSpec {
            label: "fixture-copilot-pat".to_string(),
            material: SoftMaterial::StaticKey {
                service: "github-copilot".to_string(),
                credential: "fixture-copilot-pat".to_string(),
                kind: "bearer-token",
                secret: pat.to_string(),
            },
            probe: key_probe(None),
        },
        SoftCredentialSpec {
            label: "fixture-cursor-browser-session".to_string(),
            material: SoftMaterial::BrowserSession {
                profile: "tier2a-fixture-web".to_string(),
                storage_state: session("fixture_session", cookie_value, &host),
                ask_service: None,
            },
            probe: Some(ProbeSpec {
                url: whoami.clone(),
                auth: ProbeAuth::Cookies,
            }),
        },
        // Device-bound (Google DBSC policy): structurally refused, never pushed.
        SoftCredentialSpec {
            label: "fixture-gemini-session".to_string(),
            material: SoftMaterial::BrowserSession {
                profile: "tier2a-fixture-gemini".to_string(),
                storage_state: session("SID", "fixture-tier2a-dbsc", "accounts.google.com"),
                ask_service: None,
            },
            probe: None,
        },
    ];
    let acceptance = SoftCredentialAcceptance {
        bearer: BTreeMap::from([
            (setup_token.to_string(), "fixture-claude".to_string()),
            (lineage_access.to_string(), "fixture-codex".to_string()),
            (api_key.to_string(), "fixture-cursor-key".to_string()),
            (pat.to_string(), "fixture-copilot".to_string()),
        ]),
        cookies: vec![AcceptedCookie {
            name: "fixture_session".to_string(),
            value: cookie_value.to_string(),
            account: "fixture-cursor-web".to_string(),
        }],
    };
    (specs, acceptance)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn e2e_hermetic_cached_soft_credentials_propagate_without_login_ceremony() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("hermetic");

    // The mock provider, already "logged in": it accepts exactly the invented
    // soft credentials and counts every login-ceremony request.
    let state = ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (addr, server) =
        ah_cred_test_server::serve("127.0.0.1:0".parse().expect("addr"), state.clone())
            .await
            .expect("start ah-cred-test-server");
    let mock_base = format!("http://{addr}");
    let (specs, acceptance) = hermetic_specs(&mock_base);
    state.set_soft_credentials(acceptance.clone());

    // Control: the probe genuinely rejects an unknown credential, so a pass
    // below is the propagated credential authenticating, not an open door.
    let control = ProbeSpec {
        url: format!("{mock_base}/api/whoami"),
        auth: ProbeAuth::Key { header: None },
    };
    assert!(
        probe_once(&control, "fixture-not-accepted").await.is_err(),
        "the mock must reject an unknown credential"
    );
    // Re-declaring resets the control's rejection count, so the run below
    // starts clean.
    state.set_soft_credentials(acceptance);

    let witness = MockWitness(state.clone());
    let outcome = propagate_and_verify(&specs, &AskPlan::default(), Some(&witness), &log).await;

    // Every non-device-bound fixture authenticated on the target through its
    // probe, each counted once against its invented account.
    let mut probed = outcome.verified_by_probe.clone();
    probed.sort();
    assert_eq!(
        probed,
        vec![
            "fixture-claude-setup-token",
            "fixture-codex-consumer-lineage",
            "fixture-copilot-pat",
            "fixture-cursor-api-key",
            "fixture-cursor-browser-session",
        ],
        "{}",
        log.context()
    );
    assert_eq!(outcome.refused_device_bound, vec!["fixture-gemini-session"]);
    let hits = state.soft_probe_hits();
    for account in [
        "fixture-claude",
        "fixture-codex",
        "fixture-cursor-key",
        "fixture-copilot",
        "fixture-cursor-web",
    ] {
        assert_eq!(
            hits.get(account),
            Some(&1),
            "probe hits {hits:?}; {}",
            log.context()
        );
    }
    let report = state.ceremony_report();
    assert_eq!(report.login_ceremonies, 0, "{report:?}");
    assert_eq!(report.mint_count, 0, "{report:?}");
    assert_eq!(report.probe_rejections, 0, "{report:?}");
    // The device-bound session never left the source.
    assert!(
        outcome.pushed.iter().all(|id| !id.contains("gemini")),
        "a device-bound session reached the relay: {:?}",
        outcome.pushed
    );
    // The rotating lineage never left its executor: it was minted on the
    // target, and the source pushed (and the target pulled) no copy of it
    // (decision Q59; before it, the source minted it and pushed it here).
    assert_eq!(
        outcome.seeded_on_target,
        vec!["fixture-codex-consumer-lineage"]
    );
    assert!(
        outcome.pushed.iter().all(|id| !id.contains("codex")),
        "a rotating lineage reached the relay: {:?}",
        outcome.pushed
    );
    assert!(
        !outcome.materialized.iter().any(|label| label.contains("codex")),
        "the target materialized a rotating lineage from the relay: {:?}",
        outcome.materialized
    );
    eprintln!(
        "Tier 2a hermetic: pushed/pulled {} object(s) {:?}; materialized {:?}; verified by probe \
         {:?}; refused device-bound {:?}; ceremonies {} mints {}",
        outcome.pulled.len(),
        outcome.pulled,
        outcome.materialized,
        outcome.verified_by_probe,
        outcome.refused_device_bound,
        report.login_ceremonies,
        report.mint_count
    );
    server.abort();
}
