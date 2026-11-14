// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration-like tests for the credentials CLI surface (milestone M4).
//!
//! This test suite covers the verification requirements from Credentials-Management.status.md:
//!
//! 1. Snapshot tests for help/usage output and list rendering (standard + `--compact`)
//! 2. Command integration tests covering happy paths and error handling
//!    (missing account, double-remove, expired)
//! 3. Encryption/decryption CLI tests with mocked passphrase input and status reporting
//! 4. Reauth flow test asserting updated `last_used` and refreshed credentials
//!
//! Each test writes its stdout to a unique log file per AGENTS testing guidelines.
//! On success: minimal output. On failure: path and size of the relevant log.
//!
//! The AntiGravity (`agy`) import tests pin the binary's home lookups to a
//! temp directory (`HOME` and `_AH_TEST_HOME`, the existing test override of
//! the real-home resolver). Every one of them except the keyring test also
//! sets `AH_DISABLE_KEYCHAIN_FALLBACK` and clears `DBUS_SESSION_BUS_ADDRESS`,
//! so no test reads the host's keyring. The keyring test points
//! `DBUS_SESSION_BUS_ADDRESS` at a private bus that hosts a fake Secret Service
//! (`common/fake_secret_service.rs`, which explains why that fake is needed).
//!
//! The `add` tests on a vault-enrolled device create a real vault and run the
//! real `ah` binary. The `grok login` one replaces only the agent's login with
//! a fake `grok` script (`common/fake_grok_login.rs`, selected with
//! `AH_GROK_BINARY`): the real login is an interactive browser OAuth flow
//! against xAI that a test cannot complete. Classification, the registry, the
//! seal and the warning are the real code.
//!
//! Every token in these tests is an obviously fake fixture string.

use ah_credentials::{
    config::CredentialsConfig,
    storage::{load_registry, read_account_credentials, save_registry, write_account_credentials},
    types::{Account, AccountRegistry, AccountStatus, AgentSoftware, VerifyResult},
};
use ah_process_output::ReliableOutput;
use assert_cmd::prelude::*;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use tracing::warn;

/// Counter for generating unique log file names across tests.
static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Generate a unique log file path for the given test name.
fn log_path_for(test_name: &str) -> PathBuf {
    let n = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("ah-creds-cli-test-{}-{}.log", test_name, n))
}

/// Write test output to log file and return the path.
/// In case of test failure, this path is printed for debugging.
fn write_test_log(test_name: &str, content: &[u8]) -> PathBuf {
    let path = log_path_for(test_name);
    std::fs::write(&path, content).expect("Failed to write test log");
    path
}

/// Report log file information on test failure (path and size).
/// Uses tracing instead of eprintln! to comply with clippy disallowed_methods.
fn report_log_on_failure(log_path: &PathBuf) {
    if let Ok(metadata) = std::fs::metadata(log_path) {
        warn!(
            path = %log_path.display(),
            size_bytes = metadata.len(),
            "Test log available"
        );
    }
}

struct FailureLog(PathBuf);

impl Drop for FailureLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size =
                std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or_default();
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

fn config_for(home: &TempDir) -> CredentialsConfig {
    CredentialsConfig {
        storage_path: Some(home.path().join("credentials")),
        default_accounts: Default::default(),
        auto_verify: Default::default(),
        usage_refresh: Default::default(),
        crypto: Default::default(),
        selection_strategy: Default::default(),
        proxy_auto_switch: false,
        codex: Default::default(),
        entitlement: Default::default(),
        minting: Default::default(),
        base_config_dir: None,
        ah_home_override: None,
    }
}

/// Get the path to the ah binary for testing.
fn ah_bin() -> std::process::Command {
    Command::new(assert_cmd::cargo::cargo_bin!("ah"))
}

// =============================================================================
// M4 Verification: Snapshot tests for help/usage output
// =============================================================================

/// Tests help output for the credentials subcommand contains expected options.
#[test]
fn help_credentials_main_contains_expected_flags() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_main", &output);
    let help = String::from_utf8_lossy(&output);

    // Verify key flags and subcommands are documented
    let expected_items = [
        "--json",
        "--compact",
        "add",
        "import",
        "list",
        "remove",
        "verify",
        "reauth",
        "encrypt",
        "decrypt",
        "encrypt-status",
    ];

    for item in expected_items {
        if !help.contains(item) {
            report_log_on_failure(&log_path);
            panic!(
                "credentials --help should contain '{}', got:\n{}",
                item, help
            );
        }
    }
}

/// Tests help output for credentials add subcommand.
#[test]
fn help_credentials_add_contains_agent_and_options() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "add", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_add", &output);
    let help = String::from_utf8_lossy(&output);

    // Should contain agent types and encryption option
    for item in ["codex", "claude", "cursor", "--encrypted", "--passphrase"] {
        if !help.contains(item) {
            report_log_on_failure(&log_path);
            panic!(
                "credentials add --help should contain '{}', got:\n{}",
                item, help
            );
        }
    }
}

/// Tests help output for credentials import subcommand.
#[test]
fn help_credentials_import_contains_agent_and_options() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "import", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_import", &output);
    let help = String::from_utf8_lossy(&output);

    for item in ["codex", "claude", "cursor", "--encrypted", "--passphrase"] {
        if !help.contains(item) {
            report_log_on_failure(&log_path);
            panic!(
                "credentials import --help should contain '{}', got:\n{}",
                item, help
            );
        }
    }
}

#[test]
fn test_credentials_add_grok_imports_auth_json() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let grok_home = TempDir::new()?;
    let auth_path = grok_home.path().join("auth.json");
    std::fs::write(
        &auth_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "https://auth.x.ai::agent-harbor": {
                "key": "grok-oauth-access-token",
                "refresh_token": "grok-oauth-refresh-token"
            }
        }))?,
    )?;

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .env("GROK_HOME", grok_home.path())
        .env_remove("XAI_API_KEY")
        .env_remove("GROK_CODE_XAI_API_KEY")
        .args(["credentials", "--json", "import", "grok", "grok-work"]);
    let output = cmd.assert().success().get_output().clone();
    write_test_log("credentials_import_grok_auth_json_stdout", &output.stdout);
    write_test_log("credentials_import_grok_auth_json_stderr", &output.stderr);

    let cfg = config_for(&home);
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let registry = load_registry(&cfg).await?;
        let account = registry
            .find_account_by_name_and_agent("grok-work", &AgentSoftware::Grok)
            .cloned()
            .expect("imported Grok account should be registered");
        assert_eq!(account.status, AccountStatus::Active);

        let stored = read_account_credentials(&cfg, &account, None).await?;
        assert_eq!(
            stored
                .get("https://auth.x.ai::agent-harbor")
                .and_then(|entry| entry.get("key"))
                .and_then(serde_json::Value::as_str),
            Some("grok-oauth-access-token")
        );

        Ok::<(), Box<dyn std::error::Error>>(())
    })?;

    Ok(())
}

// =============================================================================
// `add` on a vault-enrolled device: rotating logins are recorded and warned
// =============================================================================

#[cfg(unix)]
#[path = "common/fake_grok_login.rs"]
mod fake_grok_login;

/// The fixture vault passphrase for the `add` tests.
const ADD_VAULT_PASSPHRASE: &str = "add-test-vault-passphrase";

/// The phrase `rotating_credential_warning` always contains.
const ROTATING_WARNING: &str = "is a rotating OAuth credential";

/// `ah` isolated in `home`: the registry and vault under it, the OS keyring
/// disabled, no inherited xAI key, and the vault unlocked by passphrase.
fn add_cmd(home: &std::path::Path) -> Command {
    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home)
        .env("HOME", home)
        .env("_AH_TEST_HOME", home)
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env("AH_VAULT_PASSPHRASE", ADD_VAULT_PASSPHRASE)
        .env("AGENT_BROWSER_PROFILES_DIR", home.join("browser-profiles"))
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("XAI_API_KEY")
        .env_remove("GROK_CODE_XAI_API_KEY")
        .env_remove("AH_GROK_BINARY")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL");
    cmd
}

/// Create the vault in `home`, so `add` seals what it stores.
fn init_vault(home: &std::path::Path) {
    let (output, log) = run_logged(
        "credentials_add_init_vault",
        add_cmd(home).args(["credentials", "init", "--device-name", "add-test-device"]),
    );
    let _failure_log = FailureLog(log);
    assert!(output.status.success(), "credentials init must succeed");
}

/// Run `ah credentials --json add grok <name>` and return the parsed report,
/// its stderr and the stored account.
fn add_grok(
    home: &TempDir,
    test: &str,
    name: &str,
    cmd: &mut Command,
) -> (serde_json::Value, String, Account, PathBuf) {
    let (output, log) = run_logged(
        test,
        cmd.args(["credentials", "--json", "add", "grok", name]),
    );
    let failure_log = FailureLog(log.clone());
    assert!(output.status.success(), "add must succeed");
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("add --json output is one JSON document");
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let cfg = config_for(home);
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let account = rt.block_on(async {
        load_registry(&cfg)
            .await
            .expect("load registry")
            .find_account_by_name_and_agent(name, &AgentSoftware::Grok)
            .cloned()
            .expect("added Grok account should be registered")
    });
    drop(failure_log);
    (report, stderr, account, log)
}

/// `ah credentials add grok` runs `grok login` and stores its OAuth login,
/// which carries a refresh token. It must record the account as
/// `rotating-token` and print the concurrent-use warning, and on a
/// vault-enrolled device it must not seal it: a rotating login is never sealed
/// for every device (decision Q59 of `specs/Remote-LLM-Proxy.md`; before Q59
/// `add` sealed it, the opt-in into sync).
#[cfg(unix)]
#[test]
fn test_credentials_add_grok_login_records_rotating_kind_and_warns() {
    let home = TempDir::new().expect("tempdir");
    init_vault(home.path());
    let fake_grok = fake_grok_login::write_fake_grok_login(&home.path().join("fake-bin"));

    let mut cmd = add_cmd(home.path());
    cmd.env(fake_grok_login::GROK_BINARY_ENV, &fake_grok);
    let (report, stderr, account, log) = add_grok(
        &home,
        "credentials_add_grok_login_rotating",
        "grok-login",
        &mut cmd,
    );
    let _failure_log = FailureLog(log);

    assert_eq!(report["action"], "added");
    assert_eq!(report["credential_kind"], "rotating-token");
    assert!(
        report["vault_object"].is_null(),
        "add never seals a rotating login, even on a vault-enrolled device: {report}"
    );
    assert!(
        ah_vault::Vault::open(home.path().join("credentials"))
            .read_sealed_object(&ah_vault::object_id("grok-login", "grok"))
            .expect("read")
            .is_none(),
        "nothing was sealed for the rotating login"
    );
    assert!(
        stderr.contains(&format!("grok-login/grok {ROTATING_WARNING}"))
            && stderr.contains("Stored on this device only"),
        "a rotating add must print rotating_credential_warning and that it stays local"
    );
    assert_eq!(
        account.credential_kind,
        Some(ah_credentials::CredentialKind::RotatingToken)
    );

    let cfg = config_for(&home);
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    let stored = rt
        .block_on(read_account_credentials(&cfg, &account, None))
        .expect("read stored");
    assert_eq!(
        stored["https://auth.x.ai::fixture-client"]["refresh_token"],
        "fixture-grok-refresh"
    );
}

/// An xAI API key added with `ah credentials add grok` is not rotating: it is
/// sealed as before, keeps an unrecorded `credential_kind` (as `import` leaves
/// it), and prints no rotating warning.
#[test]
fn test_credentials_add_grok_api_key_keeps_kind_unset_and_does_not_warn() {
    let home = TempDir::new().expect("tempdir");
    init_vault(home.path());

    let mut cmd = add_cmd(home.path());
    cmd.env("XAI_API_KEY", "xai-fixture-not-a-real-key");
    let (report, stderr, account, log) = add_grok(
        &home,
        "credentials_add_grok_api_key",
        "metered-xai",
        &mut cmd,
    );
    let _failure_log = FailureLog(log);

    assert_eq!(report["action"], "added");
    assert!(
        report["credential_kind"].is_null(),
        "an API key keeps an unrecorded kind"
    );
    assert_eq!(
        report["vault_object"],
        ah_vault::object_id("metered-xai", "grok").as_str(),
        "a non-rotating add is sealed as before"
    );
    assert!(
        !stderr.contains(ROTATING_WARNING),
        "a non-rotating add must not print the rotating warning"
    );
    assert_eq!(account.credential_kind, None);
}

// =============================================================================
// AntiGravity (agy) import: keyring -> CLI token file -> login-stack token file
// =============================================================================

#[cfg(target_os = "linux")]
#[path = "common/fake_secret_service.rs"]
mod fake_secret_service;

/// A fixture agy `StoredToken` (the go-keyring / token-file shape).
fn agy_stored_token(access: &str) -> String {
    serde_json::json!({
        "token": {
            "access_token": access,
            "token_type": "Bearer",
            "refresh_token": "fixture-agy-refresh-token",
            "expiry": "2099-01-01T00:00:00Z"
        },
        "auth_method": "consumer",
        "id_token": "fixture-agy-id-token"
    })
    .to_string()
}

/// `ah` with every agy lookup pinned to `user_home`, the registry at
/// `ah_home`, and the OS keyring disabled.
fn agy_import_cmd(ah_home: &std::path::Path, user_home: &std::path::Path) -> Command {
    let mut cmd = ah_bin();
    cmd.env("AH_HOME", ah_home)
        .env("HOME", user_home)
        .env("_AH_TEST_HOME", user_home)
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("GEMINI_DIR");
    cmd
}

/// Run `cmd`, log stdout and stderr to one file, and return the output and
/// the log path.
fn run_logged(test: &str, cmd: &mut Command) -> (std::process::Output, PathBuf) {
    let output = cmd.reliable_output().expect("spawn ah");
    let mut log = Vec::new();
    log.extend_from_slice(format!("status={}\n--- stdout\n", output.status).as_bytes());
    log.extend_from_slice(&output.stdout);
    log.extend_from_slice(b"\n--- stderr\n");
    log.extend_from_slice(&output.stderr);
    let path = write_test_log(test, &log);
    (output, path)
}

/// The imported agy account and its stored credential.
fn imported_agy_account(home: &TempDir, name: &str) -> (Account, serde_json::Value) {
    let cfg = config_for(home);
    let rt = tokio::runtime::Runtime::new().expect("runtime");
    rt.block_on(async {
        let registry = load_registry(&cfg).await.expect("load registry");
        let account = registry
            .find_account_by_name_and_agent(name, &AgentSoftware::AntiGravity)
            .cloned()
            .expect("imported agy account should be registered");
        let stored = read_account_credentials(&cfg, &account, None).await.expect("read stored");
        (account, stored)
    })
}

/// Assert the import succeeded and stored the token with `access`. agy signs
/// in with a Google account, whose refresh tokens do not rotate
/// (<https://developers.google.com/identity/protocols/oauth2#expiration>), so
/// the account keeps an unrecorded (shareable) kind and gets none of the
/// rotating-login notices. These devices have no vault, so nothing is sealed.
fn assert_agy_imported(
    home: &TempDir,
    output: &std::process::Output,
    log: &std::path::Path,
    access: &str,
) {
    let _failure_log = FailureLog(log.to_path_buf());
    assert!(output.status.success(), "import must succeed");
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("import --json output");
    assert!(
        report["credential_kind"].is_null(),
        "a Google login is not recorded as rotating"
    );
    assert!(
        report["vault_object"].is_null(),
        "nothing is sealed on a device without a vault"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("--include-rotating") && !stderr.contains("rotating OAuth credential"),
        "a Google login must not get the rotating notices"
    );

    let (account, stored) = imported_agy_account(home, "agy-work");
    assert_eq!(account.status, AccountStatus::Active);
    assert_eq!(account.credential_kind, None);
    assert_eq!(stored["token"]["access_token"], access);
    assert_eq!(
        stored["token"]["refresh_token"],
        "fixture-agy-refresh-token"
    );
    assert_eq!(stored["auth_method"], "consumer");
}

/// Older agy releases (and current ones when the keyring fails) write
/// `<GEMINI_DIR>/antigravity-cli/antigravity-oauth-token`.
#[test]
fn test_credentials_import_agy_reads_legacy_cli_token_file() {
    let ah_home = TempDir::new().expect("ah home");
    let user_home = TempDir::new().expect("user home");
    let gemini_dir = TempDir::new().expect("gemini dir");
    let token = gemini_dir.path().join("antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(token.parent().expect("parent")).expect("mkdir");
    std::fs::write(&token, agy_stored_token("fixture-agy-cli-access")).expect("write token");

    let mut cmd = agy_import_cmd(ah_home.path(), user_home.path());
    cmd.env("GEMINI_DIR", gemini_dir.path()).args([
        "credentials",
        "--json",
        "import",
        "agy",
        "agy-work",
    ]);
    let (output, log) = run_logged("credentials_import_agy_cli_file", &mut cmd);
    assert_agy_imported(&ah_home, &output, &log, "fixture-agy-cli-access");
}

/// The login / language-server stack writes `~/.gemini/jetski-standalone-oauth-token`
/// (ignoring `GEMINI_DIR`) when the keyring is unavailable.
#[test]
fn test_credentials_import_agy_reads_jetski_token_file() {
    let ah_home = TempDir::new().expect("ah home");
    let user_home = TempDir::new().expect("user home");
    let gemini_dir = TempDir::new().expect("empty GEMINI_DIR");
    let token = user_home.path().join(".gemini/jetski-standalone-oauth-token");
    std::fs::create_dir_all(token.parent().expect("parent")).expect("mkdir");
    std::fs::write(&token, agy_stored_token("fixture-agy-jetski-access")).expect("write token");

    let mut cmd = agy_import_cmd(ah_home.path(), user_home.path());
    cmd.env("GEMINI_DIR", gemini_dir.path()).args([
        "credentials",
        "--json",
        "import",
        "agy",
        "agy-work",
    ]);
    let (output, log) = run_logged("credentials_import_agy_jetski_file", &mut cmd);
    assert_agy_imported(&ah_home, &output, &log, "fixture-agy-jetski-access");
}

/// With no usable login, the error names every location checked, in order,
/// with its reason, and never echoes token content.
#[test]
fn test_credentials_import_agy_without_login_names_every_location() {
    let ah_home = TempDir::new().expect("ah home");
    let user_home = TempDir::new().expect("user home");
    let cli_token = user_home.path().join(".gemini/antigravity-cli/antigravity-oauth-token");
    std::fs::create_dir_all(cli_token.parent().expect("parent")).expect("mkdir");
    // Present but unusable (no access token). The canary must not leak.
    std::fs::write(
        &cli_token,
        r#"{"auth_method":"consumer","token":{"refresh_token":"fixture-leak-canary"}}"#,
    )
    .expect("write token");

    let mut cmd = agy_import_cmd(ah_home.path(), user_home.path());
    cmd.args(["credentials", "import", "agy", "agy-work"]);
    let (output, log) = run_logged("credentials_import_agy_nothing", &mut cmd);
    let _failure_log = FailureLog(log.clone());
    assert!(!output.status.success(), "import without a login must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let jetski = user_home.path().join(".gemini/jetski-standalone-oauth-token");
    for expected in [
        "OS keyring (service \"gemini\", account \"antigravity\"): keyring unavailable: \
         keyring access is disabled by AH_DISABLE_KEYCHAIN_FALLBACK"
            .to_string(),
        format!(
            "{}: invalid: it must use auth_method `consumer` or `gcp`",
            cli_token.display()
        ),
        format!("{}: not found", jetski.display()),
    ] {
        assert!(
            stderr.contains(&expected),
            "stderr must contain {expected:?}"
        );
    }
    assert!(
        !stderr.contains("fixture-leak-canary"),
        "token content leaked"
    );
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("fixture-leak-canary"),
        "token content leaked"
    );
}

/// agy keeps its login in the keyring (go-keyring service `gemini`, user
/// `antigravity`). With no token file at all, `ah` must read it through the
/// Secret Service and ask for exactly those attributes.
#[cfg(target_os = "linux")]
#[test]
fn test_credentials_import_agy_reads_keyring_only_login() {
    let ah_home = TempDir::new().expect("ah home");
    let user_home = TempDir::new().expect("user home");
    let service = fake_secret_service::FakeSecretService::start(
        &[("service", "gemini"), ("username", "antigravity")],
        &agy_stored_token("fixture-agy-keyring-access"),
    );

    let mut cmd = agy_import_cmd(ah_home.path(), user_home.path());
    cmd.env_remove("AH_DISABLE_KEYCHAIN_FALLBACK")
        .env("DBUS_SESSION_BUS_ADDRESS", &service.address)
        .args(["credentials", "--json", "import", "agy", "agy-work"]);
    let (output, log) = run_logged("credentials_import_agy_keyring", &mut cmd);
    let searches = service.searches();
    let _failure_log = FailureLog(log.clone());
    assert_eq!(
        searches,
        vec![std::collections::HashMap::from([
            ("service".to_string(), "gemini".to_string()),
            ("username".to_string(), "antigravity".to_string()),
        ])],
        "ah must look the entry up by go-keyring's attributes, once"
    );
    assert_agy_imported(&ah_home, &output, &log, "fixture-agy-keyring-access");
}

/// Tests help output for credentials remove subcommand.
#[test]
fn help_credentials_remove_contains_account_arg() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "remove", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_remove", &output);
    let help = String::from_utf8_lossy(&output);

    // Should mention account argument
    if !help.to_lowercase().contains("account") {
        report_log_on_failure(&log_path);
        panic!(
            "credentials remove --help should mention account argument, got:\n{}",
            help
        );
    }
}

/// Tests help output for credentials verify subcommand.
#[test]
fn help_credentials_verify_contains_passphrase_option() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "verify", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_verify", &output);
    let help = String::from_utf8_lossy(&output);

    // `verify` only reads stored credentials. The reauth-specific options
    // (--method / --browser-profile / --timeout-seconds) belong to `reauth`
    // and are covered by help_credentials_reauth_contains_expected_args.
    for item in ["account", "--passphrase"] {
        if !help.to_lowercase().contains(&item.to_lowercase()) {
            report_log_on_failure(&log_path);
            panic!(
                "credentials verify --help should contain '{}', got:\n{}",
                item, help
            );
        }
    }
}

/// Tests help output for credentials reauth subcommand.
#[test]
fn help_credentials_reauth_contains_expected_args() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "reauth", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_reauth", &output);
    let help = String::from_utf8_lossy(&output);

    for item in [
        "account",
        "--passphrase",
        "--method",
        "--browser-profile",
        "--timeout-seconds",
    ] {
        if !help.to_lowercase().contains(&item.to_lowercase()) {
            report_log_on_failure(&log_path);
            panic!(
                "credentials reauth --help should contain '{}', got:\n{}",
                item, help
            );
        }
    }
}

/// Tests help output for credentials encrypt subcommand.
#[test]
fn help_credentials_encrypt_contains_passphrase() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "encrypt", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_encrypt", &output);
    let help = String::from_utf8_lossy(&output);

    if !help.contains("--passphrase") {
        report_log_on_failure(&log_path);
        panic!(
            "credentials encrypt --help should contain '--passphrase', got:\n{}",
            help
        );
    }
}

/// Tests help output for credentials decrypt subcommand.
#[test]
fn help_credentials_decrypt_contains_passphrase() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "decrypt", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_decrypt", &output);
    let help = String::from_utf8_lossy(&output);

    if !help.contains("--passphrase") {
        report_log_on_failure(&log_path);
        panic!(
            "credentials decrypt --help should contain '--passphrase', got:\n{}",
            help
        );
    }
}

/// Tests help output for credentials encrypt-status subcommand.
#[test]
fn help_credentials_encrypt_status_contains_account_option() {
    let mut cmd = ah_bin();
    cmd.args(["credentials", "encrypt-status", "--help"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("help_credentials_encrypt_status", &output);
    let help = String::from_utf8_lossy(&output);

    // Should describe the account filter
    if !help.to_lowercase().contains("account") {
        report_log_on_failure(&log_path);
        panic!(
            "credentials encrypt-status --help should mention account, got:\n{}",
            help
        );
    }
}

// =============================================================================
// M4 Verification: List rendering tests (standard + compact)
// =============================================================================

/// Tests `credentials --compact list` outputs registered accounts in compact format.
#[test]
fn list_compact_outputs_accounts() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new("codex-work".to_string(), AgentSoftware::Codex));
    registry.add_account(Account::new(
        "cursor-cli-old".to_string(),
        AgentSoftware::CursorCli,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "--compact", "list"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("list_compact", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Verify both accounts appear
    if !rendered.contains("codex-work") || !rendered.contains("cursor-cli-old") {
        report_log_on_failure(&log_path);
        panic!(
            "Compact list should contain both accounts, got:\n{}",
            rendered
        );
    }

    // Verify compact format uses brackets for status
    if !rendered.contains("[") || !rendered.contains("]") {
        report_log_on_failure(&log_path);
        panic!(
            "Compact list should use bracket notation for status, got:\n{}",
            rendered
        );
    }

    Ok(())
}

/// Tests `credentials list` outputs registered accounts in standard (verbose) format.
#[test]
fn list_standard_outputs_accounts_with_aliases() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("claude-main".to_string(), AgentSoftware::Claude);
    account.add_alias("work-claude".to_string());
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "list"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("list_standard", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Standard format should show account name
    if !rendered.contains("claude-main") {
        report_log_on_failure(&log_path);
        panic!(
            "Standard list should contain account name, got:\n{}",
            rendered
        );
    }

    // Standard format should show aliases section
    if !rendered.contains("aliases") {
        report_log_on_failure(&log_path);
        panic!(
            "Standard list should contain aliases section, got:\n{}",
            rendered
        );
    }

    Ok(())
}

/// Tests `credentials list` with empty registry shows appropriate message.
#[test]
fn list_empty_registry_shows_message() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);

    // Save empty registry
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &AccountRegistry::new()).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "list"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("list_empty", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Should indicate no credentials
    if !rendered.to_lowercase().contains("no") {
        report_log_on_failure(&log_path);
        panic!(
            "Empty list should indicate no credentials, got:\n{}",
            rendered
        );
    }

    Ok(())
}

/// Tests `credentials --json list` outputs valid JSON with accounts array.
#[test]
fn list_json_outputs_valid_json() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new("codex-test".to_string(), AgentSoftware::Codex));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "--json", "list"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("list_json", &output);

    // Parse JSON output
    let json: serde_json::Value = match serde_json::from_slice(&output) {
        Ok(v) => v,
        Err(e) => {
            report_log_on_failure(&log_path);
            panic!("JSON list output should be valid JSON: {}", e);
        }
    };

    // Should have accounts array
    if json.get("accounts").is_none() {
        report_log_on_failure(&log_path);
        panic!(
            "JSON list output should have 'accounts' field, got:\n{}",
            json
        );
    }

    Ok(())
}

/// Tests list shows accounts grouped by agent type.
#[test]
fn list_groups_accounts_by_agent() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    // Add accounts for multiple agents
    registry.add_account(Account::new("codex-1".to_string(), AgentSoftware::Codex));
    registry.add_account(Account::new("codex-2".to_string(), AgentSoftware::Codex));
    registry.add_account(Account::new("claude-1".to_string(), AgentSoftware::Claude));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "list"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("list_grouped", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Should show agent groupings
    if !rendered.contains("Codex") && !rendered.contains("Claude") {
        report_log_on_failure(&log_path);
        panic!(
            "List should group accounts by agent type, got:\n{}",
            rendered
        );
    }

    Ok(())
}

// =============================================================================
// M4 Verification: Command integration tests (error handling)
// =============================================================================

/// Tests remove command fails with appropriate error for missing account.
#[test]
fn remove_missing_account_returns_error() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);

    // Create empty registry
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &AccountRegistry::new()).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["credentials", "remove", "nonexistent-account"]);
    let output = cmd.assert().failure().get_output().clone();

    let log_path = write_test_log("remove_missing", &output.stderr);

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.to_lowercase().contains("not found") {
        report_log_on_failure(&log_path);
        panic!(
            "Remove of missing account should report 'not found', got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// Tests verify command fails with appropriate error for missing account.
#[test]
fn verify_missing_account_returns_error() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &AccountRegistry::new()).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "verify", "ghost-account"]);
    let output = cmd.assert().failure().get_output().clone();

    let log_path = write_test_log("verify_missing", &output.stderr);

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.to_lowercase().contains("not found") {
        report_log_on_failure(&log_path);
        panic!(
            "Verify of missing account should report 'not found', got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// Tests double-remove fails with appropriate error.
#[test]
fn remove_twice_second_fails() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new(
        "temp-account".to_string(),
        AgentSoftware::Codex,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    // First remove should succeed
    let mut cmd1 = ah_bin();
    cmd1.env("AH_HOME", home.path()).args(["credentials", "remove", "temp-account"]);
    let output1 = cmd1.assert().success().get_output().stdout.clone();
    write_test_log("remove_first", &output1);

    // Second remove should fail
    let mut cmd2 = ah_bin();
    cmd2.env("AH_HOME", home.path()).args(["credentials", "remove", "temp-account"]);
    let output2 = cmd2.assert().failure().get_output().clone();

    let log_path = write_test_log("remove_second", &output2.stderr);

    let stderr = String::from_utf8_lossy(&output2.stderr);
    if !stderr.to_lowercase().contains("not found") {
        report_log_on_failure(&log_path);
        panic!("Second remove should report 'not found', got:\n{}", stderr);
    }

    Ok(())
}

/// Tests encrypt on already-encrypted account fails.
#[test]
fn encrypt_already_encrypted_fails() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("secure-account".to_string(), AgentSoftware::Codex);
    account.encrypted = true; // Mark as already encrypted
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create encrypted credential file
        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("secure-account");
        std::fs::create_dir_all(&account_dir).unwrap();
        // Write a mock encrypted file (just needs to exist)
        std::fs::write(account_dir.join("codex.enc"), b"encrypted-data").unwrap();
    });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args([
        "credentials",
        "encrypt",
        "secure-account",
        "--passphrase",
        "secret",
    ]);
    let output = cmd.assert().failure().get_output().clone();

    let log_path = write_test_log("encrypt_already_encrypted", &output.stderr);

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.to_lowercase().contains("already encrypted") {
        report_log_on_failure(&log_path);
        panic!(
            "Encrypting already-encrypted account should fail, got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// Tests decrypt on non-encrypted account fails.
#[test]
fn decrypt_not_encrypted_fails() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("plain-account".to_string(), AgentSoftware::Codex);
    account.encrypted = false;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create plaintext credential file
        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("plain-account");
        std::fs::create_dir_all(&account_dir).unwrap();
        std::fs::write(account_dir.join("codex.json"), r#"{"api_key": "test"}"#).unwrap();
    });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args([
        "credentials",
        "decrypt",
        "plain-account",
        "--passphrase",
        "secret",
    ]);
    let output = cmd.assert().failure().get_output().clone();

    let log_path = write_test_log("decrypt_not_encrypted", &output.stderr);

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.to_lowercase().contains("not encrypted") {
        report_log_on_failure(&log_path);
        panic!(
            "Decrypting non-encrypted account should fail, got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// Tests encrypt-status with no matching accounts returns error.
#[test]
fn encrypt_status_no_match_returns_error() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &AccountRegistry::new()).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["credentials", "encrypt-status", "nonexistent"]);
    let output = cmd.assert().failure().get_output().clone();

    let log_path = write_test_log("encrypt_status_no_match", &output.stderr);

    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.to_lowercase().contains("no matching") {
        report_log_on_failure(&log_path);
        panic!(
            "Encrypt-status with no match should report error, got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// Tests that accounts with Expired status are properly handled.
#[test]
fn list_shows_expired_status() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("expired-account".to_string(), AgentSoftware::Codex);
    account.status = AccountStatus::Expired;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "--compact", "list"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("list_expired", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Should show expired status
    if !rendered.to_lowercase().contains("expired") {
        report_log_on_failure(&log_path);
        panic!(
            "List should show expired status for expired account, got:\n{}",
            rendered
        );
    }

    Ok(())
}

// =============================================================================
// M4 Verification: Encryption/decryption CLI tests with passphrase
// =============================================================================

/// Tests encrypt/decrypt roundtrip preserves credential content.
#[test]
fn encrypt_then_decrypt_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new(
        "codex-secure".to_string(),
        AgentSoftware::Codex,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let keys = cfg.keys_dir()?;
    // Hierarchical layout: keys/{account}/{agent}.json
    let account_dir = keys.join("codex-secure");
    std::fs::create_dir_all(&account_dir)?;
    std::fs::write(
        account_dir.join("codex.json"),
        r#"{ "api_key": "sk-test-123" }"#,
    )?;

    let mut encrypt = ah_bin();
    encrypt.env("AH_HOME", home.path()).args([
        "credentials",
        "--json",
        "encrypt",
        "codex-secure",
        "--passphrase",
        "secret-pass",
    ]);
    let enc_out = encrypt.assert().success().get_output().stdout.clone();
    let enc_log = write_test_log("encrypt_roundtrip_enc", &enc_out);

    if !account_dir.join("codex.enc").exists() {
        report_log_on_failure(&enc_log);
        panic!("Encrypted file should exist after encrypt command");
    }
    if account_dir.join("codex.json").exists() {
        report_log_on_failure(&enc_log);
        panic!("Plaintext should be removed after encryption");
    }

    let mut decrypt = ah_bin();
    decrypt.env("AH_HOME", home.path()).args([
        "credentials",
        "decrypt",
        "codex-secure",
        "--passphrase",
        "secret-pass",
    ]);
    let dec_out = decrypt.assert().success().get_output().stdout.clone();
    let dec_log = write_test_log("encrypt_roundtrip_dec", &dec_out);

    if !account_dir.join("codex.json").exists() {
        report_log_on_failure(&dec_log);
        panic!("Plaintext should be restored after decrypt");
    }

    // Verify content was preserved
    let content = std::fs::read_to_string(account_dir.join("codex.json"))?;
    if !content.contains("sk-test-123") {
        report_log_on_failure(&dec_log);
        panic!("Decrypted content should match original, got:\n{}", content);
    }

    Ok(())
}

/// Tests encrypt command with JSON output reports success.
#[test]
fn encrypt_json_output_reports_encrypted_true() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new("json-test".to_string(), AgentSoftware::Claude));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("json-test");
        std::fs::create_dir_all(&account_dir).unwrap();
        std::fs::write(
            account_dir.join("claude.json"),
            r#"{"token": "test-token"}"#,
        )
        .unwrap();
    });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args([
        "credentials",
        "--json",
        "encrypt",
        "json-test",
        "--passphrase",
        "test-pass",
    ]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("encrypt_json", &output);

    let json: serde_json::Value = match serde_json::from_slice(&output) {
        Ok(v) => v,
        Err(e) => {
            report_log_on_failure(&log_path);
            panic!("Encrypt JSON output should be valid: {}", e);
        }
    };

    if json.get("encrypted") != Some(&serde_json::Value::Bool(true)) {
        report_log_on_failure(&log_path);
        panic!("Encrypt JSON should report encrypted: true, got:\n{}", json);
    }

    Ok(())
}

/// Tests decrypt command with JSON output reports success.
#[test]
fn decrypt_json_output_reports_encrypted_false() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("decrypt-json-test".to_string(), AgentSoftware::Codex);
    account.encrypted = true;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create a properly encrypted file
        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("decrypt-json-test");
        std::fs::create_dir_all(&account_dir).unwrap();

        // Use the actual encryption function
        let data = serde_json::json!({"api_key": "test-key"});
        let encrypted =
            ah_credentials::encrypt_credential_data(&data, "decrypt-pass", None).unwrap();
        std::fs::write(account_dir.join("codex.enc"), &encrypted).unwrap();
    });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args([
        "credentials",
        "--json",
        "decrypt",
        "decrypt-json-test",
        "--passphrase",
        "decrypt-pass",
    ]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("decrypt_json", &output);

    let json: serde_json::Value = match serde_json::from_slice(&output) {
        Ok(v) => v,
        Err(e) => {
            report_log_on_failure(&log_path);
            panic!("Decrypt JSON output should be valid: {}", e);
        }
    };

    if json.get("encrypted") != Some(&serde_json::Value::Bool(false)) {
        report_log_on_failure(&log_path);
        panic!(
            "Decrypt JSON should report encrypted: false, got:\n{}",
            json
        );
    }

    Ok(())
}

/// Tests encrypt-status shows correct encryption state for accounts.
#[test]
fn encrypt_status_shows_correct_state() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut encrypted_acct = Account::new("enc-acct".to_string(), AgentSoftware::Codex);
    encrypted_acct.encrypted = true;
    registry.add_account(encrypted_acct);

    let plain_acct = Account::new("plain-acct".to_string(), AgentSoftware::Claude);
    registry.add_account(plain_acct);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "encrypt-status"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("encrypt_status", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Should show both accounts with their encryption state
    if !rendered.contains("enc-acct") || !rendered.contains("plain-acct") {
        report_log_on_failure(&log_path);
        panic!(
            "Encrypt-status should list both accounts, got:\n{}",
            rendered
        );
    }

    // Should show encryption states
    if !rendered.to_lowercase().contains("encrypted")
        || !rendered.to_lowercase().contains("plaintext")
    {
        report_log_on_failure(&log_path);
        panic!(
            "Encrypt-status should show encryption states, got:\n{}",
            rendered
        );
    }

    Ok(())
}

/// Tests encrypt-status with JSON output provides structured data.
#[test]
fn encrypt_status_json_output() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("status-json".to_string(), AgentSoftware::Codex);
    account.encrypted = true;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["credentials", "--json", "encrypt-status"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("encrypt_status_json", &output);

    let json: serde_json::Value = match serde_json::from_slice(&output) {
        Ok(v) => v,
        Err(e) => {
            report_log_on_failure(&log_path);
            panic!("Encrypt-status JSON output should be valid: {}", e);
        }
    };

    // Should have accounts array with encryption info
    let accounts = json.get("accounts");
    if accounts.is_none() {
        report_log_on_failure(&log_path);
        panic!(
            "Encrypt-status JSON should have accounts field, got:\n{}",
            json
        );
    }

    let accounts = accounts.unwrap().as_array().unwrap();
    let first = &accounts[0];
    if first.get("name").is_none() || first.get("encrypted").is_none() {
        report_log_on_failure(&log_path);
        panic!(
            "Each account should have name and encrypted fields, got:\n{}",
            first
        );
    }

    Ok(())
}

/// Tests encrypt-status with account filter shows only matching account.
#[test]
fn encrypt_status_filters_by_account() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new("filter-a".to_string(), AgentSoftware::Codex));
    registry.add_account(Account::new("filter-b".to_string(), AgentSoftware::Claude));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["credentials", "encrypt-status", "filter-a"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("encrypt_status_filter", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Should show filter-a but not filter-b
    if !rendered.contains("filter-a") {
        report_log_on_failure(&log_path);
        panic!(
            "Encrypt-status with filter should show filter-a, got:\n{}",
            rendered
        );
    }

    if rendered.contains("filter-b") {
        report_log_on_failure(&log_path);
        panic!(
            "Encrypt-status with filter should not show filter-b, got:\n{}",
            rendered
        );
    }

    Ok(())
}

/// Tests encrypt-status compact mode.
#[test]
fn encrypt_status_compact_mode() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    registry.add_account(Account::new(
        "compact-test".to_string(),
        AgentSoftware::Codex,
    ));

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async { save_registry(&cfg, &registry).await.unwrap() });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["credentials", "--compact", "encrypt-status"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("encrypt_status_compact", &output);
    let rendered = String::from_utf8_lossy(&output);

    // Compact mode should use parentheses for status
    if !rendered.contains("compact-test") {
        report_log_on_failure(&log_path);
        panic!(
            "Compact encrypt-status should show account, got:\n{}",
            rendered
        );
    }

    // Should use compact format (parentheses)
    if !rendered.contains("(") || !rendered.contains(")") {
        report_log_on_failure(&log_path);
        panic!(
            "Compact encrypt-status should use parentheses notation, got:\n{}",
            rendered
        );
    }

    Ok(())
}

/// Tests verify command successfully reads and updates account.
#[test]
fn verify_updates_status_and_timestamp() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("verify-test".to_string(), AgentSoftware::Codex);
    // Set to a status that will be updated
    account.status = AccountStatus::Inactive;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create credential file
        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("verify-test");
        std::fs::create_dir_all(&account_dir).unwrap();
        std::fs::write(
            account_dir.join("codex.json"),
            r#"{"access_token": "test-verify"}"#,
        )
        .unwrap();
    });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["credentials", "--json", "verify", "verify-test"]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("verify_success", &output);

    let json: serde_json::Value = match serde_json::from_slice(&output) {
        Ok(v) => v,
        Err(e) => {
            report_log_on_failure(&log_path);
            panic!("Verify JSON output should be valid: {}", e);
        }
    };

    // Should report active status after verify
    if json.get("status") != Some(&serde_json::Value::String("active".to_string())) {
        report_log_on_failure(&log_path);
        panic!("Verify should report active status, got:\n{}", json);
    }

    Ok(())
}

#[test]
fn verify_accepts_modern_claude_oauth_credentials() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();
    let mut account = Account::new("modern-claude-oauth".to_string(), AgentSoftware::Claude);
    account.status = AccountStatus::Inactive;
    registry.add_account(account.clone());
    let access_token = "cli-claude-oauth-access-super-secret";
    let refresh_token = "cli-claude-oauth-refresh-super-secret";

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();
        write_account_credentials(
            &cfg,
            &account,
            &serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": access_token,
                    "refreshToken": refresh_token,
                    "expiresAt": 4_102_444_800_000_u64
                },
                "mcpOAuth": {}
            }),
            None,
            None,
        )
        .await
        .unwrap();
    });

    let mut cmd = ah_bin();
    let runtime_log_path = log_path_for("verify_modern_claude_oauth_runtime");
    cmd.env("AH_HOME", home.path()).arg("--log-file").arg(&runtime_log_path).args([
        "credentials",
        "--json",
        "verify",
        "modern-claude-oauth",
    ]);
    let output = cmd.reliable_output()?;
    let mut log = Vec::new();
    log.extend_from_slice(&output.stdout);
    log.extend_from_slice(&output.stderr);
    let log_path = write_test_log("verify_modern_claude_oauth", &log);
    if !output.status.success() {
        report_log_on_failure(&log_path);
        panic!(
            "modern Claude OAuth verification should succeed, status={:?}",
            output.status
        );
    }

    let payload: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(payload["status"].as_str(), Some("active"), "{payload}");
    assert!(
        payload["api_verified"].is_null(),
        "a local-only OAuth check must not claim provider API verification: {payload}"
    );
    assert!(payload["error"].is_null(), "{payload}");
    let rendered_stdout = String::from_utf8_lossy(&output.stdout);
    let rendered_stderr = String::from_utf8_lossy(&output.stderr);
    let rendered_log = std::fs::read_to_string(&runtime_log_path)?;
    for secret in [access_token, refresh_token] {
        assert!(
            !rendered_stdout.contains(secret)
                && !rendered_stderr.contains(secret)
                && !rendered_log.contains(secret),
            "credential verification output and logs must not expose OAuth secrets"
        );
    }

    rt.block_on(async {
        let stored = load_registry(&cfg).await.expect("load verified registry");
        let account = stored
            .find_account("modern-claude-oauth")
            .expect("verified account should remain registered");
        assert_eq!(account.status, AccountStatus::Active);
        assert_eq!(
            account.telemetry.last_verify_result,
            Some(VerifyResult::Success)
        );
        let notes = account.telemetry.verify_notes.as_deref().unwrap_or_default();
        for secret in [access_token, refresh_token] {
            assert!(
                !notes.contains(secret),
                "persisted verification telemetry must not expose OAuth secrets"
            );
        }
    });

    Ok(())
}

#[test]
fn verify_rejects_expired_unrefreshable_claude_oauth_with_truthful_json()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();
    let account = Account::new(
        "expired-unrefreshable-claude".to_string(),
        AgentSoftware::Claude,
    );
    let previous_last_used = account.last_used;
    registry.add_account(account.clone());
    let access_token = "cli-expired-access-super-secret";

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();
        write_account_credentials(
            &cfg,
            &account,
            &serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": access_token,
                    "expiresAt": 1_000_000_u64
                }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    });

    let runtime_log_path = log_path_for("verify_expired_claude_runtime");
    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).arg("--log-file").arg(&runtime_log_path).args([
        "credentials",
        "--json",
        "verify",
        "expired-unrefreshable-claude",
    ]);
    let output = cmd.reliable_output()?;
    let mut combined = output.stdout.clone();
    combined.extend_from_slice(&output.stderr);
    let log_path = write_test_log("verify_expired_unrefreshable_claude", &combined);
    let _failure_log = FailureLog(log_path.clone());
    if output.status.success() {
        report_log_on_failure(&log_path);
        panic!("expired unrefreshable Claude OAuth must make verify fail");
    }

    let payload: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(payload["status"].as_str(), Some("expired"), "{payload}");
    assert!(payload["api_verified"].is_null(), "{payload}");
    assert!(
        payload["error"]
            .as_str()
            .is_some_and(|error| error.contains("expired or near expiry")),
        "{payload}"
    );

    let rendered_stdout = String::from_utf8_lossy(&output.stdout);
    let rendered_stderr = String::from_utf8_lossy(&output.stderr);
    let rendered_runtime_log = std::fs::read_to_string(&runtime_log_path)?;
    assert!(!rendered_stdout.contains(access_token));
    assert!(!rendered_stderr.contains(access_token));
    assert!(!rendered_runtime_log.contains(access_token));

    rt.block_on(async {
        let stored = load_registry(&cfg).await.expect("load failed verification registry");
        let stored_account = stored
            .find_account("expired-unrefreshable-claude")
            .expect("failed account should remain registered");
        assert_eq!(stored_account.status, AccountStatus::Expired);
        assert_eq!(stored_account.last_used, previous_last_used);
        assert_eq!(
            stored_account.telemetry.last_verify_result,
            Some(VerifyResult::Expired)
        );
        assert_eq!(stored_account.telemetry.consecutive_failures, 1);
        assert!(stored_account.telemetry.next_verify_after.is_some());
        assert!(
            !stored_account
                .telemetry
                .verify_notes
                .as_deref()
                .unwrap_or_default()
                .contains(access_token)
        );
    });

    Ok(())
}

#[test]
fn verify_rejects_structurally_invalid_codex_credentials() -> Result<(), Box<dyn std::error::Error>>
{
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("invalid-codex".to_string(), AgentSoftware::Codex);
    account.status = AccountStatus::Inactive;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("invalid-codex");
        std::fs::create_dir_all(&account_dir).unwrap();
        std::fs::write(
            account_dir.join("codex.json"),
            r#"{"api_key": "not-a-codex-session-token"}"#,
        )
        .unwrap();
    });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path())
        .args(["credentials", "--json", "verify", "invalid-codex"]);
    let output = cmd.reliable_output()?;

    let mut log = Vec::new();
    log.extend_from_slice(&output.stdout);
    log.extend_from_slice(&output.stderr);
    let log_path = write_test_log("verify_invalid_codex", &log);
    if output.status.success() {
        report_log_on_failure(&log_path);
        panic!(
            "verify should reject unsupported Codex credential shape, stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let payload: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(payload["status"].as_str(), Some("error"), "{payload}");
    assert!(
        payload["api_verified"].is_null(),
        "a local structural rejection did not perform an API probe: {payload}"
    );
    assert!(
        payload["error"]
            .as_str()
            .is_some_and(|message| message.contains("access_token or refresh_token")),
        "{payload}"
    );

    rt.block_on(async {
        let stored = load_registry(&cfg).await.expect("load verified registry");
        let account = stored
            .find_account("invalid-codex")
            .expect("invalid account should remain registered");
        assert_eq!(account.status, AccountStatus::Error);
        assert_eq!(
            account.telemetry.last_verify_result,
            Some(VerifyResult::Error)
        );
        assert!(
            account
                .telemetry
                .verify_notes
                .as_deref()
                .is_some_and(|message| message.contains("access_token or refresh_token")),
            "registry should persist failure telemetry"
        );
    });

    Ok(())
}

#[test]
fn e2e_credentials_verify_shows_latest_usage() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();
    let mut account = Account::new("claude-main".to_string(), AgentSoftware::Claude);
    account.browser_profile = Some("claude-work-profile".to_string());
    registry.add_account(account.clone());

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();
        write_account_credentials(
            &cfg,
            &account,
            &serde_json::json!({"sessionKey": "ok"}),
            None,
            None,
        )
        .await
        .unwrap();
    });

    let fixture_path = home.path().join("usage-records.json");
    std::fs::write(
        &fixture_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "claude-main": {
                "messages_used": 12,
                "messages_limit": 45,
                "window_seconds": 18_000,
                "window_reset_at": "2026-06-19T12:00:00Z",
                "observed_at": "2026-06-19T07:00:00Z",
                "model_breakdown": [{
                    "model": "session",
                    "messages_used": 12,
                    "messages_limit": 45,
                    "window_seconds": 18_000,
                    "window_reset_at": "2026-06-19T12:00:00Z"
                }],
                "provider": "claude",
                "tier": "pro",
                "metadata": {"source_kind": "fixture"}
            }
        }))?,
    )?;

    // The daemon database the readings are recorded in (AL9), named
    // explicitly so an inherited `AH_DAEMON_DB_PATH` cannot redirect it.
    let daemon_db = home.path().join("daemon.sqlite");
    let mut refresh = ah_bin();
    refresh.env("AH_HOME", home.path()).env("AH_DAEMON_DB_PATH", &daemon_db).args([
        "credentials",
        "refresh-usage",
        "claude-main",
        "--fixture-json",
        fixture_path.to_str().expect("fixture path"),
        "--json",
    ]);
    let refresh_output = refresh.reliable_output()?;
    let mut refresh_log = Vec::new();
    refresh_log.extend_from_slice(&refresh_output.stdout);
    refresh_log.extend_from_slice(&refresh_output.stderr);
    let refresh_log_path = write_test_log("e2e_credentials_usage_refresh", &refresh_log);
    if !refresh_output.status.success() {
        report_log_on_failure(&refresh_log_path);
        panic!(
            "usage refresh should pass, status={:?}\nstdout:\n{}\nstderr:\n{}",
            refresh_output.status,
            String::from_utf8_lossy(&refresh_output.stdout),
            String::from_utf8_lossy(&refresh_output.stderr)
        );
    }

    let refresh_payload: serde_json::Value = serde_json::from_slice(&refresh_output.stdout)?;
    assert_eq!(
        refresh_payload["accounts"][0]["browser_profile"].as_str(),
        Some("claude-work-profile"),
        "refresh must use the account's explicit browser profile binding, not assume \
         account name equals profile name: {refresh_payload}"
    );

    rt.block_on(async {
        let stored = load_registry(&cfg).await.expect("load refreshed registry");
        let refreshed =
            stored.find_account("claude-main").expect("refreshed account should persist");
        assert_eq!(
            refreshed.browser_profile.as_deref(),
            Some("claude-work-profile"),
            "usage refresh should not discard the profile binding"
        );
        assert_eq!(
            refreshed.telemetry.rate_limits, None,
            "usage readings go to the account limits store, not accounts.toml"
        );
        assert_eq!(refreshed.telemetry.plan_tier.as_deref(), Some("pro"));

        // One observation of the reading's one 5-hour window, from the page.
        let database = ah_local_db::Database::open_sqlite_path(
            &daemon_db,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("daemon database");
        let rows = ah_local_db::AccountLimitStore::new(database.pool())
            .latest_windows(ah_local_db::DEFAULT_TENANT_ID, Some("claude:claude-main"))
            .await
            .expect("windows");
        assert_eq!(rows.len(), 1, "{rows:?}");
        let window = &rows[0].values;
        assert_eq!(window.window_kind, ah_account_limits::WindowKind::Rolling5h);
        assert_eq!(window.source, ah_account_limits::LimitSource::BrowserPage);
        assert_eq!(window.used, Some(12.0));
        assert_eq!(window.limit_value, Some(45.0));
        database.close().await;
    });

    let mut verify = ah_bin();
    verify.env("AH_HOME", home.path()).env("AH_DAEMON_DB_PATH", &daemon_db).args([
        "credentials",
        "verify",
        "claude-main",
        "--json",
    ]);
    let verify_output = verify.reliable_output()?;
    let mut verify_log = Vec::new();
    verify_log.extend_from_slice(&verify_output.stdout);
    verify_log.extend_from_slice(&verify_output.stderr);
    let verify_log_path = write_test_log("e2e_credentials_verify_latest_usage", &verify_log);
    if !verify_output.status.success() {
        report_log_on_failure(&verify_log_path);
        panic!(
            "verify should pass, status={:?}\nstdout:\n{}\nstderr:\n{}",
            verify_output.status,
            String::from_utf8_lossy(&verify_output.stdout),
            String::from_utf8_lossy(&verify_output.stderr)
        );
    }

    let payload: serde_json::Value = serde_json::from_slice(&verify_output.stdout)?;
    let usage = payload.get("usage").expect("usage field");
    assert_eq!(usage["messages_used"].as_u64(), Some(12), "{payload}");
    assert_eq!(usage["messages_limit"].as_u64(), Some(45), "{payload}");
    assert_eq!(usage["window_seconds"].as_u64(), Some(18_000), "{payload}");
    assert_eq!(
        usage["observed_at"].as_str(),
        Some("2026-06-19T07:00:00+00:00"),
        "{payload}"
    );
    assert_eq!(usage["requests_remaining"].as_u64(), Some(33), "{payload}");
    assert_eq!(usage["usage_percent"].as_u64(), Some(26), "{payload}");

    Ok(())
}

/// Tests verify with encrypted account requires passphrase.
#[test]
fn verify_encrypted_without_passphrase_fails() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("verify-enc".to_string(), AgentSoftware::Codex);
    account.encrypted = true;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        // Create encrypted credential file
        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("verify-enc");
        std::fs::create_dir_all(&account_dir).unwrap();

        let data = serde_json::json!({"access_token": "encrypted-key"});
        let encrypted = ah_credentials::encrypt_credential_data(&data, "secret", None).unwrap();
        std::fs::write(account_dir.join("codex.enc"), &encrypted).unwrap();
    });

    // Run without TTY input (no passphrase will be provided)
    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args(["credentials", "verify", "verify-enc"]);
    // This should fail or timeout because it needs a passphrase
    // We test that running with explicit passphrase works
    let output = cmd.assert().failure();

    let _ = write_test_log("verify_enc_no_pass", &output.get_output().stderr);

    Ok(())
}

/// Tests verify with correct passphrase succeeds on encrypted account.
#[test]
fn verify_encrypted_with_passphrase_succeeds() -> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let cfg = config_for(&home);
    let mut registry = AccountRegistry::new();

    let mut account = Account::new("verify-enc-pass".to_string(), AgentSoftware::Codex);
    account.encrypted = true;
    registry.add_account(account);

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        save_registry(&cfg, &registry).await.unwrap();

        let keys = cfg.keys_dir().unwrap();
        let account_dir = keys.join("verify-enc-pass");
        std::fs::create_dir_all(&account_dir).unwrap();

        let data = serde_json::json!({"access_token": "encrypted-key"});
        let encrypted =
            ah_credentials::encrypt_credential_data(&data, "verify-secret", None).unwrap();
        std::fs::write(account_dir.join("codex.enc"), &encrypted).unwrap();
    });

    let mut cmd = ah_bin();
    cmd.env("AH_HOME", home.path()).args([
        "credentials",
        "--json",
        "verify",
        "verify-enc-pass",
        "--passphrase",
        "verify-secret",
    ]);
    let output = cmd.assert().success().get_output().stdout.clone();

    let log_path = write_test_log("verify_enc_pass", &output);

    let json: serde_json::Value = match serde_json::from_slice(&output) {
        Ok(v) => v,
        Err(e) => {
            report_log_on_failure(&log_path);
            panic!("Verify JSON should be valid: {}", e);
        }
    };

    if json.get("status") != Some(&serde_json::Value::String("active".to_string())) {
        report_log_on_failure(&log_path);
        panic!(
            "Verify with passphrase should report active status, got:\n{}",
            json
        );
    }

    Ok(())
}

// =============================================================================
// CRED-AREQ10 (specs/Credential-Automation.md), CSTI2
// (milestones/2026-11-05-Fleet-Credential-Store-Test-Isolation.milestones.org):
// a test/automation harness driving the real `ah` binary's `credentials`
// subcommand, with an ordinary-looking, unredirected $HOME, must be refused
// before it ever touches that $HOME — the shape of the real incident.
//
// `--service` is used throughout rather than `add <agent>` because it never
// shells out to a real provider login (which would need `claude`/`codex` on
// PATH and a live network/browser); the CLI's credentials-config resolution —
// the thing under test — runs identically either way, since both arms of
// `CredentialCommands::Add` share the same `credentials_config` computed once
// in `CredentialsArgs::run`.
// =============================================================================

/// Runs `ah credentials add --service` with a from-scratch environment: only
/// `HOME` and the caller's extra `vars` are set, so this process's own
/// ambient `NEXTEST` (cargo-nextest sets it on every test process, this one
/// included) is never accidentally inherited into a "control" case.
fn run_add_service_with_env(home: &std::path::Path, vars: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = ah_bin();
    cmd.env_clear().env("HOME", home).args([
        "credentials",
        "add",
        "--service",
        "cred-areq10-probe-svc",
        "--credential",
        "cred-areq10-probe-cred",
        "--kind",
        "api-key",
        "--secret",
        "fixture-not-a-real-secret",
    ]);
    for (key, value) in vars {
        cmd.env(key, value);
    }
    cmd.reliable_output().expect("spawn ah credentials add --service")
}

/// A marker set bearing `NEXTEST=1` (what cargo-nextest sets on every test
/// process, inherited by any `ah` subprocess a test harness drives) with
/// nothing redirecting the credential-storage path must be refused before
/// anything is written under `$HOME`.
#[test]
fn real_ah_credentials_add_under_nextest_marker_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let output = run_add_service_with_env(home.path(), &[("NEXTEST", "1")]);

    let log_path = write_test_log(
        "cred_areq10_cli_nextest_refused",
        &[output.stdout.clone(), output.stderr.clone()].concat(),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);

    if output.status.success() {
        report_log_on_failure(&log_path);
        panic!(
            "a NEXTEST=1 `ah credentials add` with an unredirected $HOME must be refused, got:\n{}",
            stderr
        );
    }
    if !stderr.contains("CRED-AREQ10") {
        report_log_on_failure(&log_path);
        panic!("refusal must name CRED-AREQ10, got:\n{}", stderr);
    }
    if home.path().join(".config").join("agent-harbor").exists() {
        panic!("a refused invocation must not have created anything under $HOME");
    }

    Ok(())
}

/// The explicit `AH_TEST_HARNESS=1` marker (`scripts/run-test-suite.sh` and
/// non-Rust harnesses) refuses identically to `NEXTEST`.
#[test]
fn real_ah_credentials_add_under_ah_test_harness_marker_is_refused()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let output = run_add_service_with_env(home.path(), &[("AH_TEST_HARNESS", "1")]);

    let log_path = write_test_log(
        "cred_areq10_cli_ah_test_harness_refused",
        &[output.stdout.clone(), output.stderr.clone()].concat(),
    );
    if output.status.success() {
        report_log_on_failure(&log_path);
        panic!("an AH_TEST_HARNESS=1 invocation must be refused");
    }
    if home.path().join(".config").join("agent-harbor").exists() {
        panic!("a refused invocation must not have created anything under $HOME");
    }

    Ok(())
}

/// An ordinary interactive dev-shell invocation (`AH_DEV_MODE=1`, no
/// test-harness marker) must NOT be refused by CRED-AREQ10: it proceeds far
/// enough to reach the (unrelated) "no vault on this device" error that a
/// fresh, un-enrolled `$HOME` always produces for a service-credential add.
#[test]
fn real_ah_credentials_add_in_dev_shell_is_not_refused_by_cred_areq10()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let output = run_add_service_with_env(home.path(), &[("AH_DEV_MODE", "1")]);

    let log_path = write_test_log(
        "cred_areq10_cli_dev_mode_not_refused",
        &[output.stdout.clone(), output.stderr.clone()].concat(),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("CRED-AREQ10") {
        report_log_on_failure(&log_path);
        panic!(
            "an AH_DEV_MODE=1 invocation with no test-harness marker must not be refused by \
             CRED-AREQ10, got:\n{}",
            stderr
        );
    }
    if !stderr.contains("no vault") {
        report_log_on_failure(&log_path);
        panic!(
            "expected the unrelated 'no vault on this device' error past the guard, got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// A plain invocation (no markers at all) is likewise not refused — this is
/// not a blanket refusal of every unredirected `$HOME`, only of ones that
/// look like a test/automation harness.
#[test]
fn real_ah_credentials_add_plain_is_not_refused_by_cred_areq10()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;
    let output = run_add_service_with_env(home.path(), &[]);

    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("CRED-AREQ10") {
        panic!(
            "a plain invocation with no markers must not be refused, got:\n{}",
            stderr
        );
    }

    Ok(())
}

/// The narrow override only lifts the CLI-level refusal when set to its exact
/// sentinel value; a merely truthy value a harness's ambient environment might
/// set by accident must not satisfy it.
#[test]
fn real_ah_credentials_add_override_requires_its_exact_sentinel()
-> Result<(), Box<dyn std::error::Error>> {
    let home = TempDir::new()?;

    let truthy = run_add_service_with_env(
        home.path(),
        &[
            ("NEXTEST", "1"),
            ("_AH_ALLOW_REAL_CREDENTIAL_STORE_IN_TEST", "1"),
        ],
    );
    let truthy_stderr = String::from_utf8_lossy(&truthy.stderr);
    if truthy.status.success() || !truthy_stderr.contains("CRED-AREQ10") {
        panic!(
            "a merely truthy override value must not lift the refusal, got:\n{}",
            truthy_stderr
        );
    }

    let home2 = TempDir::new()?;
    let exact = run_add_service_with_env(
        home2.path(),
        &[
            ("NEXTEST", "1"),
            (
                "_AH_ALLOW_REAL_CREDENTIAL_STORE_IN_TEST",
                "i-mean-the-real-on-device-credential-store",
            ),
        ],
    );
    let exact_stderr = String::from_utf8_lossy(&exact.stderr);
    if exact_stderr.contains("CRED-AREQ10") {
        panic!(
            "the exact sentinel must lift the refusal, got:\n{}",
            exact_stderr
        );
    }

    Ok(())
}
