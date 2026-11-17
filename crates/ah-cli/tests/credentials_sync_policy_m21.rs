// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print diagnostics through the per-test log.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! Credential-Automation **M21** -- sync policy by credential tier, driven end
//! to end through the real `ah` binary and the real in-process `ah-rest-server`
//! blind relay (`specs/Credential-Minting-and-Sync.md` "Sync Policy by
//! Credential Tier"; `specs/Hard-Credential-Enrollment-and-Transfer.md` 2.2).
//!
//! Exact milestone test names:
//!
//! * [`test_credentials_push_and_pull_round_trip_through_the_relay`] -- one
//!   device mints a long-lived token, adds a static key, imports a browser
//!   session (M20 `import --from-browser`, which seals the managed profile's
//!   `acct/<slug>/browser-profile` object) and enrolls a TOTP hard factor; `push`
//!   uploads all of them; a second device that shares the wrapped UMK `pull`s
//!   and the credentials are materialized into its registry, vault, Agent
//!   Browser Profile cookie store and factor store. The relay's stored blobs
//!   contain none of the plaintext values.
//! * [`test_device_bound_refused_and_rotating_gated_on_opt_in`] -- a device-bound
//!   (Google, DBSC) session never reaches the relay, whether it came from
//!   `import --from-browser`, a hand-made managed profile or an object an older
//!   device delivered; an imported rotating login stays local on a bulk push,
//!   and `--include-rotating` with no LLM proxy host to hand it over to
//!   refuses it (decision Q50); one minted on a vault-enrolled device syncs
//!   with the concurrent-use warning.
//!
//! # Mocks and substitutions (justification)
//!
//! None of the credential path is mocked: the `ah` binary, the vault, the relay
//! server (a real single-user `ah-rest-server` with API-key auth), the registry
//! bridge, the cookie store and the factor store are production code. The
//! substitutions are the *inputs*: the browser home is a fixture Chrome
//! user-data directory with a plaintext-value `cookies` table (so no OS keystore
//! is involved); every identity is invented (`*@example.test`); and device 2
//! enrollment is the shared-wrapped-UMK copy the other sync suites use
//! (`vault_sync_e2e.rs`, `e2e_live_soft_credentials_m15.rs`) -- the enrollment
//! ceremony has its own suites. The one hand-built relay object in the second
//! test stands in for "an older device without this policy pushed it", which no
//! current `ah` binary can produce; it is sealed with the real vault library.
//!
//! No secret is printed: the per-test log records command lines and exit
//! statuses, and output only for commands whose output cannot carry a value.

use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use browser_credentials_migration::CookieWriter as _;
use rusqlite::Connection;
use serde_json::{Value, json};

/// The vault passphrase both devices share (device 2 shares the wrapped UMK).
const PASSPHRASE: &str = "m21-sync-policy-passphrase";
/// The `[servers.<name>]` catalog name the relay is registered under.
const RELAY_NAME: &str = "m21-relay";

const SETUP_TOKEN: &str = "sk-ant-oat01-FIXTURE-M21-SETUP-TOKEN-000111";
const STATIC_KEY: &str = "fixture-m21-static-api-key-222333";
const COOKIE_VALUE: &str = "fixture-m21-imported-session-666777";
const GOOGLE_COOKIE_VALUE: &str = "fixture-m21-google-session-888999";
const TOTP_SEED: &str = "JBSWY3DPEHPK3PXP";
const CHROMIUM_EPOCH_OFFSET: i64 = 11_644_473_600;

// =============================================================================
// Per-test log
// =============================================================================

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-m21-{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::write(&path, format!("m21 {name}\n")).expect("create test log");
        Self { path }
    }

    fn record(&self, line: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open log");
        writeln!(file, "{}", line.as_ref()).expect("append log");
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

// =============================================================================
// Hosts: isolated AH homes driving the real `ah` binary
// =============================================================================

struct Host {
    name: &'static str,
    _root: tempfile::TempDir,
    home: PathBuf,
}

impl Host {
    fn new(name: &'static str) -> Self {
        let root = tempfile::tempdir().expect("host tempdir");
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).expect("mkdir host home");
        Self {
            name,
            _root: root,
            home,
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

    /// An `ah` command fully isolated to this host; every ambient credential
    /// variable of the test process is removed.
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
            .env("GROK_HOME", self.home.join("grok-home"))
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env_remove("AH_PERSONAL_BROWSER_HOME")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("XAI_API_KEY")
            .env_remove("AH_SERVICE_SECRET")
            .env_remove("AH_TOTP_SECRET")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Run `cmd`, optionally feeding `stdin`; the command line and status go to
    /// the log, output only when `log_output`.
    fn run(
        &self,
        mut cmd: Command,
        what: &str,
        stdin: Option<&str>,
        log: &TestLog,
        log_output: bool,
    ) -> Output {
        if stdin.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn ah ({what}): {e}"));
        if let Some(text) = stdin {
            let mut pipe = child.stdin.take().expect("child stdin");
            pipe.write_all(text.as_bytes()).expect("write child stdin");
        }
        let output = child.reliable_wait_with_output().expect("wait for ah");
        log.record(format!("== [{}] {what}: {}", self.name, output.status));
        if log_output {
            log.record(format!(
                "stdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        output
    }

    /// A step that must succeed; returns stdout.
    fn must(&self, args: &[&str], log: &TestLog) -> String {
        let output = self.run(self.ah(args), &args.join(" "), None, log, true);
        assert!(
            output.status.success(),
            "[{}] `ah {}` failed; {}",
            self.name,
            args.join(" "),
            log.context()
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// A `--json` step that must succeed; returns the parsed report.
    fn must_json(&self, args: &[&str], log: &TestLog) -> Value {
        let out = self.must(args, log);
        serde_json::from_str(out.trim()).unwrap_or_else(|e| {
            panic!(
                "`ah {}` must print JSON ({e}); {}",
                args.join(" "),
                log.context()
            )
        })
    }

    /// Share this host's wrapped UMK with `other` (the device-2 enrollment
    /// equivalent) and register the relay on it.
    fn enroll_second_device(&self, other: &Host, relay: &Relay, log: &TestLog) {
        let vault_dir = other.credentials_dir().join("vault");
        std::fs::create_dir_all(&vault_dir).expect("mkdir target vault");
        std::fs::copy(
            self.credentials_dir().join("vault").join("umk.json"),
            vault_dir.join("umk.json"),
        )
        .expect("share the wrapped UMK");
        relay.register_on(other, log);
    }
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
    /// Start a single-user `ah-rest-server` with API-key auth. Its blind relay
    /// stores objects under a per-run directory (`AH_VAULT_OBJECTS_DIR`, read per
    /// request by the handler); the tests are `#[serial]` so no two share it.
    async fn start() -> Self {
        let objects_dir = tempfile::tempdir().expect("relay objects dir");
        std::env::set_var("AH_VAULT_OBJECTS_DIR", objects_dir.path());
        let api_key = format!("m21-relay-key-{}", uuid::Uuid::new_v4());
        let harness = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("REST bind addr"),
                api_key: Some(api_key.clone()),
                jwt_secret: Some(format!("m21-session-secret-{}", uuid::Uuid::new_v4())),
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

    /// The object ids the relay lists, via the real HTTP endpoint.
    async fn listed_ids(&self) -> BTreeSet<String> {
        let response: Value = reqwest::Client::new()
            .get(format!("{}/api/v1/vault/objects", self.url()))
            .header("Authorization", format!("ApiKey {}", self.api_key))
            .send()
            .await
            .expect("list relay objects")
            .json()
            .await
            .expect("relay listing JSON");
        response["objects"]
            .as_array()
            .expect("objects array")
            .iter()
            .filter_map(|o| o["objectId"].as_str().map(str::to_string))
            .collect()
    }

    /// Every stored object's raw on-disk JSON (the ciphertext envelope).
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
// Fixture browser home (a Chrome user-data directory)
// =============================================================================

fn chrome_dir(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    let relative = "Library/Application Support/Google/Chrome";
    #[cfg(not(target_os = "macos"))]
    let relative = ".config/google-chrome";
    home.join(relative)
}

fn write_json(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

/// A Chromium `cookies` table holding plaintext values (no OSCrypt), so the
/// import reads them without any keystore.
fn chromium_cookies_plaintext(db_path: &Path, cookies: &[(&str, &str, &str)]) {
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "DROP TABLE IF EXISTS cookies;
         CREATE TABLE cookies (creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL,
            top_frame_site_key TEXT NOT NULL DEFAULT '', name TEXT NOT NULL,
            value TEXT NOT NULL DEFAULT '', encrypted_value BLOB NOT NULL DEFAULT x'',
            path TEXT NOT NULL DEFAULT '/', expires_utc INTEGER NOT NULL DEFAULT 0,
            is_secure INTEGER NOT NULL DEFAULT 1, is_httponly INTEGER NOT NULL DEFAULT 1,
            last_access_utc INTEGER NOT NULL DEFAULT 0, has_expires INTEGER NOT NULL DEFAULT 1,
            is_persistent INTEGER NOT NULL DEFAULT 1, priority INTEGER NOT NULL DEFAULT 1,
            samesite INTEGER NOT NULL DEFAULT -1, source_scheme INTEGER NOT NULL DEFAULT 2,
            source_port INTEGER NOT NULL DEFAULT 443);",
    )
    .unwrap();
    let expires_utc =
        (chrono::Utc::now().timestamp() + 365 * 86_400 + CHROMIUM_EPOCH_OFFSET) * 1_000_000;
    for (host, name, value) in cookies {
        conn.execute(
            "INSERT INTO cookies (creation_utc, host_key, name, value, encrypted_value, expires_utc)
             VALUES (0, ?1, ?2, ?3, x'', ?4)",
            rusqlite::params![host, name, value, expires_utc],
        )
        .unwrap();
    }
}

/// A Chrome home whose `Default` profile is signed into Claude. With
/// `with_google`, `Profile 1` is signed into Google (the Gemini session, which
/// is DBSC default-on and so device-bound).
fn build_browser_home(home: &Path, with_google: bool) {
    let chrome = chrome_dir(home);
    let mut info = json!({
        "Default": { "name": "Personal", "user_name": "alice@example.test" }
    });
    if with_google {
        info["Profile 1"] = json!({ "name": "Google", "user_name": "carol@example.test" });
    }
    write_json(
        &chrome.join("Local State"),
        &json!({ "profile": { "info_cache": info } }),
    );
    write_json(&chrome.join("Default/Preferences"), &json!({}));
    chromium_cookies_plaintext(
        &chrome.join("Default/Network/Cookies"),
        &[(".claude.ai", "sessionKey", COOKIE_VALUE)],
    );
    if with_google {
        write_json(&chrome.join("Profile 1/Preferences"), &json!({}));
        chromium_cookies_plaintext(
            &chrome.join("Profile 1/Network/Cookies"),
            &[
                (".google.com", "SID", GOOGLE_COOKIE_VALUE),
                (".google.com", "__Secure-1PSID", GOOGLE_COOKIE_VALUE),
            ],
        );
    }
}

/// The cookies of a managed profile's Chromium store, as `(host, name, value)`.
fn profile_cookies(profiles_dir: &Path, profile: &str) -> Vec<(String, String, String)> {
    let store = browser_credentials_migration::chromium::ChromiumCookieStore::new(
        profiles_dir.join(profile).join("browsers").join("chromium").join("Default"),
    );
    store
        .read_all_cookies_decrypted()
        .map(|cookies| {
            cookies
                .into_iter()
                .filter_map(|c| match c.value {
                    browser_credentials_migration::CookieValue::Plaintext(v) => {
                        Some((c.domain, c.name, v))
                    }
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

// =============================================================================
// Report helpers
// =============================================================================

fn string_set(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The `registry.outcomes` entry for `label`.
fn outcome<'a>(report: &'a Value, label: &str) -> &'a Value {
    report["registry"]["outcomes"]
        .as_array()
        .and_then(|all| all.iter().find(|o| o["label"] == label))
        .unwrap_or_else(|| {
            panic!(
                "no outcome for {label} in {}",
                report["registry"]["outcomes"]
            )
        })
}

/// Fail if any relay blob holds any of `values` (plaintext on a blind relay).
fn assert_blind(relay: &Relay, values: &[&str], log: &TestLog) {
    let blobs = relay.stored_blobs();
    assert!(
        !blobs.is_empty(),
        "the relay stored nothing; {}",
        log.context()
    );
    for value in values {
        assert!(
            blobs.iter().all(|blob| !blob.contains(value)),
            "the relay holds a plaintext credential value; {}",
            log.context()
        );
    }
}

/// Whether `host`'s vault object `id` (what its push uploads under that id)
/// carries no login: absent, or the held entry the vault account registry
/// records for a single-holder login (VAR-AREQ1,
/// `specs/Vault-Account-Credentials.md` § The account entry: the
/// holder-tombstone shape, `credential` null), never the login itself.
fn carries_no_login(host: &Host, id: &str) -> bool {
    let mut vault = ah_vault::Vault::open(host.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock vault");
    match vault.read_sealed_object(id).expect("read") {
        None => true,
        Some(object) => {
            let plaintext: Value =
                serde_json::from_slice(&vault.open_sealed_object(&object).expect("open"))
                    .expect("json");
            plaintext["tombstone"] == true && plaintext["credential"].is_null()
        }
    }
}

fn vault_object_ids(host: &Host) -> BTreeSet<String> {
    let mut vault = ah_vault::Vault::open(host.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock vault");
    vault.read_sync_state().expect("sync state").objects.keys().cloned().collect()
}

// =============================================================================
// (b) push / pull round trip
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_credentials_push_and_pull_round_trip_through_the_relay() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("round-trip");
    let relay = Relay::start().await;

    // --- Source device: every kind of syncable credential ----------------------
    let source = Host::new("source");
    source.must(
        &["credentials", "init", "--device-name", "m21-source"],
        &log,
    );

    // A long-lived issued token (minted on a vault-enrolled device: sealed at mint).
    let out = source.run(
        source.ah(&[
            "credentials",
            "mint",
            "--provider",
            "claude",
            "--account",
            "alice-token",
            "--from-stdin",
        ]),
        "mint claude/alice-token",
        Some(&format!("{SETUP_TOKEN}\n")),
        &log,
        false,
    );
    assert!(out.status.success(), "mint failed; {}", log.context());

    // A static key (service credential).
    let mut add = source.ah(&[
        "credentials",
        "--json",
        "add",
        "--service",
        "cursor",
        "--credential",
        "m21-cursor-key",
        "--kind",
        "api-key",
    ]);
    add.env("AH_SERVICE_SECRET", STATIC_KEY);
    let out = source.run(add, "add --service cursor", None, &log, false);
    assert!(
        out.status.success(),
        "add --service failed; {}",
        log.context()
    );

    // A browser session imported by M20 (`import --from-browser` seals the
    // managed profile's `acct/<slug>/browser-profile` object).
    let fixture = tempfile::tempdir().expect("browser fixture home");
    build_browser_home(fixture.path(), false);
    let fixture_path = fixture.path().to_string_lossy().to_string();
    let imported = source.must_json(
        &[
            "credentials",
            "--json",
            "import",
            "--from-browser",
            "--all-profiles",
            "--browser-home",
            &fixture_path,
        ],
        &log,
    );
    let imported_rows = imported["results"].as_array().expect("import results");
    assert_eq!(imported_rows.len(), 1, "one session imported: {imported}");
    assert_eq!(imported_rows[0]["status"], "imported", "{imported}");
    let profile = imported_rows[0]["account"].as_str().expect("imported slug").to_string();
    let profile_object = ah_vault::object_id(&profile, "browser-profile");

    // An enrolled hard factor: a TOTP seed for the minted account.
    let mut totp = source.ah(&[
        "credentials",
        "2fa",
        "add-totp",
        "alice-token",
        "--label",
        "main",
    ]);
    totp.env("AH_TOTP_SECRET", TOTP_SEED);
    let out = source.run(totp, "2fa add-totp", None, &log, false);
    assert!(
        out.status.success(),
        "2fa add-totp failed; {}",
        log.context()
    );
    // A local-only factor (the IMAP app password) must NOT sync.
    let store = ah_credentials::two_factor::VaultTwoFactorStore::new(
        source.credentials_config(),
        PASSPHRASE,
    );
    store
        .enroll_local_secret(
            "alice-token",
            "imap",
            "imap-app-password",
            &json!({"password": "fixture-m21-imap-secret"}),
        )
        .await
        .expect("enroll a local-only factor");

    // --- Push -----------------------------------------------------------------
    relay.register_on(&source, &log);
    let pushed = source.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );
    let token_object = ah_vault::object_id("alice-token", "claude");
    let factor_object = ah_vault::object_id("alice-token", "2fa-main");
    let static_key_object = ah_vault::svc_object_id("m21-cursor-key", "cursor");
    let pushed_ids = string_set(&pushed["pushed"]);
    for id in [
        &token_object,
        &profile_object,
        &factor_object,
        &static_key_object,
    ] {
        assert!(
            pushed_ids.contains(id),
            "{id} must be pushed: {pushed_ids:?}; {}",
            log.context()
        );
    }
    let imap_object = ah_vault::object_id("alice-token", "2fa-imap");
    assert!(
        !pushed_ids.contains(&imap_object),
        "a local-only factor must not be pushed"
    );
    assert_eq!(
        relay.listed_ids().await,
        pushed_ids,
        "the relay lists exactly what was pushed"
    );

    // The operator can see what happened to each credential.
    let token = outcome(&pushed, "alice-token/claude");
    assert_eq!(token["tier"], "long-lived-issued-token");
    assert!(
        matches!(token["status"].as_str(), Some("synced" | "unchanged")),
        "{token}"
    );
    let session = outcome(&pushed, &format!("{profile}/browser-profile"));
    assert_eq!(session["tier"], "browser-session");
    assert!(
        matches!(session["status"].as_str(), Some("synced" | "unchanged")),
        "{session}"
    );
    let factor = outcome(&pushed, "alice-token/2fa:main");
    assert_eq!(factor["tier"], "hard-factor:totp");
    assert_eq!(factor["status"], "synced", "{factor}");
    let local_only = outcome(&pushed, "alice-token/2fa:imap");
    assert_eq!(local_only["status"], "skipped", "{local_only}");
    assert!(
        local_only["reason"].as_str().unwrap_or_default().contains("local-only"),
        "{local_only}"
    );

    // The relay is blind: no stored blob holds any plaintext value.
    assert_blind(
        &relay,
        &[
            SETUP_TOKEN,
            STATIC_KEY,
            COOKIE_VALUE,
            TOTP_SEED,
            "fixture-m21-imap-secret",
        ],
        &log,
    );

    // --- Second device: share the wrapped UMK, pull --------------------------------
    let target = Host::new("target");
    source.enroll_second_device(&target, &relay, &log);
    let pulled = target.must_json(
        &["credentials", "--json", "pull", "--server", RELAY_NAME],
        &log,
    );
    assert_eq!(
        string_set(&pulled["pulled"]),
        pushed_ids,
        "the target pulls exactly what was pushed"
    );
    for label in [
        "alice-token/claude",
        &format!("{profile}/browser-profile"),
        "alice-token/2fa:main",
    ] {
        assert_eq!(
            outcome(&pulled, label)["status"],
            "materialized",
            "{label}: {pulled}"
        );
    }

    // Materialized into the target REGISTRY ...
    let config = target.credentials_config();
    let registry = ah_credentials::storage::load_registry(&config).await.expect("target registry");
    let account = registry
        .accounts
        .iter()
        .find(|a| a.name == "alice-token")
        .expect("the minted account was materialized in the target registry");
    let credential =
        ah_credentials::storage::read_account_credentials(&config, account, Some(PASSPHRASE))
            .await
            .expect("read the materialized credential");
    assert!(
        credential.to_string().contains(SETUP_TOKEN),
        "the target holds the same token"
    );
    // ... the static key into the target VAULT ...
    let mut vault = ah_vault::Vault::open(target.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock target vault");
    let secret: Value = serde_json::from_slice(
        &vault.open_object(&static_key_object).expect("open the static key"),
    )
    .unwrap();
    assert_eq!(secret["secret"], STATIC_KEY);
    // ... the imported session into the target AGENT BROWSER PROFILE ...
    assert!(
        target.profiles_dir().join(&profile).join("metadata.json").is_file(),
        "profile materialized"
    );
    agent_browser_profiles::load_profile(target.profiles_dir().join(&profile))
        .expect("a loadable managed profile");
    assert!(
        profile_cookies(&target.profiles_dir(), &profile)
            .iter()
            .any(|(host, name, value)| host == ".claude.ai"
                && name == "sessionKey"
                && value == COOKIE_VALUE),
        "the imported session cookie is present in the target profile; {}",
        log.context()
    );
    // ... and the hard factor into the target FACTOR STORE (decryptable there,
    // the local-only one absent).
    let target_store =
        ah_credentials::two_factor::VaultTwoFactorStore::new(config.clone(), PASSPHRASE);
    let seed = target_store
        .open_secret("alice-token", "main")
        .await
        .expect("the TOTP factor reached the target");
    assert_eq!(seed["seed_base32"], TOTP_SEED);
    let labels: Vec<String> = target_store
        .list("alice-token")
        .await
        .expect("list factors")
        .into_iter()
        .map(|f| f.label)
        .collect();
    assert_eq!(
        labels,
        vec!["main".to_string()],
        "only the syncable factor reached the target"
    );

    // --- Convergence: a second pass seals and materializes nothing ----------------
    // (The sync client still re-PUTs every unchanged object on each push; that is
    // the recorded defect issues/2026-10-18-a-removed-account-keeps-its-vault-object-
    // and-the-next-push-re-uploads-it.org, so `pushed` is not asserted here. What the
    // policy layer owns is that nothing is re-sealed.)
    let again = source.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );
    assert!(
        string_set(&again["registry"]["sealed"]).is_empty(),
        "nothing re-sealed: {again}"
    );
    for label in ["alice-token/claude", "alice-token/2fa:main"] {
        assert_eq!(
            outcome(&again, label)["status"],
            "unchanged",
            "{label}: {again}"
        );
    }
    let again = target.must_json(
        &["credentials", "--json", "pull", "--server", RELAY_NAME],
        &log,
    );
    assert!(
        string_set(&again["registry"]["materialized"]).is_empty(),
        "a second pull materializes nothing: {again}"
    );
    assert_eq!(
        vault_object_ids(&target),
        vault_object_ids(&source),
        "both vaults hold the same objects"
    );
}

// =============================================================================
// (c) device-bound refused, rotating gated
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_device_bound_refused_and_rotating_gated_on_opt_in() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("policy");
    let relay = Relay::start().await;
    let source = Host::new("source");
    source.must(
        &["credentials", "init", "--device-name", "m21-policy-source"],
        &log,
    );
    relay.register_on(&source, &log);

    // Import from a browser home with a Claude session (syncable) and a Google
    // session (device-bound). The M20 import itself skips the Google session.
    let fixture = tempfile::tempdir().expect("browser fixture home");
    build_browser_home(fixture.path(), true);
    let fixture_path = fixture.path().to_string_lossy().to_string();
    let imported = source.must_json(
        &[
            "credentials",
            "--json",
            "import",
            "--from-browser",
            "--all-profiles",
            "--browser-home",
            &fixture_path,
        ],
        &log,
    );
    let rows = imported["results"].as_array().expect("import results");
    let google = rows
        .iter()
        .find(|r| r["provider"] == "gemini")
        .unwrap_or_else(|| panic!("a gemini row: {imported}"));
    assert_eq!(google["status"], "skipped", "{imported}");
    assert!(
        google["detail"].to_string().contains("device-bound"),
        "{google}"
    );
    let claude_profile = rows
        .iter()
        .find(|r| r["provider"] == "claude")
        .and_then(|r| r["account"].as_str())
        .expect("the claude session imported")
        .to_string();
    assert!(
        !source.profiles_dir().join("gemini-carol").exists(),
        "no profile for the device-bound session"
    );

    // A device-bound session that got into a managed profile some other way (a
    // hand-made profile; the profile name is a real Google one, the cookies are
    // Google's) must be refused at push.
    let bound_profile = "google-handmade";
    let profile_dir = source.profiles_dir().join(bound_profile);
    let chromium_default = profile_dir.join("browsers").join("chromium").join("Default");
    std::fs::create_dir_all(&chromium_default).unwrap();
    let now = chrono::Utc::now();
    agent_browser_profiles::ProfileMetadata {
        schema_version: 2,
        profile_name: bound_profile.to_string(),
        created_at: now,
        updated_at: now,
        created_by: vec!["m21-test".to_string()],
        ..Default::default()
    }
    .write_to(profile_dir.join("metadata.json"))
    .unwrap();
    let cookie = |domain: &str, name: &str| browser_credentials_migration::Cookie {
        domain: domain.to_string(),
        name: name.to_string(),
        path: "/".to_string(),
        value: browser_credentials_migration::CookieValue::Plaintext(
            GOOGLE_COOKIE_VALUE.to_string(),
        ),
        expires: browser_credentials_migration::CookieExpiry::AtUnixSeconds(
            now.timestamp() + 86_400,
        ),
        secure: true,
        http_only: true,
        same_site: browser_credentials_migration::SameSite::Lax,
        created: now.timestamp(),
        last_accessed: now.timestamp(),
    };
    browser_credentials_migration::chromium::ChromiumCookieStore::new(&chromium_default)
        .write_cookies(&[
            cookie(".google.com", "SID"),
            cookie("accounts.google.com", "__Secure-1PSID"),
        ])
        .unwrap();
    let bound_object = ah_vault::object_id(bound_profile, "browser-profile");

    // A rotating login imported from an agent's own file (never sealed by import),
    // and a rotating login minted on the vault-enrolled device (kept local too, Q59).
    let codex_home = source.home.join("codex-home");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(
        codex_home.join("auth.json"),
        json!({
            "OPENAI_API_KEY": null,
            "tokens": {"id_token": "fixture-m21-codex-id", "access_token": "fixture-m21-codex-access",
                       "refresh_token": "fixture-m21-codex-refresh", "account_id": "fixture-account"},
            "last_refresh": "2026-10-01T00:00:00Z"
        })
        .to_string(),
    )
    .unwrap();
    let imported_login = source.must_json(
        &["credentials", "--json", "import", "codex", "codex-login"],
        &log,
    );
    assert_eq!(
        imported_login["credential_kind"], "rotating-token",
        "{imported_login}"
    );
    let rotating_import_object = ah_vault::object_id("codex-login", "codex");
    let minted_auth = json!({
        "OPENAI_API_KEY": null,
        "tokens": {"id_token": "fixture-m21-minted-id", "access_token": "fixture-m21-minted-access",
                   "refresh_token": "fixture-m21-minted-refresh", "account_id": "fixture-account"},
        "last_refresh": "2026-10-01T00:00:00Z"
    })
    .to_string();
    let out = source.run(
        source.ah(&[
            "credentials",
            "mint",
            "--provider",
            "codex",
            "--account",
            "codex-minted",
            "--from-stdin",
        ]),
        "mint rotating codex/codex-minted",
        Some(&minted_auth),
        &log,
        false,
    );
    assert!(
        out.status.success(),
        "mint rotating failed; {}",
        log.context()
    );
    // `mint` keeps a rotating login on this device (decision Q59) and warns
    // that it must have a single holder.
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("codex-minted/codex is a rotating OAuth credential"),
        "mint of a rotating credential emits the concurrent-use warning; {}",
        log.context()
    );
    let minted_object = ah_vault::object_id("codex-minted", "codex");

    // --- Default bulk push -------------------------------------------------------
    let push = source.run(
        source.ah(&["credentials", "--json", "push", "--server", RELAY_NAME]),
        "push (default)",
        None,
        &log,
        false,
    );
    assert!(
        push.status.success(),
        "a refusal is the policy working and must not fail the push; {}",
        log.context()
    );
    let report: Value = serde_json::from_slice(&push.stdout).expect("push JSON");
    let uploaded = relay.listed_ids().await;
    assert_eq!(string_set(&report["pushed"]), uploaded, "{report}");
    // Device-bound: refused, recorded, never uploaded.
    let refused = outcome(&report, &format!("{bound_profile}/browser-profile"));
    assert_eq!(refused["status"], "refused", "{refused}");
    assert_eq!(refused["tier"], "browser-session");
    let dropped = refused["dropped"].as_array().expect("recorded dropped items");
    assert!(
        dropped.iter().any(|d| d["what"] == "SID"
            && d["reason"].as_str().unwrap_or_default().contains("device-bound")),
        "the refusal records the dropped device-bound cookie: {refused}"
    );
    assert!(
        !refused.to_string().contains(GOOGLE_COOKIE_VALUE),
        "a dropped item never carries a value"
    );
    assert!(
        report["registry"]["refused"].to_string().contains(bound_profile),
        "the refusal is listed under `refused`: {report}"
    );
    assert!(
        !report["registry"]["skipped"].to_string().contains(bound_profile),
        "a refusal is not a skip (which would fail the push)"
    );
    assert!(
        !uploaded.contains(&bound_object),
        "the device-bound session never reached the relay"
    );
    // The syncable imported session did.
    assert!(
        uploaded.contains(&ah_vault::object_id(&claude_profile, "browser-profile")),
        "{uploaded:?}"
    );
    // Rotating: the imported and the minted login both stay local with a reason (Q59).
    let skipped = outcome(&report, "codex-login/codex");
    assert_eq!(skipped["status"], "skipped", "{skipped}");
    assert!(
        skipped["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("rotating login kept on this device"),
        "{skipped}"
    );
    assert!(
        !uploaded.contains(&rotating_import_object)
            || carries_no_login(&source, &rotating_import_object),
        "an imported rotating login is not bulk-pushed (only its held entry is)"
    );
    // Decision Q59: minting on a vault-enrolled device is no longer an opt-in
    // into sync (it sealed the login for every device before); the minted
    // rotating login stays on this device like the imported one.
    assert!(
        !uploaded.contains(&minted_object) || carries_no_login(&source, &minted_object),
        "a rotating login minted on a vault-enrolled device is never bulk-pushed"
    );
    assert_eq!(
        outcome(&report, "codex-minted/codex")["status"],
        "skipped",
        "never sealed at mint, and push keeps it local: {report}"
    );

    // --- push --include-rotating: no LLM proxy host to hand the imported login
    // over to, so it is refused, never sealed for every device (decision Q50);
    // DBSC still refused -----
    let report = source.must_json(
        &[
            "credentials",
            "--json",
            "push",
            "--server",
            RELAY_NAME,
            "--include-rotating",
        ],
        &log,
    );
    let uploaded = relay.listed_ids().await;
    assert!(
        !uploaded.contains(&rotating_import_object)
            || carries_no_login(&source, &rotating_import_object),
        "--include-rotating never uploads a rotating login without a custodian"
    );
    let refused = outcome(&report, "codex-login/codex");
    assert_eq!(refused["status"], "refused", "{refused}");
    assert!(
        refused["reason"]
            .as_str()
            .unwrap_or_default()
            .starts_with("rotating_login_has_no_custodian"),
        "{refused}"
    );
    assert_eq!(
        outcome(&report, &format!("{bound_profile}/browser-profile"))["status"],
        "refused",
        "no opt-in flag lifts a device-bound refusal"
    );
    assert!(!uploaded.contains(&bound_object), "still never uploaded");

    // --- Pull side: a device-bound object delivered by an older device ------------------
    // Seal a profile envelope with Google cookies straight into the source vault
    // (as a pre-policy device would have) and push it as an already-sealed object.
    let legacy_profile = "google-legacy";
    {
        let mut vault = ah_vault::Vault::open(source.credentials_dir());
        vault.unlock(PASSPHRASE).expect("unlock source vault");
        let now = chrono::Utc::now();
        let metadata = agent_browser_profiles::ProfileMetadata {
            schema_version: 2,
            profile_name: legacy_profile.to_string(),
            created_at: now,
            updated_at: now,
            created_by: vec!["m21-test".to_string()],
            ..Default::default()
        };
        let envelope = json!({
            "format": "ah-browser-profile-session/v1",
            "profile_name": legacy_profile,
            "metadata": metadata,
            "cookies": [cookie(".google.com", "SID"), cookie(".google.com", "__Secure-1PSID")],
        });
        vault
            .seal_registry_credential(
                legacy_profile,
                "browser-profile",
                envelope.to_string().as_bytes(),
            )
            .expect("seal the legacy device-bound envelope");
    }
    source.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    let legacy_object = ah_vault::object_id(legacy_profile, "browser-profile");
    assert!(
        relay.listed_ids().await.contains(&legacy_object),
        "the legacy object is on the relay"
    );

    let target = Host::new("target");
    source.enroll_second_device(&target, &relay, &log);
    let pulled = target.must_json(
        &["credentials", "--json", "pull", "--server", RELAY_NAME],
        &log,
    );
    let refused = outcome(&pulled, &format!("{legacy_profile}/browser-profile"));
    assert_eq!(refused["status"], "refused", "{refused}");
    assert!(
        !refused["dropped"].as_array().expect("dropped").is_empty(),
        "{refused}"
    );
    assert!(
        !target.profiles_dir().join(legacy_profile).exists(),
        "a device-bound session is never materialized into a profile"
    );
    // The legitimately synced credentials did arrive; neither rotating login,
    // imported or minted, reached another device (decision Q59: before it, the
    // minted one was sealed at mint and materialized here).
    assert!(target.profiles_dir().join(&claude_profile).join("metadata.json").is_file());
    // The target lists them from the vault (the vault is the account
    // registry, VAR-AREQ1), as metadata entries with no key file.
    let target_registry = ah_credentials::storage::load_registry(&target.credentials_config())
        .await
        .expect("target registry");
    for (name, label) in [
        ("codex-minted", "codex-minted/codex"),
        ("codex-login", "codex-login/codex"),
    ] {
        assert!(
            !pulled["registry"]["materialized"].to_string().contains(label),
            "the rotating login {label} never reaches another device: {pulled}"
        );
        assert!(
            target_registry
                .find_account_by_name_and_agent(name, &ah_credentials::AgentSoftware::Codex)
                .is_none_or(|account| account.is_metadata_entry())
                && !target.credentials_dir().join("keys").join(name).join("codex.json").exists(),
            "the target holds no copy of {label}"
        );
    }
    assert_blind(
        &relay,
        &[
            "fixture-m21-codex-refresh",
            "fixture-m21-minted-refresh",
            COOKIE_VALUE,
            GOOGLE_COOKIE_VALUE,
        ],
        &log,
    );
}
