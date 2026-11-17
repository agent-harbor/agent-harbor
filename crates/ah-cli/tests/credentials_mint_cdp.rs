// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for the CDP-attached consent mint (Credential-Automation
//! M20, CM3): `ah credentials mint --browser-profile/--profile-dir` and
//! `ah credentials import --from-browser --mint-tokens`. Specs:
//! `specs/Credential-Minting-and-Sync.md` § "CDP-Attached Consent Mint (CM3)",
//! `specs/CLI/credentials.md`.
//!
//! # What runs for real
//!
//! The real `ah` binary, a REAL Chromium (the Nix dev shell's `chromium`, or
//! `AH_TEST_CHROMIUM` / `PLAYWRIGHT_CHROMIUM_EXECUTABLE`) started headless on a
//! real user-data directory and attached over a real DevTools WebSocket, real
//! SQLite cookie stores, the real registry, and a real `ah-vault`. Nothing here
//! is skipped when Chromium is missing: a missing browser fails the test with a
//! message, because the milestone asserts the real-browser path.
//!
//! # Mocks, and why each is needed
//!
//! * The provider is the in-process hermetic mock `ah-cred-test-server`
//!   (`/consent/token`, `/v1/messages`, `/api/consent/*`). A live provider needs
//!   a real subscription and must never be contacted from CI; the mock serves
//!   exactly the documented consent contract and answers the probe with the
//!   invented organization of the account the token was issued to. It proves
//!   the driver, the fail-closed paths and the sealing, not the live page.
//! * `--host-resolver-rules` (via `AH_MINT_BROWSER_ARGS`) maps the invented
//!   host `claude.example.test`-style names and `claude.ai` to loopback in the
//!   import test, because the import writes `.claude.ai` cookies (the scan only
//!   recognises real provider domains) and the browser must send them to the
//!   mock. Only the browser's name resolution is redirected; no real host is
//!   contacted.
//! * `--no-sandbox` and friends (same variable): the Nix/CI sandbox cannot run
//!   Chromium's own sandbox.
//!
//! Every identity is invented (`*@example.test`); session cookie values and
//! issued tokens are markers that the tests assert never reach stdout/stderr.
//!
//! # Platform
//!
//! Compiled on Linux only. The Nix dev shell provisions a launchable Chromium
//! (and Xvfb for the `AH_TEST_HEADED` variant) on Linux; on macOS it deliberately sets no
//! Chromium executable (the full Chrome for Testing binary crashes on Apple
//! Silicon, see `nix/devshell.nix`), so there is nothing for these tests to start
//! and the file is compiled out there rather than failing. macOS CI therefore
//! does not exercise the real-browser path. The driver itself has no OS-specific
//! code and its pure logic is unit-tested in `ah_credentials::cdp_mint` everywhere.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)]

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_cred_test_server::consent::{ConsentScript, ConsentVariant};
use ah_cred_test_server::soft_probe::{AcceptedCookie, SoftCredentialAcceptance};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use browser_credentials_migration::chromium::ChromiumCookieStore;
use browser_credentials_migration::{Cookie, CookieExpiry, CookieValue, CookieWriter, SameSite};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

#[path = "common/chromium_v10_fixture.rs"]
mod chromium_v10_fixture;

const PASSPHRASE: &str = "correct horse battery staple";
const ALICE_COOKIE: &str = "alice-session-marker-0001";
const BOB_COOKIE: &str = "bob-session-marker-0002";
const ALICE: &str = "alice@example.test";
const BOB: &str = "bob@example.test";
const CHROMIUM_EPOCH_OFFSET: i64 = 11_644_473_600;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn chromium() -> PathBuf {
    for var in ["AH_TEST_CHROMIUM", "PLAYWRIGHT_CHROMIUM_EXECUTABLE"] {
        if let Some(path) = std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_file()) {
            return path;
        }
    }
    which::which("chromium").unwrap_or_else(|_| {
        panic!(
            "no Chromium found: run inside the Nix dev shell, or set AH_TEST_CHROMIUM to a \
             Chromium executable (this test asserts the real-browser path and does not skip)"
        )
    })
}

/// `--headless` unless `AH_TEST_HEADED` is set, which runs the same tests with a
/// visible window (CI wraps that variant in Xvfb).
fn headless() -> Vec<&'static str> {
    if std::env::var_os("AH_TEST_HEADED").is_some() {
        Vec::new()
    } else {
        vec!["--headless"]
    }
}

/// Browser flags every run needs, plus `extra`.
fn browser_args(extra: &str) -> String {
    format!("--no-sandbox --disable-gpu --disable-dev-shm-usage --no-zygote {extra}")
}

struct Mock {
    state: AppState,
    port: u16,
    _server: tokio::task::JoinHandle<()>,
}

impl Mock {
    async fn start() -> Self {
        let state = AppState::new(ServerConfig::default());
        let (addr, server) = serve("127.0.0.1:0".parse().unwrap(), state.clone())
            .await
            .expect("start the mock provider");
        Self {
            state,
            port: addr.port(),
            _server: server,
        }
    }

    /// Declare which session cookies are signed in, and each account's org.
    fn script(&self, accounts: &[(&str, &str, &str)], variant: ConsentVariant) {
        self.state.set_soft_credentials(SoftCredentialAcceptance {
            bearer: BTreeMap::new(),
            cookies: accounts
                .iter()
                .map(|(account, cookie, _)| AcceptedCookie {
                    name: "sessionKey".to_string(),
                    value: cookie.to_string(),
                    account: account.to_string(),
                })
                .collect(),
        });
        self.state.set_consent_script(ConsentScript {
            orgs: accounts
                .iter()
                .map(|(account, _, org)| (account.to_string(), org.to_string()))
                .collect(),
            variant,
        });
    }

    fn consent_url(&self, host: &str) -> String {
        format!("http://{host}:{}/consent/token", self.port)
    }

    fn probe_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

fn year_ahead() -> i64 {
    chrono::Utc::now().timestamp() + 365 * 86_400
}

/// Write a signed-in Chromium profile: one session cookie for `host`.
fn write_signed_in_profile(user_data_dir: &Path, host: &str, value: &str) {
    let default = user_data_dir.join("Default");
    std::fs::create_dir_all(&default).unwrap();
    ChromiumCookieStore::new(&default)
        .write_cookies(&[Cookie {
            domain: host.to_string(),
            name: "sessionKey".to_string(),
            path: "/".to_string(),
            value: CookieValue::Plaintext(value.to_string()),
            expires: CookieExpiry::AtUnixSeconds(year_ahead()),
            secure: false,
            http_only: true,
            same_site: SameSite::Lax,
            created: chrono::Utc::now().timestamp(),
            last_accessed: chrono::Utc::now().timestamp(),
        }])
        .expect("write the signed-in cookie");
}

struct Env {
    decoy: TempDir,
    ah_home: TempDir,
    profiles: TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            decoy: TempDir::new().unwrap(),
            ah_home: TempDir::new().unwrap(),
            profiles: TempDir::new().unwrap(),
        }
    }

    /// The `ah` binary on decoy HOME/AH_HOME/profiles so nothing real is touched.
    /// stdin is null: a mint that still needed a pasted token would read EOF
    /// and fail, which is exactly what these tests must catch.
    fn ah(&self, args_env: &str) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.env("HOME", self.decoy.path())
            .env("XDG_CONFIG_HOME", self.decoy.path().join(".config"))
            .env("XDG_DATA_HOME", self.decoy.path().join(".local/share"))
            .env("AH_HOME", self.ah_home.path())
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles.path())
            .env("AH_MINT_BROWSER_ARGS", args_env)
            .env_remove("AH_PERSONAL_BROWSER_HOME")
            .env_remove("AH_MINT_CONSENT_URL")
            .env_remove("AH_MINT_PROBE_BASE_URL")
            .env_remove("AH_VAULT_PASSPHRASE")
            .stdin(Stdio::null());
        cmd
    }

    fn creds_dir(&self) -> PathBuf {
        self.ah_home.path().join("credentials")
    }

    /// Create the hermetic vault the CLI will open from `AH_HOME`.
    fn create_vault(&self) {
        std::fs::create_dir_all(self.creds_dir()).unwrap();
        let mut vault = ah_vault::Vault::open(self.creds_dir());
        vault.create_first_device(PASSPHRASE, "mint-test-device").expect("create vault");
    }

    /// The token stored in the registry for `account` (agent claude), if any.
    fn stored_token(&self, account: &str) -> Option<String> {
        let path = self.creds_dir().join("keys").join(account).join("claude.json");
        let text = std::fs::read_to_string(path).ok()?;
        extract_token(&text)
    }

    fn registry_text(&self) -> String {
        std::fs::read_to_string(self.creds_dir().join("accounts.toml")).unwrap_or_default()
    }
}

fn extract_token(text: &str) -> Option<String> {
    let start = text.find("sk-ant-oat01-mock-")?;
    Some(
        text[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect(),
    )
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn all_output(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Run a blocking command off the async runtime so the in-process mock keeps
/// serving while the CLI and its browser talk to it.
async fn run(mut cmd: Command) -> Output {
    tokio::task::spawn_blocking(move || cmd.reliable_output().expect("run ah"))
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// CM3: mint
// ---------------------------------------------------------------------------

/// The milestone's persisted CM3 test. Attached to an authenticated profile, the
/// mint completes the consent and seals the issued token with NO manual paste:
/// stdin is closed, so a flow that still needed a paste would end with no token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_cdp_mint_drives_consent_on_an_authenticated_profile() {
    let mock = Mock::start().await;
    mock.script(
        &[(ALICE, ALICE_COOKIE, "org-alice-0001")],
        ConsentVariant::Normal,
    );
    let env = Env::new();
    env.create_vault();
    let profile = TempDir::new().unwrap();
    write_signed_in_profile(profile.path(), "127.0.0.1", ALICE_COOKIE);

    let mut cmd = env.ah(&browser_args(""));
    cmd.env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        .args([
            "credentials",
            "mint",
            "--provider",
            "claude",
            "--account",
            "cdp-alice",
        ])
        .arg("--profile-dir")
        .arg(profile.path())
        .arg("--consent-url")
        .arg(mock.consent_url("127.0.0.1"))
        .arg("--probe-url")
        .arg(mock.probe_url())
        .arg("--browser-bin")
        .arg(chromium())
        .args(headless());
    let output = run(cmd).await;
    let text = all_output(&output);
    assert!(output.status.success(), "mint failed: {text}");

    // The provider saw exactly one approval, for the signed-in account.
    let report = mock.state.consent_report();
    assert!(report.pages_served >= 1, "{report:?}");
    assert_eq!(report.approvals, 1, "{report:?}");
    assert_eq!(report.issued.get(ALICE), Some(&1), "{report:?}");
    assert_eq!(
        report.probes.get(ALICE),
        Some(&1),
        "the token must be probed once: {report:?}"
    );

    // What the registry holds is the token the provider issued.
    let stored = env.stored_token("cdp-alice").expect("a token is stored in the registry");
    assert_eq!(report.issued_sha256[ALICE], vec![sha256_hex(&stored)]);
    let registry = env.registry_text();
    assert!(
        registry.contains("long-lived-issued-token") || registry.contains("LongLivedIssuedToken"),
        "the account must be a LongLivedIssuedToken: {registry}"
    );

    // Sealed into the vault, and the sealed plaintext carries the same token.
    let mut vault = ah_vault::Vault::open(env.creds_dir());
    vault.unlock(PASSPHRASE).expect("unlock vault");
    let sealed = vault
        .read_sealed_object(&ah_vault::object_id("cdp-alice", "claude"))
        .expect("read sealed object")
        .expect("the minted token is sealed in the vault");
    let plaintext =
        String::from_utf8_lossy(&vault.open_sealed_object(&sealed).unwrap()).to_string();
    assert_eq!(extract_token(&plaintext).as_deref(), Some(stored.as_str()));

    // No secret on any output stream.
    assert!(!text.contains(&stored), "the token leaked to the output");
    assert!(
        !text.contains(ALICE_COOKIE),
        "the session cookie leaked to the output"
    );
}

/// The managed-profile spelling reaches the same result, and the profile it
/// attaches to is the one named (its own lock is released afterwards).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mint_attaches_to_a_managed_agent_browser_profile() {
    let mock = Mock::start().await;
    mock.script(
        &[(ALICE, ALICE_COOKIE, "org-alice-0001")],
        ConsentVariant::Normal,
    );
    let env = Env::new();
    let chromium_dir = env.profiles.path().join("alice-profile/browsers/chromium");
    write_signed_in_profile(&chromium_dir, "127.0.0.1", ALICE_COOKIE);
    agent_browser_profiles::ProfileMetadata {
        schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
        profile_name: "alice-profile".to_string(),
        ..agent_browser_profiles::ProfileMetadata::default()
    }
    .write_to(env.profiles.path().join("alice-profile/metadata.json"))
    .unwrap();

    let mut cmd = env.ah(&browser_args(""));
    cmd.args([
        "credentials",
        "mint",
        "--provider",
        "claude",
        "--account",
        "managed-alice",
    ])
    .args(["--browser-profile", "alice-profile"])
    .arg("--consent-url")
    .arg(mock.consent_url("127.0.0.1"))
    .arg("--probe-url")
    .arg(mock.probe_url())
    .arg("--browser-bin")
    .arg(chromium())
    .args(headless());
    let output = run(cmd).await;
    assert!(
        output.status.success(),
        "mint failed: {}",
        all_output(&output)
    );
    assert!(env.stored_token("managed-alice").is_some());
    assert!(
        !env.profiles.path().join("alice-profile/.ah-browser.lock").exists(),
        "the profile lock must be released after the mint"
    );
}

/// Fail closed: every unexpected state stores nothing, says why, and ends with
/// the manual-paste fallback. One browser run per case, all on a signed-in
/// profile except the first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cdp_mint_fails_closed_without_storing_anything() {
    let mock = Mock::start().await;
    let env = Env::new();
    let signed_in = TempDir::new().unwrap();
    write_signed_in_profile(signed_in.path(), "127.0.0.1", ALICE_COOKIE);
    let signed_out = TempDir::new().unwrap();
    std::fs::create_dir_all(signed_out.path().join("Default")).unwrap();

    // (case, profile, variant, expected error fragment)
    let cases: [(&str, &Path, ConsentVariant, &str); 6] = [
        (
            "signed-out",
            signed_out.path(),
            ConsentVariant::Normal,
            "not signed in",
        ),
        (
            "unexpected-page",
            signed_in.path(),
            ConsentVariant::Unexpected,
            "not in the expected state",
        ),
        (
            "ambiguous-approve",
            signed_in.path(),
            ConsentVariant::AmbiguousApprove,
            "2 approve buttons",
        ),
        (
            "refused",
            signed_in.path(),
            ConsentVariant::Refuse,
            "refused",
        ),
        (
            "no-token",
            signed_in.path(),
            ConsentVariant::NoToken,
            "no token was issued",
        ),
        (
            "malformed-token",
            signed_in.path(),
            ConsentVariant::MalformedToken,
            "unexpected shape",
        ),
    ];
    for (case, profile, variant, expected) in cases {
        mock.script(&[(ALICE, ALICE_COOKIE, "org-alice-0001")], variant);
        let mut cmd = env.ah(&browser_args(""));
        cmd.args([
            "credentials",
            "mint",
            "--provider",
            "claude",
            "--account",
            "failcase",
        ])
        .arg("--profile-dir")
        .arg(profile)
        .arg("--consent-url")
        .arg(mock.consent_url("127.0.0.1"))
        .arg("--probe-url")
        .arg(mock.probe_url())
        .arg("--browser-bin")
        .arg(chromium())
        .args(headless())
        .args(["--page-timeout", "6"]);
        let output = run(cmd).await;
        let text = all_output(&output);
        assert!(!output.status.success(), "{case}: must fail: {text}");
        assert!(
            text.contains(expected),
            "{case}: expected '{expected}' in: {text}"
        );
        assert!(
            text.contains("--token-stdin"),
            "{case}: no manual fallback hint: {text}"
        );
        assert!(
            env.stored_token("failcase").is_none(),
            "{case}: a token was stored"
        );
        assert!(
            !env.registry_text().contains("failcase"),
            "{case}: an account was created"
        );
        let report = mock.state.consent_report();
        assert!(
            report.probes.is_empty(),
            "{case}: nothing may be probed or stored when the consent did not complete: {report:?}"
        );
    }
}

/// Without `--consent-url` there is nothing to drive: fail closed before any
/// browser starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cdp_mint_requires_a_consent_url() {
    let env = Env::new();
    let profile = TempDir::new().unwrap();
    let mut cmd = env.ah("");
    cmd.args(["credentials", "mint", "--provider", "claude"])
        .arg("--profile-dir")
        .arg(profile.path());
    let output = run(cmd).await;
    let text = all_output(&output);
    assert!(!output.status.success());
    assert!(
        text.contains("--consent-url") && text.contains("--token-stdin"),
        "{text}"
    );
}

// ---------------------------------------------------------------------------
// M20: import --mint-tokens
// ---------------------------------------------------------------------------

/// A Chromium `cookies` table with plaintext values (basic / no OSCrypt) and
/// non-secure cookies, so the browser sends them to the plain-http mock.
fn chromium_cookies_plaintext(db_path: &Path, cookies: &[(&str, &str, &str)]) {
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "DROP TABLE IF EXISTS cookies;
         CREATE TABLE cookies (creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL,
            top_frame_site_key TEXT NOT NULL DEFAULT '', name TEXT NOT NULL,
            value TEXT NOT NULL DEFAULT '', encrypted_value BLOB NOT NULL DEFAULT x'',
            path TEXT NOT NULL DEFAULT '/', expires_utc INTEGER NOT NULL DEFAULT 0,
            is_secure INTEGER NOT NULL DEFAULT 0, is_httponly INTEGER NOT NULL DEFAULT 1,
            last_access_utc INTEGER NOT NULL DEFAULT 0, has_expires INTEGER NOT NULL DEFAULT 1,
            is_persistent INTEGER NOT NULL DEFAULT 1, priority INTEGER NOT NULL DEFAULT 1,
            samesite INTEGER NOT NULL DEFAULT -1, source_scheme INTEGER NOT NULL DEFAULT 1,
            source_port INTEGER NOT NULL DEFAULT 80);",
    )
    .unwrap();
    let expires_utc = (year_ahead() + CHROMIUM_EPOCH_OFFSET) * 1_000_000;
    for (host, name, value) in cookies {
        conn.execute(
            "INSERT INTO cookies (creation_utc, host_key, name, value, encrypted_value, expires_utc)
             VALUES (0, ?1, ?2, ?3, x'', ?4)",
            rusqlite::params![host, name, value, expires_utc],
        )
        .unwrap();
    }
}

fn chrome_dir(home: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    let relative = "Library/Application Support/Google/Chrome";
    #[cfg(target_os = "windows")]
    let relative = "AppData/Local/Google/Chrome/User Data";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let relative = ".config/google-chrome";
    home.join(relative)
}

/// A Chrome home with `Default` (Alice) and `Profile 1` (Bob), both signed in to
/// claude.ai with distinct session cookies.
fn build_two_claude_profiles(home: &Path, personal_cookie: &str, work_cookie: &str) {
    let chrome = chrome_dir(home);
    let write = |path: PathBuf, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    };
    write(
        chrome.join("Local State"),
        json!({ "profile": { "info_cache": {
            "Default": { "name": "Personal", "user_name": ALICE },
            "Profile 1": { "name": "Work", "user_name": BOB }
        } } }),
    );
    write(chrome.join("Default/Preferences"), json!({}));
    chromium_cookies_plaintext(
        &chrome.join("Default/Network/Cookies"),
        &[(".claude.ai", "sessionKey", personal_cookie)],
    );
    write(chrome.join("Profile 1/Preferences"), json!({}));
    chromium_cookies_plaintext(
        &chrome.join("Profile 1/Network/Cookies"),
        &[(".claude.ai", "sessionKey", work_cookie)],
    );
}

/// Replace both fixture profiles' cookie stores with ones holding ONLY
/// `v10`-encrypted values (as a real Chrome stores them), so an import must
/// resolve the OS keystore key to read them.
fn encrypt_profile_cookies(home: &Path, personal_cookie: &str, work_cookie: &str) {
    let chrome = chrome_dir(home);
    let expires_utc = (year_ahead() + CHROMIUM_EPOCH_OFFSET) * 1_000_000;
    for (dir, value) in [("Default", personal_cookie), ("Profile 1", work_cookie)] {
        let db = chrome.join(dir).join("Network/Cookies");
        chromium_cookies_plaintext(&db, &[]);
        chromium_v10_fixture::insert_encrypted_cookies(
            &db,
            expires_utc,
            &[(".claude.ai", "sessionKey", value)],
        );
    }
}

/// Import both profiles with `--mint-tokens` and return the parsed report.
async fn import_and_mint(env: &Env, mock: &Mock, home: &Path) -> (Output, Value) {
    let mut cmd = env.ah(&browser_args(
        "'--host-resolver-rules=MAP claude.ai 127.0.0.1'",
    ));
    cmd.env("AH_VAULT_PASSPHRASE", PASSPHRASE)
        // The explicit Safe Storage password is the only key source, so no OS
        // keychain is consulted; plaintext fixtures simply never need it.
        .env(
            chromium_v10_fixture::SAFE_STORAGE_PASSWORD_ENV,
            chromium_v10_fixture::SAFE_STORAGE_PASSWORD,
        )
        .args([
            "credentials",
            "import",
            "--from-browser",
            "--all-profiles",
            "--mint-tokens",
            "--json",
        ])
        .arg("--browser-home")
        .arg(home)
        .arg("--consent-url")
        .arg(mock.consent_url("claude.ai"))
        .arg("--probe-url")
        .arg(mock.probe_url())
        .arg("--browser-bin")
        .arg(chromium())
        .args(headless())
        .args(["--page-timeout", "20"]);
    let output = run(cmd).await;
    let doc = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    (output, doc)
}

fn result_for<'a>(doc: &'a Value, account: &str) -> &'a Value {
    doc["results"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["account"] == account && r["status"] == "imported"))
        .unwrap_or_else(|| panic!("no imported result for {account}: {doc}"))
}

/// The mint half of the milestone's multi-profile test: two profiles, the same
/// provider, distinct accounts; each is minted in its OWN profile, sealed, and
/// the probe tells the two organizations apart. (The session half is asserted by
/// `e2e_import_seals_a_distinct_session_bundle_per_profile_into_the_vault`; both
/// are re-asserted here against the same run.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_multi_profile_browser_import_seals_distinct_session_bundles_and_mints_tokens() {
    let mock = Mock::start().await;
    mock.script(
        &[
            (ALICE, ALICE_COOKIE, "org-alice-0001"),
            (BOB, BOB_COOKIE, "org-bob-0002"),
        ],
        ConsentVariant::Normal,
    );
    let env = Env::new();
    env.create_vault();
    let home = TempDir::new().unwrap();
    build_two_claude_profiles(home.path(), ALICE_COOKIE, BOB_COOKIE);
    // Both profiles hold only encrypted cookies: the run must resolve the keystore.
    encrypt_profile_cookies(home.path(), ALICE_COOKIE, BOB_COOKIE);

    let (output, doc) = import_and_mint(&env, &mock, home.path()).await;
    let text = all_output(&output);
    assert!(
        output.status.success(),
        "import --mint-tokens failed: {text}"
    );

    // Session half: two distinct accounts and distinct sealed profile objects.
    let personal = result_for(&doc, "claude-personal");
    let work = result_for(&doc, "claude-work");
    assert_ne!(personal["vaultObject"], work["vaultObject"]);
    assert!(personal["vaultObject"].is_string() && work["vaultObject"].is_string());

    // Human profile names and signed-in emails come from `Local State`, and the
    // OS keystore key was resolved once for both profiles, not once each.
    for (result, name, email, dir) in [
        (personal, "Personal", ALICE, "Default"),
        (work, "Work", BOB, "Profile 1"),
    ] {
        assert_eq!(result["profileName"], name, "{doc}");
        assert_eq!(result["email"], email, "{doc}");
        assert_eq!(result["profile"], dir, "{doc}");
    }
    assert_eq!(
        doc["keystoreUnlocks"],
        json!(1),
        "the keystore must be unlocked once per run, not per profile: {doc}"
    );

    // Mint half: each pair minted, into its own token account, org-distinct.
    for (result, token_account) in [
        (personal, "claude-personal-token"),
        (work, "claude-work-token"),
    ] {
        assert_eq!(result["mint"]["status"], "minted", "{doc}");
        assert_eq!(result["mint"]["account"], token_account);
        assert!(
            result["mint"]["vaultObject"].is_string(),
            "token must be sealed: {doc}"
        );
    }
    assert_ne!(
        personal["mint"]["orgFingerprint"],
        work["mint"]["orgFingerprint"]
    );

    // Each token was issued to ITS profile's account (no cross-contamination):
    // alice's profile minted alice's token, bob's minted bob's.
    let report = mock.state.consent_report();
    let alice_token = env.stored_token("claude-personal-token").expect("alice token");
    let bob_token = env.stored_token("claude-work-token").expect("bob token");
    assert_ne!(alice_token, bob_token);
    assert_eq!(report.issued_sha256[ALICE], vec![sha256_hex(&alice_token)]);
    assert_eq!(report.issued_sha256[BOB], vec![sha256_hex(&bob_token)]);
    assert_eq!(report.approvals, 2, "{report:?}");

    // The imported BrowserSession accounts keep their own credential.
    assert!(env.stored_token("claude-personal").is_none());
    let registry = env.registry_text();
    for name in [
        "claude-personal",
        "claude-work",
        "claude-personal-token",
        "claude-work-token",
    ] {
        assert!(registry.contains(name), "{name} missing from {registry}");
    }

    // Both tokens are sealed in the vault with their own plaintext.
    let mut vault = ah_vault::Vault::open(env.creds_dir());
    vault.unlock(PASSPHRASE).unwrap();
    for (account, token) in [
        ("claude-personal-token", &alice_token),
        ("claude-work-token", &bob_token),
    ] {
        let sealed = vault
            .read_sealed_object(&ah_vault::object_id(account, "claude"))
            .unwrap()
            .unwrap_or_else(|| panic!("{account} not sealed"));
        let plain =
            String::from_utf8_lossy(&vault.open_sealed_object(&sealed).unwrap()).to_string();
        assert_eq!(extract_token(&plain).as_deref(), Some(token.as_str()));
    }

    // Nothing secret (cookies, tokens, org identifiers) on the output.
    for secret in [
        ALICE_COOKIE,
        BOB_COOKIE,
        alice_token.as_str(),
        bob_token.as_str(),
        "org-alice-0001",
        "org-bob-0002",
    ] {
        assert!(
            !text.contains(secret),
            "a secret leaked to the output: {secret}"
        );
    }
}

/// Two imported profiles that are the same subscription: the second token is
/// reported `duplicate-org` and not stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_mint_tokens_detects_two_profiles_of_the_same_organization() {
    let mock = Mock::start().await;
    mock.script(
        &[
            (ALICE, ALICE_COOKIE, "org-shared-0003"),
            (BOB, BOB_COOKIE, "org-shared-0003"),
        ],
        ConsentVariant::Normal,
    );
    let env = Env::new();
    let home = TempDir::new().unwrap();
    build_two_claude_profiles(home.path(), ALICE_COOKIE, BOB_COOKIE);

    let (output, doc) = import_and_mint(&env, &mock, home.path()).await;
    assert!(
        output.status.success(),
        "duplicates are reported, not failures: {}",
        all_output(&output)
    );
    let personal = result_for(&doc, "claude-personal");
    let work = result_for(&doc, "claude-work");
    assert_eq!(personal["mint"]["status"], "minted", "{doc}");
    assert_eq!(work["mint"]["status"], "duplicate-org", "{doc}");
    assert_eq!(work["mint"]["duplicateOf"], "claude-personal-token");
    assert_eq!(
        personal["mint"]["orgFingerprint"],
        work["mint"]["orgFingerprint"]
    );
    assert!(env.stored_token("claude-personal-token").is_some());
    assert!(
        env.stored_token("claude-work-token").is_none(),
        "the duplicate must not be stored"
    );
    assert!(!env.registry_text().contains("claude-work-token"));
}

/// One profile whose session the provider no longer accepts fails closed on its
/// own; the other profile still mints, and the exit status is non-zero.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_mint_tokens_reports_a_signed_out_profile_and_still_mints_the_rest() {
    let mock = Mock::start().await;
    // Bob's cookie is not accepted by the provider: his profile is signed out.
    mock.script(
        &[(ALICE, ALICE_COOKIE, "org-alice-0001")],
        ConsentVariant::Normal,
    );
    let env = Env::new();
    let home = TempDir::new().unwrap();
    build_two_claude_profiles(home.path(), ALICE_COOKIE, BOB_COOKIE);

    let (output, doc) = import_and_mint(&env, &mock, home.path()).await;
    assert!(!output.status.success(), "a failed mint must exit non-zero");
    let personal = result_for(&doc, "claude-personal");
    let work = result_for(&doc, "claude-work");
    assert_eq!(personal["mint"]["status"], "minted", "{doc}");
    assert_eq!(work["mint"]["status"], "failed", "{doc}");
    let detail = work["mint"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("not signed in") && detail.contains("--token-stdin"),
        "{detail}"
    );
    assert!(env.stored_token("claude-work-token").is_none());
    assert!(env.stored_token("claude-personal-token").is_some());
}

/// A chatgpt pair has no verified consent contract: reported `skipped`, with the
/// manual route, while the claude pair still mints.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_mint_tokens_skips_providers_without_a_consent_contract() {
    let mock = Mock::start().await;
    mock.script(
        &[(ALICE, ALICE_COOKIE, "org-alice-0001")],
        ConsentVariant::Normal,
    );
    let env = Env::new();
    let home = TempDir::new().unwrap();
    build_two_claude_profiles(home.path(), ALICE_COOKIE, BOB_COOKIE);
    // Profile 1 holds a chatgpt session instead of a claude one.
    chromium_cookies_plaintext(
        &chrome_dir(home.path()).join("Profile 1/Network/Cookies"),
        &[(
            ".chatgpt.com",
            "__Secure-next-auth.session-token",
            BOB_COOKIE,
        )],
    );

    let (output, doc) = import_and_mint(&env, &mock, home.path()).await;
    assert!(output.status.success(), "{}", all_output(&output));
    let results = doc["results"].as_array().unwrap();
    let chatgpt = results
        .iter()
        .find(|r| r["provider"] == "chatgpt" && r["status"] == "imported")
        .unwrap_or_else(|| panic!("no chatgpt import: {doc}"));
    assert_eq!(chatgpt["mint"]["status"], "skipped");
    assert!(
        chatgpt["mint"]["detail"]
            .as_str()
            .unwrap()
            .contains("ah credentials mint --provider codex")
    );
    let claude = results
        .iter()
        .find(|r| r["provider"] == "claude" && r["status"] == "imported")
        .unwrap();
    assert_eq!(claude["mint"]["status"], "minted");
}

/// `--mint-tokens` mints after a real import only: `--refresh` is refused up
/// front and `--dry-run` mints nothing (reports `would-mint`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_mint_tokens_refuses_refresh_and_dry_run_mints_nothing() {
    let mock = Mock::start().await;
    mock.script(
        &[(ALICE, ALICE_COOKIE, "org-alice-0001")],
        ConsentVariant::Normal,
    );
    let env = Env::new();
    let home = TempDir::new().unwrap();
    build_two_claude_profiles(home.path(), ALICE_COOKIE, BOB_COOKIE);

    let mut cmd = env.ah("");
    cmd.args([
        "credentials",
        "import",
        "--from-browser",
        "--refresh",
        "--mint-tokens",
    ]);
    let output = run(cmd).await;
    assert!(!output.status.success());
    assert!(
        all_output(&output).contains("--refresh"),
        "{}",
        all_output(&output)
    );

    let mut cmd = env.ah("");
    cmd.args([
        "credentials",
        "import",
        "--from-browser",
        "--all-profiles",
        "--mint-tokens",
        "--dry-run",
        "--json",
    ])
    .arg("--browser-home")
    .arg(home.path());
    let output = run(cmd).await;
    assert!(output.status.success(), "{}", all_output(&output));
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    for r in doc["results"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["status"] == "would-import")
    {
        assert_eq!(r["mint"]["status"], "would-mint", "{doc}");
    }
    assert_eq!(mock.state.consent_report().approvals, 0);
    assert!(
        !env.registry_text().contains("claude-personal"),
        "dry run wrote an account"
    );
}
