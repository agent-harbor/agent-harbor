// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of the Claude full-login mint, custody and launch
//! materialization (Cloud Sessions CLD-M1): `ah credentials mint --provider
//! claude --full-login --browser-profile <NAME>` and
//! `ah_credentials::claude_full_login::materialize`. Specs:
//! `specs/Credential-Minting-and-Sync.md` § "Full-Login Consent Mint and
//! Custody (CLD-M1)", `specs/CLI/credentials.md`; milestone
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org` CLD-M1.
//!
//! # What runs for real
//!
//! The real `ah` binary, a REAL Chromium (the Nix dev shell's `chromium`, or
//! `AH_TEST_CHROMIUM` / `PLAYWRIGHT_CHROMIUM_EXECUTABLE`) started headless on
//! a managed Agent Browser Profile and driven over a real DevTools WebSocket,
//! the real loopback listener receiving the browser's real redirect, the real
//! registry, the real `ah-vault`, the real held-login refresher with its lock
//! and journal, and real HTTP to the provider. Nothing is skipped when
//! Chromium is missing: a missing browser fails the test, as in the CM3 tests
//! (`credentials_mint_cdp.rs`).
//!
//! # Mocks, and why each is needed
//!
//! * The provider is the in-process hermetic mock `ah-cred-test-server`
//!   (`ah_cred_test_server::claude_oauth`): Claude's authorize/consent page,
//!   the authorization-code and rotating refresh-token endpoint, the profile
//!   and `GET /v1/code/sessions`. A live claude.ai account needs a real
//!   subscription and an operator's sign-in, and must never be contacted from
//!   CI; the mock enforces what the live hosts are documented to enforce
//!   (PKCE, the registered loopback redirect, single-use rotating refresh
//!   tokens with reuse detection, sessions only for a bearer whose grant
//!   holds `user:sessions:claude_code` and `user:profile`). It proves the
//!   driver, the grant, custody and materialization, not the live page,
//!   whose verification is an operator-observed step of CLD-M1.
//! * The signed-in state is the mock's script (`signed_in`), not a cookie in
//!   the profile: the consent driver never reads cookies, so how the provider
//!   knows the browser is signed in does not matter to it, and a script keeps
//!   the test independent of the profile's cookie encryption.
//! * The Claude Code CLI is not run: what it would do with the materialized
//!   directory (`claude --cloud`) is represented by the sessions request with
//!   the materialized access token, which is the request Claude Code's cloud
//!   client makes.
//! * In `expired_session_relogs_through_email_channel`, the email sign-in
//!   (re-login) runs the real CM5 driver (`drive_claude_email_login`)
//!   against the hermetic sign-in site `ah_cred_test_server::claude_login`,
//!   in the hermetic `FormBrowser` rather than the production headed window
//!   (which needs the Electron automation host and a display; its launch is
//!   covered by `claude_email_login_m23.rs`'s real-Chromium test). The mail
//!   reaches the driver through `OutboxChannel`, which hands over the mock's
//!   outbox: the real login-mailbox and IMAP channels, with DKIM, are
//!   covered by `claude_email_login_m23.rs`, and repeating that stack here
//!   would test it twice. Because the sign-in browser and the consent
//!   Chromium cannot share a cookie jar, the full-login mock decides who is
//!   signed in from the sign-in mock's sessions
//!   (`set_claude_oauth_signed_in_when`), as claude.ai's own session would.
//!   The consent mints and the custody steps run in the real Chromium and
//!   the real store, through the CLI's own `ProfileReloginDriver`.
//! * `--no-sandbox` and friends (`AH_MINT_BROWSER_ARGS`): the Nix/CI sandbox
//!   cannot run Chromium's own sandbox.
//! * `AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY=1` makes the CLI's provider clients
//!   refuse every host name but loopback, so a forgotten override can never
//!   reach Anthropic.
//!
//! Every identity and token is invented; the tests assert that no issued
//! token reaches stdout or stderr.
//!
//! # Platform
//!
//! Linux only, like the other real-browser tests: the Nix dev shell
//! provisions a launchable Chromium there and deliberately not on macOS.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_cli::credentials::cdp_consent::CdpMintSettings;
use ah_cli::credentials::full_login::{EmailSignIn, ProfileReloginDriver};
use ah_cred_test_server::claude_login::{ClaudeLoginConfig, SignInMail, serve_claude_login};
use ah_cred_test_server::claude_oauth::{
    ClaudeOauthAccount, ClaudeOauthScript, PREFIX, SETUP_TOKEN_SCOPES,
};
use ah_cred_test_server::{AppState, ServerConfig, serve};
use ah_credentials::claude_email_login::{
    ClaudeLoginError, ClaudeLoginOptions, ClaudeLoginReport, ClaudeSignInSite,
    drive_claude_email_login,
};
use ah_credentials::claude_full_login::{
    self, DEFAULT_LAUNCH_MARGIN, FullLoginEndpoints, FullLoginRequest, REFRESH_TOKEN_PLACEHOLDER,
};
use ah_credentials::claude_full_relogin::materialize_or_relogin;
use ah_credentials::forwarding_setup::browser::FormBrowser;
use ah_credentials::forwarding_setup::{SetupCancel, SilentPrompter};
use ah_credentials::login_mail_channel::{LoginMailChannelError, PendingLogin};
use ah_credentials::{AgentSoftware, CredentialsConfig, LoginMailChannel, ResolvedLink};
use ah_process_output::ReliableOutput;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const PASSPHRASE: &str = "correct horse battery staple";
const PROFILE: &str = "alice-claude";
const ACCOUNT: &str = "cloud-alice";
/// Chromium flags the Nix/CI sandbox needs (`AH_MINT_BROWSER_ARGS`).
const BROWSER_ARGS: &str = "--no-sandbox --disable-gpu --disable-dev-shm-usage --no-zygote";

fn alice() -> ClaudeOauthAccount {
    ClaudeOauthAccount {
        account_uuid: "00000000-0000-4000-8000-00000000a11c".into(),
        email: "alice@example.test".into(),
        organization_uuid: "00000000-0000-4000-8000-0000000a0a11".into(),
        organization_type: "claude_max".into(),
        rate_limit_tier: "default_claude_max_20x".into(),
    }
}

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

fn headless() -> Vec<&'static str> {
    if std::env::var_os("AH_TEST_HEADED").is_some() {
        Vec::new()
    } else {
        vec!["--headless"]
    }
}

struct Mock {
    state: AppState,
    base: String,
    _server: tokio::task::JoinHandle<()>,
}

impl Mock {
    async fn start(script: ClaudeOauthScript) -> Self {
        let state = AppState::new(ServerConfig::default());
        state.set_claude_oauth_script(script);
        let (addr, server) = serve("127.0.0.1:0".parse().unwrap(), state.clone())
            .await
            .expect("start the mock provider");
        Self {
            state,
            base: format!("http://127.0.0.1:{}{PREFIX}", addr.port()),
            _server: server,
        }
    }

    fn authorize_url(&self) -> String {
        format!("{}/cai/oauth/authorize", self.base)
    }

    /// The mock's second origin: the same server under the host name
    /// `localhost`, which the browser treats as another origin than
    /// `127.0.0.1` (the stand-in for the claude.com -> claude.ai hop).
    fn second_origin(&self) -> String {
        let port = url::Url::parse(&self.base).unwrap().port().unwrap();
        format!("http://localhost:{port}")
    }

    fn token_url(&self) -> String {
        format!("{}/v1/oauth/token", self.base)
    }

    fn profile_url(&self) -> String {
        format!("{}/api/oauth/profile", self.base)
    }

    fn endpoints(&self) -> FullLoginEndpoints {
        FullLoginEndpoints::with_overrides(
            Some(&self.authorize_url()),
            Some(&self.token_url()),
            Some(&self.profile_url()),
        )
        .unwrap()
    }

    async fn sessions_status(&self, bearer: &str) -> u16 {
        reqwest::Client::new()
            .get(format!("{}/v1/code/sessions", self.base))
            .bearer_auth(bearer)
            .send()
            .await
            .expect("sessions request")
            .status()
            .as_u16()
    }
}

struct Env {
    decoy: TempDir,
    ah_home: TempDir,
    profiles: TempDir,
}

impl Env {
    fn new() -> Self {
        let env = Self {
            decoy: TempDir::new().unwrap(),
            ah_home: TempDir::new().unwrap(),
            profiles: TempDir::new().unwrap(),
        };
        std::fs::create_dir_all(env.creds_dir()).unwrap();
        let mut vault = ah_vault::Vault::open(env.creds_dir());
        vault
            .create_first_device(PASSPHRASE, "full-login-test-device")
            .expect("create vault");
        // A managed Agent Browser Profile (its own browser directory).
        std::fs::create_dir_all(
            env.profiles.path().join(PROFILE).join("browsers/chromium/Default"),
        )
        .unwrap();
        agent_browser_profiles::ProfileMetadata {
            schema_version: agent_browser_profiles::CURRENT_SCHEMA_VERSION,
            profile_name: PROFILE.to_string(),
            ..agent_browser_profiles::ProfileMetadata::default()
        }
        .write_to(env.profiles.path().join(PROFILE).join("metadata.json"))
        .unwrap();
        env
    }

    fn creds_dir(&self) -> PathBuf {
        self.ah_home.path().join("credentials")
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(self.ah_home.path().to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    /// `ah credentials mint --full-login` on decoy HOME/AH_HOME/profiles; stdin
    /// is null, so a flow that still needed an operator would fail.
    fn mint(&self, mock: &Mock, extra: &[&str]) -> Command {
        self.mint_with_browser(mock, &chromium(), ACCOUNT, extra)
    }

    /// [`Self::mint`] into `account` with the browser executable `browser`.
    /// The driver clicks Authorize (`AH_CLAUDE_CONSENT_BY=click`): the
    /// simulated provider has no attestation.
    fn mint_with_browser(
        &self,
        mock: &Mock,
        browser: &Path,
        account: &str,
        extra: &[&str],
    ) -> Command {
        let mut cmd = self.mint_command(mock, browser, account, extra);
        cmd.env("AH_CLAUDE_CONSENT_BY", "click").args(headless());
        cmd
    }

    /// The mint command without an approver choice or `--headless`.
    fn mint_command(&self, mock: &Mock, browser: &Path, account: &str, extra: &[&str]) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.env("HOME", self.decoy.path())
            .env("XDG_CONFIG_HOME", self.decoy.path().join(".config"))
            .env("XDG_DATA_HOME", self.decoy.path().join(".local/share"))
            .env("AH_HOME", self.ah_home.path())
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles.path())
            .env("AH_MINT_BROWSER_ARGS", BROWSER_ARGS)
            .env("AH_VAULT_PASSPHRASE", PASSPHRASE)
            .env("AH_CLAUDE_OAUTH_AUTHORIZE_URL", mock.authorize_url())
            .env("AH_CLAUDE_OAUTH_TOKEN_URL", mock.token_url())
            .env("AH_CLAUDE_OAUTH_PROFILE_URL", mock.profile_url())
            .env("AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY", "1")
            .env_remove("AH_PERSONAL_BROWSER_HOME")
            .env_remove("AH_MINT_CONSENT_URL")
            .stdin(Stdio::null())
            .args([
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--full-login",
            ])
            .args(["--account", account, "--browser-profile", PROFILE])
            .arg("--browser-bin")
            .arg(browser)
            .args(extra);
        cmd
    }

    /// `ah credentials [--json] materialize <ACCOUNT> --claude-config-dir
    /// <dir>` on the same decoy environment as [`Self::mint`].
    fn materialize(&self, mock: &Mock, dir: &Path, json: bool) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.env("HOME", self.decoy.path())
            .env("XDG_CONFIG_HOME", self.decoy.path().join(".config"))
            .env("XDG_DATA_HOME", self.decoy.path().join(".local/share"))
            .env("AH_HOME", self.ah_home.path())
            .env("AGENT_BROWSER_PROFILES_DIR", self.profiles.path())
            .env("AH_CLAUDE_OAUTH_AUTHORIZE_URL", mock.authorize_url())
            .env("AH_CLAUDE_OAUTH_TOKEN_URL", mock.token_url())
            .env("AH_CLAUDE_OAUTH_PROFILE_URL", mock.profile_url())
            .env("AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY", "1")
            .stdin(Stdio::null())
            .arg("credentials")
            .args(json.then_some("--json"))
            .args(["materialize", ACCOUNT, "--claude-config-dir"])
            .arg(dir);
        cmd
    }

    /// `ah cloud --json <args>` on the same decoy environment, with the
    /// cloud-session API at the mock (`AH_CLAUDE_CLOUD_BASE_URL`) and no
    /// ambient Claude login.
    fn cloud(&self, mock: &Mock, args: &[&str]) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.env("HOME", self.decoy.path())
            .env("XDG_CONFIG_HOME", self.decoy.path().join(".config"))
            .env("XDG_DATA_HOME", self.decoy.path().join(".local/share"))
            .env("XDG_STATE_HOME", self.decoy.path().join(".local/state"))
            .env("AH_HOME", self.ah_home.path())
            .env("AH_LOG_FILE", self.decoy.path().join("ah.log"))
            .env("AH_CLAUDE_CLOUD_BASE_URL", &mock.base)
            .env("AH_CLAUDE_OAUTH_AUTHORIZE_URL", mock.authorize_url())
            .env("AH_CLAUDE_OAUTH_TOKEN_URL", mock.token_url())
            .env("AH_CLAUDE_OAUTH_PROFILE_URL", mock.profile_url())
            .env("AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY", "1")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("AH_INSTANCE_NAME")
            .env_remove("AH_USER_CONFIG_LOCATION")
            .stdin(Stdio::null())
            .args(["cloud", "--json"])
            .args(args);
        cmd
    }

    fn key_file(&self) -> PathBuf {
        self.creds_dir().join("keys").join(ACCOUNT).join("claude.json")
    }

    fn stored(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.key_file()).expect("the key file")).unwrap()
    }

    fn this_device(&self) -> String {
        let doc: Value = serde_json::from_slice(
            &std::fs::read(self.creds_dir().join("vault/this-device.json")).unwrap(),
        )
        .unwrap();
        doc["id"].as_str().unwrap().to_string()
    }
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

async fn run(mut cmd: Command) -> Output {
    tokio::task::spawn_blocking(move || cmd.reliable_output().expect("run ah"))
        .await
        .unwrap()
}

fn oauth_str(payload: &Value, field: &str) -> String {
    payload["claudeAiOauth"][field].as_str().expect(field).to_string()
}

/// Every file under `dir`, as text (lossy), for leak checks.
fn tree_text(dir: &Path) -> String {
    let mut text = String::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in std::fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
    text
}

/// The ids of every object of the vault under `creds_dir`, and their
/// opened plaintexts concatenated (lossy), for leak checks of sealed data.
fn vault_plaintext(creds_dir: &Path) -> (Vec<String>, String) {
    let mut vault = ah_vault::Vault::open(creds_dir);
    vault.unlock(PASSPHRASE).expect("unlock the vault");
    let mut ids = Vec::new();
    let mut text = String::new();
    let objects = creds_dir.join("vault").join(ah_vault::paths::OBJECTS_DIR);
    for entry in std::fs::read_dir(&objects).expect("the vault's objects").flatten() {
        let path = entry.path();
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json"))
        else {
            continue;
        };
        let opened = vault.open_object(id).unwrap_or_else(|e| panic!("open {id}: {e}"));
        text.push_str(&String::from_utf8_lossy(&opened));
        ids.push(id.to_string());
    }
    (ids, text)
}

/// CLD-M1's persisted verification: a vault-held full login, minted through
/// the real browser with no operator step, materialized into a per-account
/// `CLAUDE_CONFIG_DIR`, lists sessions with HTTP 200. Along the way: the
/// materialized file never holds the real refresh token; an expired access
/// token is refreshed under the held lock before materializing (the held copy
/// rotated, no journal left); a setup-token-shaped grant gets 403.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn full_login_from_vault_runs_cloud_api() {
    // Access tokens live 3 seconds at first, so the minted one expires.
    let mock = Mock::start(ClaudeOauthScript {
        signed_in: Some(alice()),
        access_ttl_secs: 3,
        ..ClaudeOauthScript::default()
    })
    .await;
    let env = Env::new();

    let output = run(env.mint(&mock, &[])).await;
    let text = all_output(&output);
    assert!(output.status.success(), "mint failed: {text}");
    // Review finding 1 of PR 713: the consent browser spoke DevTools over a
    // pipe and opened no TCP port (Chromium writes DevToolsActivePort only
    // for a port).
    #[cfg(unix)]
    assert!(
        !tree_has_file(&env.profiles.path().join(PROFILE), "DevToolsActivePort"),
        "the consent browser opened a DevTools port"
    );

    let report = mock.state.claude_oauth_report();
    assert_eq!(report.consent_pages, 1, "{report:?}");
    assert_eq!(report.codes_issued, 1, "{report:?}");
    assert_eq!(report.code_exchanges, 1, "{report:?}");
    assert_eq!(report.profile_ok, 1, "{report:?}");
    assert_eq!(report.invalid_authorize_requests, 0, "{report:?}");

    // Held on this vault device, as a rotating token, linked to its profile.
    let config = env.config();
    let registry = ah_credentials::storage::load_registry(&config).await.unwrap();
    let account = registry
        .find_account_by_name_and_agent(ACCOUNT, &AgentSoftware::Claude)
        .cloned()
        .expect("the account is registered");
    assert_eq!(account.holder.as_ref().unwrap().device, env.this_device());
    assert_eq!(
        account.credential_kind,
        Some(ah_credentials::CredentialKind::RotatingToken)
    );
    assert_eq!(account.browser_profile.as_deref(), Some(PROFILE));

    // The stored login is the one the provider issued, in Claude Code's shape.
    let minted = env.stored();
    let minted_refresh = oauth_str(&minted, "refreshToken");
    let minted_access = oauth_str(&minted, "accessToken");
    assert_eq!(
        report.refresh_tokens_issued_sha256,
        vec![sha256_hex(&minted_refresh)]
    );
    assert_eq!(minted["claudeAiOauth"]["subscriptionType"], "max");
    assert_eq!(
        minted["claudeAiOauth"]["rateLimitTier"],
        "default_claude_max_20x"
    );
    let scopes: Vec<&str> = minted["claudeAiOauth"]["scopes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert!(scopes.contains(&"user:sessions:claude_code") && scopes.contains(&"user:profile"));
    assert!(
        !text.contains(&minted_refresh) && !text.contains(&minted_access),
        "a token leaked"
    );
    assert!(
        !text.contains(&alice().account_uuid),
        "the account uuid leaked"
    );
    // The vault keeps no copy of the refresh token: the login is held here.
    assert!(
        !tree_text(&env.creds_dir().join("vault")).contains(&minted_refresh),
        "the vault must not hold the plaintext refresh token"
    );
    // The vault is encrypted, so the check above alone cannot see a sealed
    // copy: open every object and look inside. The account's object must
    // have been written by the mint (it is the vault record of custody).
    let (object_ids, sealed_text) = vault_plaintext(&env.creds_dir());
    assert!(
        object_ids.contains(&ah_vault::object_id(ACCOUNT, "claude")),
        "the mint records the held login in the vault: {object_ids:?}; {text}"
    );
    assert!(
        !sealed_text.contains(&minted_refresh) && !sealed_text.contains(&minted_access),
        "no vault object may seal a token of the held login"
    );

    // Let the minted access token expire: the provider now refuses it.
    let expires_ms = minted["claudeAiOauth"]["expiresAt"].as_i64().unwrap();
    while chrono::Utc::now().timestamp_millis() <= expires_ms + 200 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(mock.sessions_status(&minted_access).await, 401);

    // The next tokens live for hours. Materialize into the account's own
    // CLAUDE_CONFIG_DIR: the expired token is refreshed first, under the lock.
    mock.state.set_claude_oauth_script(ClaudeOauthScript {
        signed_in: Some(alice()),
        ..ClaudeOauthScript::default()
    });
    let endpoints = FullLoginEndpoints::with_overrides(
        Some(&mock.authorize_url()),
        Some(&mock.token_url()),
        Some(&mock.profile_url()),
    )
    .unwrap()
    .refresh_endpoints(None)
    .unwrap();
    let config_dir = env.decoy.path().join("claude-config").join(ACCOUNT);
    let materialized = claude_full_login::materialize(
        &config,
        &account,
        &config_dir,
        DEFAULT_LAUNCH_MARGIN,
        &endpoints,
    )
    .await
    .expect("materialize");
    assert!(
        materialized.refreshed,
        "the expired access token is refreshed first"
    );
    assert_eq!(
        materialized.credentials_file,
        config_dir.join(".credentials.json")
    );

    // The held copy rotated, and no journal is left behind.
    let held = env.stored();
    let held_refresh = oauth_str(&held, "refreshToken");
    let held_access = oauth_str(&held, "accessToken");
    assert_ne!(held_refresh, minted_refresh);
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.refreshes, 1, "{report:?}");
    assert_eq!(report.reuse_detected, 0, "{report:?}");
    assert_eq!(
        report.refresh_tokens_issued_sha256.last(),
        Some(&sha256_hex(&held_refresh))
    );
    let journal = ah_credentials::held::journal_path(&config, &account).unwrap();
    assert!(
        !journal.exists(),
        "the refresh journal is removed on commit"
    );
    let entry = ah_credentials::storage::load_registry(&config)
        .await
        .unwrap()
        .find_account_by_name_and_agent(ACCOUNT, &AgentSoftware::Claude)
        .cloned()
        .unwrap();
    assert!(entry.holder.unwrap().last_refresh.is_some());

    // The materialized login: the current access token, the placeholder,
    // never a real refresh token; private file and directory.
    let file_text = std::fs::read_to_string(&materialized.credentials_file).unwrap();
    let file: Value = serde_json::from_str(&file_text).unwrap();
    assert_eq!(oauth_str(&file, "accessToken"), held_access);
    assert_eq!(oauth_str(&file, "refreshToken"), REFRESH_TOKEN_PLACEHOLDER);
    assert_eq!(
        file["claudeAiOauth"]["expiresAt"],
        held["claudeAiOauth"]["expiresAt"]
    );
    assert_eq!(file["claudeAiOauth"]["subscriptionType"], "max");
    assert!(!file_text.contains(&minted_refresh) && !file_text.contains(&held_refresh));
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&materialized.credentials_file), 0o600);
        assert_eq!(mode(&config_dir), 0o700);
    }
    let state: Value =
        serde_json::from_slice(&std::fs::read(config_dir.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(state["hasCompletedOnboarding"], true);
    for name in [
        "ANTHROPIC_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    ] {
        assert!(materialized.env_removals().contains(&name), "{name}");
    }

    // The cloud API with the materialized access token: HTTP 200.
    assert_eq!(
        mock.sessions_status(&oauth_str(&file, "accessToken")).await,
        200
    );

    // A second launch within the margin materializes without a refresh.
    let again = claude_full_login::materialize(
        &config,
        &account,
        &config_dir,
        DEFAULT_LAUNCH_MARGIN,
        &endpoints,
    )
    .await
    .unwrap();
    assert!(!again.refreshed);
    assert_eq!(mock.state.claude_oauth_report().refreshes, 1);

    // What a setup token can do: inference only, so the cloud API refuses it.
    let setup_token = mock.state.issue_claude_bare_access_token(alice(), SETUP_TOKEN_SCOPES);
    assert_eq!(mock.sessions_status(&setup_token).await, 403);
    assert_eq!(
        mock.sessions_status("sk-ant-oat01-unknown-token").await,
        401
    );
}

/// Fail closed through the real browser: a signed-out profile is
/// `NotSignedIn`, a refused grant `ConsentRefused`, and a profile signed in to
/// another account than `--expect-account-fingerprint` names `WrongAccount`;
/// none stores anything or prints a token.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn full_login_mint_fails_closed_without_storing_anything() {
    let other = ClaudeOauthAccount {
        account_uuid: "00000000-0000-4000-8000-000000000b0b".into(),
        ..alice()
    };
    let other_fp = claude_full_login::account_fingerprint(&other.account_uuid);
    let cases: [(&str, ClaudeOauthScript, Vec<String>, &str); 3] = [
        (
            "signed-out",
            ClaudeOauthScript::default(),
            Vec::new(),
            "[not-signed-in]",
        ),
        (
            "refused",
            ClaudeOauthScript {
                signed_in: Some(alice()),
                refuse: true,
                ..ClaudeOauthScript::default()
            },
            Vec::new(),
            "[consent-refused]",
        ),
        (
            "wrong-account",
            ClaudeOauthScript {
                signed_in: Some(alice()),
                ..ClaudeOauthScript::default()
            },
            vec![
                "--expect-account-fingerprint".into(),
                other_fp[..16].to_string(),
            ],
            "[wrong-account]",
        ),
    ];
    for (case, script, extra, expected) in cases {
        let mock = Mock::start(script).await;
        let env = Env::new();
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let output = run(env.mint(&mock, &extra)).await;
        let text = all_output(&output);
        assert!(
            !output.status.success(),
            "{case}: the mint must fail: {text}"
        );
        assert!(
            text.contains(expected),
            "{case}: expected {expected}: {text}"
        );
        assert!(!env.key_file().exists(), "{case}: nothing may be stored");
        // The output is not printed: it is what may hold the token.
        assert!(
            !text.contains("sk-ant-"),
            "{case}: a token leaked into the output"
        );
        assert!(
            !env.profiles.path().join(PROFILE).join(".ah-browser.lock").exists(),
            "{case}: the profile lock is released"
        );
    }
}

/// CLD-M6: claude.ai's Authorize requires an hCaptcha attestation that
/// automation does not get (seen live on 2026-12-10), so by default the mint
/// hands the recognised consent page to a person and waits for their click,
/// never clicking itself. The test plays the person: once the page is shown
/// and the driver has had time to click (it must not), it approves the shown
/// page through the simulated provider and follows the redirect to the
/// callback, as the browser would. `--headless` is refused with a person
/// before any browser starts; this test's window is made invisible through
/// the browser's own flags instead (`AH_MINT_BROWSER_ARGS`), since no person
/// looks at it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn full_login_consent_is_handed_to_a_person() {
    let mock = Mock::start(ClaudeOauthScript {
        signed_in: Some(alice()),
        ..ClaudeOauthScript::default()
    })
    .await;
    let env = Env::new();

    let mut refused = env.mint_command(&mock, &chromium(), ACCOUNT, &["--headless"]);
    refused.env("AH_CLAUDE_CONSENT_BY", "person");
    let output = run(refused).await;
    let text = all_output(&output);
    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("cannot be combined with --consent-by person"),
        "{text}"
    );
    assert_eq!(mock.state.claude_oauth_report().consent_pages, 0);

    let mut cmd = env.mint_command(
        &mock,
        &chromium(),
        ACCOUNT,
        &["--consent-wait-minutes", "2"],
    );
    cmd.env("AH_CLAUDE_CONSENT_BY", "person");
    if std::env::var_os("AH_TEST_HEADED").is_none() {
        cmd.env(
            "AH_MINT_BROWSER_ARGS",
            format!("{BROWSER_ARGS} --headless=new"),
        );
    }
    let mint = tokio::spawn(run(cmd));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while mock.state.claude_oauth_report().consent_pages == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the consent page was never shown"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    // The driver had every chance to click; it must leave the click to the
    // person.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(
        mock.state.claude_oauth_report().codes_issued,
        0,
        "the driver clicked"
    );
    let callback = mock
        .state
        .approve_claude_oauth_shown_consent()
        .expect("the shown consent page is approved");
    let answer = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(&callback)
        .send()
        .await
        .expect("the callback answers");
    assert!(answer.status().is_success(), "{}", answer.status());

    let output = mint.await.unwrap();
    let text = all_output(&output);
    assert!(output.status.success(), "mint failed: {text}");
    assert!(
        text.contains("ACTION NEEDED") && text.contains("click Authorize"),
        "the person is told what to do: {text}"
    );
    assert!(
        text.contains(PROFILE),
        "the window is named by its profile: {text}"
    );
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.codes_issued, 1, "{report:?}");
    assert_eq!(report.code_exchanges, 1, "{report:?}");
    assert!(env.key_file().exists(), "the login is held");
    assert!(!text.contains("sk-ant-"), "a token leaked: {text}");
}

/// CLD-M6: live, an imported claude.ai session always lands on
/// `/login?reauth=1` after the authorize hop. With a person approving
/// (`--consent-by person`), the mint hands that sign-in page to the person
/// in the same window too, and waits for the window to reach consent instead
/// of stopping at `reauth-required`; then it hands over the consent. The test
/// plays the person twice: it "signs in" (the simulated provider stops asking
/// for a reauth, and its login page returns to `returnTo` as claude.ai does),
/// then approves the shown consent. The driver clicks neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn full_login_sign_in_is_handed_to_a_person() {
    let mock = Mock::start(ClaudeOauthScript::default()).await;
    let script = |reauth| ClaudeOauthScript {
        signed_in: Some(alice()),
        redirect_to_origin: Some(mock.second_origin()),
        reauth,
        ..ClaudeOauthScript::default()
    };
    mock.state.set_claude_oauth_script(script(true));
    let env = Env::new();
    let mut cmd = env.mint_command(
        &mock,
        &chromium(),
        ACCOUNT,
        &["--consent-wait-minutes", "2"],
    );
    cmd.env("AH_CLAUDE_CONSENT_BY", "person")
        .env("AH_CLAUDE_AI_ORIGIN", mock.second_origin());
    if std::env::var_os("AH_TEST_HEADED").is_none() {
        cmd.env(
            "AH_MINT_BROWSER_ARGS",
            format!("{BROWSER_ARGS} --headless=new"),
        );
    }
    let mint = tokio::spawn(run(cmd));

    let wait_for = |what: &'static str, done: Box<dyn Fn() -> bool + Send>| async move {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    let state = mock.state.clone();
    wait_for(
        "the reauth page",
        Box::new(move || state.claude_oauth_report().reauth_pages >= 1),
    )
    .await;
    // The mint waits on the sign-in page rather than ending.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(!mint.is_finished(), "the mint stopped at the sign-in page");
    assert_eq!(mock.state.claude_oauth_report().consent_pages, 0);

    // The person signs in; the window returns to the consent page.
    mock.state.set_claude_oauth_script(script(false));
    let state = mock.state.clone();
    wait_for(
        "the consent page after the sign-in",
        Box::new(move || state.claude_oauth_report().consent_pages >= 1),
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(
        mock.state.claude_oauth_report().codes_issued,
        0,
        "the driver clicked"
    );
    let callback = mock
        .state
        .approve_claude_oauth_shown_consent()
        .expect("the shown consent page is approved");
    let answer = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(&callback)
        .send()
        .await
        .expect("the callback answers");
    assert!(answer.status().is_success(), "{}", answer.status());

    let output = mint.await.unwrap();
    let text = all_output(&output);
    assert!(output.status.success(), "mint failed: {text}");
    assert!(text.contains("sign in as the account you mean"), "{text}");
    assert!(text.contains("click Authorize"), "{text}");
    assert!(
        !text.contains("reauth=1") && !text.contains("returnTo"),
        "{text}"
    );
    assert_eq!(mock.state.claude_oauth_report().code_exchanges, 1);
    assert!(env.key_file().exists(), "the login is held");
}

/// CLD-M6: `claude.com/cai/oauth/authorize` answers `307` to
/// `claude.ai/oauth/authorize` (measured 2026-12-10), so the consent page is
/// served from the second origin Claude Code 2.1.322 names
/// (`CLAUDE_AI_ORIGIN`). The real browser follows the mock's real cross-origin
/// `307` (127.0.0.1 -> localhost), and the mint recognises and approves the
/// consent page there.
///
/// Negative control: the same hop without the second origin configured is
/// the live failure of 0.6.22 ("the page moved to ... [not-signed-in]") and
/// stores nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn consent_follows_the_claude_com_redirect_to_claude_ai() {
    let mock = Mock::start(ClaudeOauthScript {
        signed_in: Some(alice()),
        ..ClaudeOauthScript::default()
    })
    .await;
    let mut script = ClaudeOauthScript {
        signed_in: Some(alice()),
        ..ClaudeOauthScript::default()
    };
    script.redirect_to_origin = Some(mock.second_origin());
    mock.state.set_claude_oauth_script(script);
    let env = Env::new();

    // Without the second origin, the hop is refused as before the fix.
    let mut refused = env.mint(&mock, &[]);
    refused.env_remove("AH_CLAUDE_AI_ORIGIN");
    let output = run(refused).await;
    let text = all_output(&output);
    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("[not-signed-in]") && text.contains(&mock.second_origin()),
        "{text}"
    );
    assert!(!env.key_file().exists(), "nothing may be stored");
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.origin_redirects, 1, "{report:?}");
    assert_eq!(report.codes_issued, 0, "{report:?}");

    let mut cmd = env.mint(&mock, &[]);
    cmd.env("AH_CLAUDE_AI_ORIGIN", mock.second_origin());
    let output = run(cmd).await;
    let text = all_output(&output);
    assert!(output.status.success(), "mint failed: {text}");
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.origin_redirects, 2, "{report:?}");
    assert_eq!(report.consent_pages, 2, "{report:?}");
    assert_eq!(report.codes_issued, 1, "{report:?}");
    assert_eq!(report.code_exchanges, 1, "{report:?}");
    assert_eq!(report.invalid_authorize_requests, 0, "{report:?}");
    let minted = env.stored();
    assert_eq!(
        report.refresh_tokens_issued_sha256,
        vec![sha256_hex(&oauth_str(&minted, "refreshToken"))]
    );
    assert!(!text.contains("sk-ant-"), "a token leaked: {text}");
}

/// CLD-M6: after the hop, claude.ai may send the browser to its sign-in page
/// (`/login?reauth=1&from=logout&returnTo=/oauth/authorize...`, seen live on
/// 2026-12-10), even when the mock's browser is signed in. That page offers
/// "Continue with email" among other routes, but it is never the consent
/// page: the mint stops with `reauth-required` (the re-login forces the
/// email sign-in), issues no code and stores nothing, and the detail carries
/// no part of the page's query (it holds the PKCE state).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn claude_ai_login_page_after_redirect_is_not_signed_in() {
    let mock = Mock::start(ClaudeOauthScript::default()).await;
    mock.state.set_claude_oauth_script(ClaudeOauthScript {
        signed_in: Some(alice()),
        redirect_to_origin: Some(mock.second_origin()),
        reauth: true,
        ..ClaudeOauthScript::default()
    });
    let env = Env::new();
    let mut cmd = env.mint(&mock, &[]);
    cmd.env("AH_CLAUDE_AI_ORIGIN", mock.second_origin());
    let output = run(cmd).await;
    let text = all_output(&output);
    assert!(!output.status.success(), "the mint must fail: {text}");
    assert!(text.contains("[reauth-required]"), "{text}");
    assert!(text.contains("ah credentials relogin"), "{text}");
    assert!(
        !text.contains("reauth=1") && !text.contains("returnTo") && !text.contains("state="),
        "the page's query leaked: {text}"
    );
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.origin_redirects, 1, "{report:?}");
    assert_eq!(report.reauth_pages, 1, "{report:?}");
    assert_eq!(report.consent_pages, 0, "{report:?}");
    assert_eq!(report.codes_issued, 0, "{report:?}");
    assert!(!env.key_file().exists(), "nothing may be stored");
}

/// CLD-M6 (decision D1): every hub Claude account holds a setup token, and a
/// full login is never minted over one. The mint refuses such a target
/// before any browser starts, and names the remedy: the parallel label
/// `<label>-cloud` linked by `cloud.accounts.<label>-cloud.limits-account`.
/// The "browser" is a script that records each start, so a start would show.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn setup_token_target_refused_before_the_browser() {
    let mock = Mock::start(ClaudeOauthScript {
        signed_in: Some(alice()),
        ..ClaudeOauthScript::default()
    })
    .await;
    let env = Env::new();
    let config = env.config();
    let mut registry = ah_credentials::storage::load_registry(&config).await.unwrap();
    let mut hub = ah_credentials::Account::new(ACCOUNT.to_string(), AgentSoftware::Claude);
    hub.credential_kind = Some(ah_credentials::CredentialKind::LongLivedIssuedToken);
    registry.accounts.push(hub);
    ah_credentials::storage::save_registry(&config, &registry).await.unwrap();

    let marker = env.decoy.path().join("browser-started");
    let browser = env.decoy.path().join("recording-browser.sh");
    std::fs::write(
        &browser,
        format!(
            "#!/bin/sh\necho started >> '{}'\nexit 1\n",
            marker.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let output = run(env.mint_with_browser(&mock, &browser, ACCOUNT, &[])).await;
    let text = all_output(&output);
    assert!(!output.status.success(), "the mint must fail: {text}");
    assert!(text.contains("[setup-token-account]"), "{text}");
    assert!(
        text.contains(&format!("--account {ACCOUNT}-cloud"))
            && text.contains(&format!(
                "cloud.accounts.{ACCOUNT}-cloud.limits-account = \"claude:{ACCOUNT}\""
            )),
        "the remedy is named: {text}"
    );
    assert!(!marker.exists(), "no browser process may start");
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.consent_pages + report.sign_in_pages, 0, "{report:?}");
    // The setup-token account is untouched.
    let registry = ah_credentials::storage::load_registry(&config).await.unwrap();
    let hub = registry
        .find_account_by_name_and_agent(ACCOUNT, &AgentSoftware::Claude)
        .unwrap();
    assert_eq!(
        hub.credential_kind,
        Some(ah_credentials::CredentialKind::LongLivedIssuedToken)
    );
    assert!(hub.holder.is_none());

    // Positive control: the same recording browser, minting into the
    // parallel label, is started (so the assertion above can see a start).
    let cloud_label = format!("{ACCOUNT}-cloud");
    let output = run(env.mint_with_browser(&mock, &browser, &cloud_label, &[])).await;
    assert!(!output.status.success());
    assert!(
        marker.exists(),
        "the recording browser records a start: {}",
        all_output(&output)
    );
}

/// CLD-M6 (CLD-M3's open deliverable): `ah cloud preflight` materializes the
/// account's held full login into the account's own config dir before its
/// checks, under the held-login lock, refreshing an access token that expires
/// within the launch margin, and seeds the account's identity in
/// `.claude.json` from the profile endpoint. The `login` check then passes
/// with the materialized login (the mock's session list answers it), and the
/// preflight goes on to the `github` check, which the mock does not serve.
///
/// A watch pass (`ah cloud watch --once --account <label>`) materializes it
/// the same way before it reads the session list.
///
/// Negative control: before the mint, the same preflight finds no login in
/// the dir and fails `login`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel(env)]
async fn account_logins_materialize_the_held_login() {
    // Access tokens live 10 minutes: inside the 30-minute launch margin, so
    // the preflight's materialization must refresh first.
    let mock = Mock::start(ClaudeOauthScript {
        signed_in: Some(alice()),
        access_ttl_secs: 600,
        ..ClaudeOauthScript::default()
    })
    .await;
    let env = Env::new();
    let dir = env.decoy.path().join("cloud-accounts").join(ACCOUNT);
    std::fs::write(
        env.ah_home.path().join("config.toml"),
        format!(
            "[cloud.accounts.{ACCOUNT}]\nclaude-config-dir = \"{}\"\n",
            dir.display()
        ),
    )
    .unwrap();
    let preflight = [
        "preflight",
        "--account",
        ACCOUNT,
        "--repos",
        "https://github.com/example-org/demo-repo",
    ];

    let output = run(env.cloud(&mock, &preflight)).await;
    let text = all_output(&output);
    let answer: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("a JSON answer: {text}"));
    assert_eq!(answer["accounts"][0]["failed_check"], "login", "{text}");

    let output = run(env.mint(&mock, &[])).await;
    assert!(
        output.status.success(),
        "mint failed: {}",
        all_output(&output)
    );
    let minted = env.stored();
    let before = mock.state.claude_oauth_report();

    let output = run(env.cloud(&mock, &preflight)).await;
    let text = all_output(&output);
    assert_eq!(output.status.code(), Some(12), "{text}");
    let answer: Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("a JSON answer: {text}"));
    let account = &answer["accounts"][0];
    assert_eq!(account["checks"][0]["name"], "login", "{text}");
    assert_eq!(account["checks"][0]["status"], "passed", "{text}");
    assert_eq!(account["failed_check"], "github", "{text}");

    // Materialized under the held lock: refreshed once, the held copy
    // rotated, the dir holding the new access token and the placeholder.
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.refreshes, before.refreshes + 1, "{report:?}");
    assert_eq!(
        report.sessions.get(&200).copied().unwrap_or(0),
        1,
        "{report:?}"
    );
    let held = env.stored();
    assert_ne!(
        oauth_str(&held, "refreshToken"),
        oauth_str(&minted, "refreshToken")
    );
    let written: Value =
        serde_json::from_slice(&std::fs::read(dir.join(".credentials.json")).unwrap()).unwrap();
    assert_eq!(
        oauth_str(&written, "refreshToken"),
        REFRESH_TOKEN_PLACEHOLDER
    );
    assert_eq!(
        oauth_str(&written, "accessToken"),
        oauth_str(&held, "accessToken")
    );
    let state: Value =
        serde_json::from_slice(&std::fs::read(dir.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(
        state["oauthAccount"]["organizationUuid"],
        alice().organization_uuid
    );
    assert_eq!(state["oauthAccount"]["accountUuid"], alice().account_uuid);
    assert_eq!(state["hasCompletedOnboarding"], true);
    for token in [
        oauth_str(&held, "refreshToken"),
        oauth_str(&held, "accessToken"),
    ] {
        assert!(!text.contains(&token), "a token leaked: {text}");
    }

    // A watch pass over the held login (`--account`, no config dir)
    // materializes it again first: the access token is inside the margin
    // again, so it is refreshed once more, and the pass lists sessions with
    // the new token.
    let output = run(env.cloud(&mock, &["watch", "--once", "--account", ACCOUNT])).await;
    let text = all_output(&output);
    assert!(output.status.success(), "watch failed: {text}");
    let report = mock.state.claude_oauth_report();
    assert_eq!(report.refreshes, before.refreshes + 2, "{report:?}");
    assert_eq!(
        report.sessions.get(&200).copied().unwrap_or(0),
        2,
        "{report:?}"
    );
    let again = env.stored();
    let written: Value =
        serde_json::from_slice(&std::fs::read(dir.join(".credentials.json")).unwrap()).unwrap();
    assert_eq!(
        oauth_str(&written, "accessToken"),
        oauth_str(&again, "accessToken")
    );
    assert_ne!(
        oauth_str(&again, "accessToken"),
        oauth_str(&held, "accessToken")
    );
}

/// The sign-in mails the mock "sends", taken as the account's login channel
/// would deliver them (see the module header: the real channels are covered
/// by `claude_email_login_m23.rs`).
struct OutboxChannel {
    outbox: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<SignInMail>>,
    open: std::sync::Mutex<Option<uuid::Uuid>>,
}

#[async_trait::async_trait]
impl LoginMailChannel for OutboxChannel {
    async fn open(
        &self,
        profile: &str,
        ttl: Option<std::time::Duration>,
    ) -> Result<PendingLogin, LoginMailChannelError> {
        let nonce = uuid::Uuid::new_v4();
        *self.open.lock().unwrap() = Some(nonce);
        Ok(PendingLogin {
            nonce,
            profile: profile.to_string(),
            sender_domains: vec!["mail.anthropic.com".to_string()],
            expires_at: chrono::Utc::now()
                + chrono::Duration::from_std(ttl.unwrap_or(std::time::Duration::from_secs(60)))
                    .unwrap(),
        })
    }

    async fn take(&self, nonce: uuid::Uuid) -> Result<Option<ResolvedLink>, LoginMailChannelError> {
        if *self.open.lock().unwrap() != Some(nonce) {
            return Err(LoginMailChannelError::Gone {
                reason: "pending-login-gone".into(),
            });
        }
        let Ok(mail) = self.outbox.lock().await.try_recv() else {
            return Ok(None);
        };
        *self.open.lock().unwrap() = None;
        Ok(Some(ResolvedLink {
            nonce,
            url: mail.link.clone(),
            code: Some(mail.code.clone()),
            sender_domain: "mail.anthropic.com".to_string(),
        }))
    }

    async fn close(&self, nonce: uuid::Uuid) -> Result<bool, LoginMailChannelError> {
        let mut open = self.open.lock().unwrap();
        Ok(if *open == Some(nonce) {
            *open = None;
            true
        } else {
            false
        })
    }
}

/// The real CM5 email-login driver in the hermetic `FormBrowser` (see the
/// module header), as the CLI's `EmailSignIn`.
struct FormSignIn {
    channel: OutboxChannel,
    site: ClaudeSignInSite,
    options: ClaudeLoginOptions,
    runs: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

#[async_trait::async_trait]
impl EmailSignIn for FormSignIn {
    async fn sign_in(
        &mut self,
        force: bool,
    ) -> anyhow::Result<Result<ClaudeLoginReport, ClaudeLoginError>> {
        self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let browser = FormBrowser::with_cookies()?;
        let mut options = self.options.clone();
        options.force_sign_in |= force;
        Ok(drive_claude_email_login(
            &self.channel,
            &browser,
            &SilentPrompter,
            &SetupCancel::new(),
            &self.site,
            &options,
        )
        .await)
    }
}

/// CLD-M1's persisted verification `expired_session_relogs_through_email_channel`:
/// a held full login whose token family the provider revoked, in a managed
/// profile whose claude.ai session has expired, is re-logged in with no
/// operator step. `ah credentials materialize` without `--relogin` refuses
/// and opens nothing; the library re-login then mints in the real Chromium
/// (signed out), signs the profile in through the email channel with the real
/// CM5 driver, mints again (signed in), stores a re-authentication, and the
/// materialized login lists sessions with HTTP 200.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn expired_session_relogs_through_email_channel() {
    // This test sets process environment variables (below): it runs alone
    // among the env-sensitive tests and restores them when it ends.
    let _env = env_snapshot::EnvSnapshot::take();
    // The minted access token lives a minute, inside the default 30-minute
    // launch margin, so every launch must refresh it first and so meets the
    // revoked family; the re-login's tokens live hours (the script below).
    let mock = Mock::start(ClaudeOauthScript {
        signed_in: Some(alice()),
        access_ttl_secs: 60,
        ..ClaudeOauthScript::default()
    })
    .await;
    let env = Env::new();
    let output = run(env.mint(&mock, &[])).await;
    assert!(
        output.status.success(),
        "mint failed: {}",
        all_output(&output)
    );
    let first = env.stored();

    // The provider refuses the held refresh token from now on, and the
    // profile's claude.ai session is gone: the authorize page shows the
    // sign-in page until the sign-in mock holds a session.
    mock.state.revoke_claude_oauth_families();
    let login = serve_claude_login(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        ClaudeLoginConfig::default(),
    )
    .await
    .expect("the mock sign-in site");
    let sessions = login.session_probe();
    mock.state.set_claude_oauth_script(ClaudeOauthScript::default());
    mock.state.set_claude_oauth_signed_in_when(Some(std::sync::Arc::new(move || {
        (sessions() > 0).then(alice)
    })));

    // Without --relogin the launch refuses, names the fix and opens nothing.
    let config_dir = env.decoy.path().join("claude-config").join(ACCOUNT);
    let output = run(env.materialize(&mock, &config_dir, false)).await;
    let text = all_output(&output);
    assert!(!output.status.success(), "{text}");
    assert!(text.contains("ah credentials relogin"), "{text}");
    assert!(!config_dir.join(".credentials.json").exists());
    assert_eq!(mock.state.claude_oauth_report().sign_in_pages, 0);
    let config = env.config();
    let account = ah_credentials::storage::load_registry(&config)
        .await
        .unwrap()
        .find_account_by_name_and_agent(ACCOUNT, &AgentSoftware::Claude)
        .cloned()
        .unwrap();
    assert_eq!(account.status, ah_credentials::AccountStatus::Expired);

    // The re-login, in-process with the CLI's driver over the managed
    // profile, which it resolves through the environment (restored by the
    // snapshot taken above).
    std::env::set_var("AGENT_BROWSER_PROFILES_DIR", env.profiles.path());
    std::env::set_var("AH_MINT_BROWSER_ARGS", BROWSER_ARGS);
    let runs = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    let mut options = ClaudeLoginOptions::new(ACCOUNT, alice().email);
    options.window = Some(std::time::Duration::from_secs(60));
    options.poll_interval = std::time::Duration::from_millis(200);
    let sign_in = FormSignIn {
        channel: OutboxChannel {
            outbox: tokio::sync::Mutex::new(login.take_outbox()),
            open: std::sync::Mutex::new(None),
        },
        site: ClaudeSignInSite::hermetic(&login.base).unwrap(),
        options,
        runs: runs.clone(),
    };
    let cdp = CdpMintSettings {
        browser_bin: Some(chromium().display().to_string()),
        headless: std::env::var_os("AH_TEST_HEADED").is_none(),
        // The simulated provider has no attestation: the driver clicks.
        consent_by: ah_cli::credentials::cdp_consent::ConsentBy::Click,
        ..CdpMintSettings::default()
    };
    let mut driver = ProfileReloginDriver::with_sign_in(PROFILE.into(), cdp, Box::new(sign_in));
    let full = mock.endpoints();
    let mut request = FullLoginRequest::new(full.clone());
    request.callback_timeout = std::time::Duration::from_secs(60);
    let (materialized, report) = materialize_or_relogin(
        &config,
        &account,
        &config_dir,
        DEFAULT_LAUNCH_MARGIN,
        &full.refresh_endpoints(None).unwrap(),
        Some((&mut driver, &request)),
    )
    .await
    .expect("the re-login");
    let report = report.expect("a re-login ran");
    assert!(report.signed_in_by_email);
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);

    // The mail took the link path in the requesting browser, once.
    let stats = login.stats();
    assert_eq!(stats.mail_requests, 1, "{stats:?}");
    assert_eq!(stats.link_sign_ins, 1, "{stats:?}");
    // The first consent visit met the sign-in page, the second the consent.
    let oauth = mock.state.claude_oauth_report();
    assert_eq!(oauth.sign_in_pages, 1, "{oauth:?}");
    assert_eq!(oauth.consent_pages, 2, "{oauth:?}");
    assert_eq!(oauth.code_exchanges, 2, "{oauth:?}");

    // A new token family, held here again; no journal; status active.
    let held = env.stored();
    assert_ne!(
        oauth_str(&held, "refreshToken"),
        oauth_str(&first, "refreshToken")
    );
    let entry = ah_credentials::storage::load_registry(&config)
        .await
        .unwrap()
        .find_account_by_name_and_agent(ACCOUNT, &AgentSoftware::Claude)
        .cloned()
        .unwrap();
    assert_eq!(entry.status, ah_credentials::AccountStatus::Active);
    assert_eq!(entry.holder.as_ref().unwrap().device, env.this_device());
    assert!(entry.holder.unwrap().last_refresh_error.is_empty());
    assert!(!ah_credentials::held::journal_path(&config, &account).unwrap().exists());

    let file_text = std::fs::read_to_string(&materialized.credentials_file).unwrap();
    let file: Value = serde_json::from_str(&file_text).unwrap();
    assert_eq!(oauth_str(&file, "refreshToken"), REFRESH_TOKEN_PLACEHOLDER);
    assert!(!file_text.contains(&oauth_str(&held, "refreshToken")));
    assert_eq!(
        mock.sessions_status(&oauth_str(&file, "accessToken")).await,
        200
    );

    // The launch command now materializes without a browser.
    let output = run(env.materialize(&mock, &config_dir, true)).await;
    let text = all_output(&output);
    assert!(output.status.success(), "{text}");
    let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(answer["action"], "materialize");
    assert!(answer["relogin"].is_null());
    assert!(!text.contains(&oauth_str(&held, "refreshToken")) && !text.contains("sk-ant-"));
    assert_eq!(mock.state.claude_oauth_report().consent_pages, 2);
}

/// Whether a file named `name` is anywhere under `dir`.
#[cfg(unix)]
fn tree_has_file(dir: &std::path::Path, name: &str) -> bool {
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            tree_has_file(&path, name)
        } else {
            entry.file_name() == name
        }
    })
}
