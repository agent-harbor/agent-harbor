// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print diagnostics on failure.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! A Claude setup token minted into a name removed while the vault was locked
//! is a shareable long-lived issued token, and `push` seals and uploads it
//! (`specs/Credential-Minting-and-Sync.md` § Sync Policy by Credential Tier:
//! `LongLivedIssuedToken` is "Synced by default"; `specs/CLI/credentials.md`
//! § ah credentials sync / push / pull). A `push --dry-run` with the vault
//! locked withholds every object that may be an agent login, because its kind
//! is known only once opened, and says so rather than calling them rotating
//! logins.
//!
//! Regression tests for VP3, defect 2, of
//! `milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`: on the
//! remote LLM proxy's store, `push --dry-run --account <name>` reported a
//! freshly minted setup token as "not uploaded (rotating logins are never
//! uploaded for every device)". The issue named three candidate causes; each
//! has a test here:
//!
//! 1. the kind the mint recorded, and 2. the account's pre-removal vault
//!    objects: [`test_setup_token_minted_unlocked_into_a_removed_name_is_pushed`]
//!    and [`test_setup_token_minted_locked_into_a_removed_name_is_pushed`]
//!    (the proxy's store has no non-interactive passphrase, so its mint may
//!    have run with the vault locked), whose pre-removal object is a setup
//!    token too. Both passed before the fix: the kind is recorded right and
//!    a shareable pre-removal object is pushed; they stay as guards.
//!    [`test_setup_token_minted_over_a_rotating_login_is_pushed`] makes the
//!    pre-removal object a rotating login sealed for every device (as before
//!    decision Q59). With the mint run locked, the vault keeps that object
//!    until the next unlocked push, which seals the setup token over it and
//!    uploads it; but the dry-run with the passphrase classified the stale
//!    object and reported it withheld as a rotating login. It failed before
//!    the fix: candidate 2 is a cause of the same report when the dry-run
//!    has the passphrase.
//! 3. a locked vault in the dry-run:
//!    [`test_locked_dry_run_says_the_vault_is_locked_not_rotating`]. It
//!    failed before the fix: the report called every withheld object a
//!    rotating login, though a locked vault never read their kinds. The
//!    proxy's dry-run had no passphrase source, so this is the cause of the
//!    report observed there.

//! # What runs for real
//!
//! The real `ah` binary against a temporary `AH_HOME`: a real vault created by
//! `ah credentials init`, setup tokens minted by `mint --from-stdin`, the
//! removal recorded by a real `ah credentials remove` with the vault locked
//! (no passphrase source and a stdin that is not a terminal, so nothing
//! prompts), and `push` against a real single-user `ah-rest-server` blind
//! relay started in process. The passphrase reaches the dry-run and the push
//! through `AH_VAULT_PASSPHRASE_FILE`, the source the proxy's store is meant
//! to use; the mint gets it from `AH_VAULT_PASSPHRASE`.
//!
//! # Mocks
//!
//! None. The tokens are invented markers with the real `sk-ant-oat01-` prefix;
//! nothing contacts Anthropic, because `mint --from-stdin` stores what it reads.
//! The rotating login of the pre-removal case is an invented Claude OAuth login
//! written into the registry and sealed with the real `ah_credentials` and
//! `ah_vault` APIs, as an older `add` sealed one before Q59: no release that
//! seals a rotating login for every device can be run here.

use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::Value;

const PASSPHRASE: &str = "push-minted-setup-token-test-passphrase";
const RELAY_NAME: &str = "vp3-relay";
/// Invented tokens carrying the real `sk-ant-oat01-` prefix shape.
const TOKEN: &str = "sk-ant-oat01-INVENTED-VP3-PUSH-MINTED-0123456789abcdef";
const TOKEN_2: &str = "sk-ant-oat01-INVENTED-VP3-PUSH-MINTED-fedcba9876543210";
const ACCOUNT: &str = "acct-minted";
/// The invented refresh token of the rotating login the name held before its
/// removal.
const ROTATING_REFRESH: &str = "invented-vp3-rotating-refresh-0123456789";

/// How a command reaches the vault.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unlock {
    /// `AH_VAULT_PASSPHRASE` is set.
    Passphrase,
    /// `AH_VAULT_PASSPHRASE_FILE` names a file holding the passphrase.
    PassphraseFile,
    /// No passphrase source and stdin is not a terminal: the vault stays locked.
    Locked,
}

/// An isolated `AH_HOME` driving the real `ah` binary.
struct Host {
    root: tempfile::TempDir,
}

impl Host {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("host tempdir");
        std::fs::create_dir_all(root.path().join("home")).expect("mkdir home");
        std::fs::write(root.path().join("passphrase"), format!("{PASSPHRASE}\n"))
            .expect("write the test passphrase file");
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home().join("credentials")
    }

    /// Run `ah <args>` feeding `stdin`, with every ambient credential and
    /// passphrase source of the test process removed.
    fn run(&self, args: &[&str], stdin: &str, unlock: Unlock) -> Output {
        let home = self.home();
        let mut command = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        command
            .args(args)
            .env("HOME", &home)
            .env("AH_HOME", &home)
            .env("_AH_TEST_HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AGENT_BROWSER_PROFILES_DIR", home.join("browser-profiles"))
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_VAULT_PASSPHRASE")
            .env_remove("AH_VAULT_PASSPHRASE_FILE")
            .env_remove("CREDENTIALS_DIRECTORY")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match unlock {
            Unlock::Passphrase => {
                command.env("AH_VAULT_PASSPHRASE", PASSPHRASE);
            }
            Unlock::PassphraseFile => {
                command.env(
                    "AH_VAULT_PASSPHRASE_FILE",
                    self.root.path().join("passphrase"),
                );
            }
            Unlock::Locked => {}
        }
        let mut child = command.spawn().expect("spawn ah");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes())
            .expect("write stdin");
        let output = child.reliable_wait_with_output().expect("wait ah");
        let shown = text(&output);
        assert!(
            !shown.contains(TOKEN)
                && !shown.contains(TOKEN_2)
                && !shown.contains(ROTATING_REFRESH)
                && !shown.contains(PASSPHRASE),
            "no secret reaches the output of `ah {}`",
            args.join(" ")
        );
        output
    }

    fn must(&self, args: &[&str], stdin: &str, unlock: Unlock) -> Output {
        let output = self.run(args, stdin, unlock);
        assert!(
            output.status.success(),
            "`ah {}` failed: {}",
            args.join(" "),
            text(&output)
        );
        output
    }

    fn must_json(&self, args: &[&str], unlock: Unlock) -> Value {
        let output = self.must(args, "", unlock);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "`ah {}` prints JSON ({e}): {}",
                args.join(" "),
                text(&output)
            )
        })
    }

    fn mint(&self, token: &str, unlock: Unlock) {
        self.must(
            &[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                ACCOUNT,
                "--from-stdin",
            ],
            &format!("{token}\n"),
            unlock,
        );
    }

    fn remove_while_locked(&self) {
        let report = self.must_json(
            &["credentials", "--json", "remove", ACCOUNT],
            Unlock::Locked,
        );
        assert_eq!(report["vault_removal"], "pending", "{report}");
    }

    /// The registry's recorded kind of the account. A setup token is a
    /// reusable credential, the account entry's own secret, so it gets no
    /// per-device credential entry to check (`record_minted_here`).
    fn recorded_kind(&self) -> Option<String> {
        let registry: toml::Value = toml::from_str(
            &std::fs::read_to_string(self.credentials_dir().join("accounts.toml"))
                .expect("read accounts.toml"),
        )
        .expect("accounts.toml parses");
        registry["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .find(|account| account["name"].as_str() == Some(ACCOUNT))
            .expect("the account is in the registry")
            .get("credential_kind")
            .and_then(toml::Value::as_str)
            .map(str::to_string)
    }

    /// Register `relay` in this host's server catalog.
    fn register(&self, relay: &Relay) {
        let key_file = self.root.path().join("relay.apikey");
        std::fs::write(&key_file, format!("{}\n", relay.api_key)).expect("write relay key");
        self.must(
            &[
                "servers",
                "add",
                RELAY_NAME,
                relay.url(),
                "--api-key-file",
                &key_file.to_string_lossy(),
            ],
            "",
            Unlock::Locked,
        );
    }

    fn dry_run(&self, unlock: Unlock) -> Output {
        self.must(
            &[
                "credentials",
                "push",
                "--dry-run",
                "--server",
                RELAY_NAME,
                "--account",
                ACCOUNT,
            ],
            "",
            unlock,
        )
    }

    fn dry_run_json(&self, unlock: Unlock) -> Value {
        self.must_json(
            &[
                "credentials",
                "--json",
                "push",
                "--dry-run",
                "--server",
                RELAY_NAME,
                "--account",
                ACCOUNT,
            ],
            unlock,
        )
    }
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}\n--- stderr\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn ids(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|id| id.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// A real single-user `ah-rest-server` whose blind relay stores objects in a
/// per-test directory (`AH_VAULT_OBJECTS_DIR`, read per request; the tests are
/// `#[serial]`, so no two share it).
struct Relay {
    harness: RestHarness,
    api_key: String,
    _objects_dir: tempfile::TempDir,
}

impl Relay {
    async fn start() -> Self {
        let objects_dir = tempfile::tempdir().expect("relay objects dir");
        std::env::set_var("AH_VAULT_OBJECTS_DIR", objects_dir.path());
        let api_key = format!("vp3-relay-key-{}", uuid::Uuid::new_v4());
        let harness = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("REST bind addr"),
                api_key: Some(api_key.clone()),
                jwt_secret: Some(format!("vp3-session-secret-{}", uuid::Uuid::new_v4())),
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
            _objects_dir: objects_dir,
        }
    }

    fn url(&self) -> &str {
        &self.harness.rest_url
    }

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
        ids(&response["objects"]
            .as_array()
            .expect("objects array")
            .iter()
            .map(|object| object["objectId"].clone())
            .collect::<Value>())
    }
}

/// The sealed account object `acct_<ACCOUNT>_claude`, opened under the
/// vault's UMK: whether it carries `token` and the kind it records. Neither
/// value is printed.
fn sealed_account(host: &Host, token: &str) -> (bool, Option<String>) {
    let mut vault = ah_vault::Vault::open(host.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock the test vault");
    let bytes = vault
        .open_object(&ah_vault::object_id(ACCOUNT, "claude"))
        .expect("open the account object");
    let payload: Value = serde_json::from_slice(&bytes).expect("a registry envelope");
    let carries = payload["credential"].to_string().contains(token);
    let kind = payload["account"]["credential_kind"].as_str().map(str::to_string);
    (carries, kind)
}

/// The issue's reproduction, up to the push: a setup token minted and sealed,
/// the account removed with the vault locked (so no tombstone is sealed and
/// the vault keeps its pre-removal object), and a new setup token minted into
/// the same name, with the vault unlocked (`mint_unlock` `Passphrase`) or, as
/// on the proxy's store, locked.
async fn reproduction(mint_unlock: Unlock) -> (env_snapshot::EnvSnapshot, Relay, Host) {
    let env = env_snapshot::EnvSnapshot::take();
    let relay = Relay::start().await;
    let host = Host::new();
    host.must(
        &["credentials", "init", "--device-name", "vp3-minted"],
        "",
        Unlock::Passphrase,
    );
    host.register(&relay);
    host.mint(TOKEN, Unlock::Passphrase);
    host.remove_while_locked();
    assert_eq!(
        sealed_account(&host, TOKEN),
        (true, Some("long-lived-issued-token".to_string())),
        "the locked removal leaves the pre-removal object in the vault"
    );
    host.mint(TOKEN_2, mint_unlock);
    (env, relay, host)
}

/// Candidate 2 with a pre-removal object of another kind: before the removal
/// the name held a rotating Claude login (a `claude` OAuth login with its
/// refresh token, `rotating-token`) sealed for every device, as `add` and
/// `mint` did before decision Q59. The account is removed with the vault
/// locked and a setup token is minted into the name with `mint_unlock`.
async fn reproduction_over_a_rotating_login(
    mint_unlock: Unlock,
) -> (env_snapshot::EnvSnapshot, Relay, Host) {
    let env = env_snapshot::EnvSnapshot::take();
    let relay = Relay::start().await;
    let host = Host::new();
    host.must(
        &["credentials", "init", "--device-name", "vp3-minted"],
        "",
        Unlock::Passphrase,
    );
    host.register(&relay);
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(host.credentials_dir()),
        ..Default::default()
    };
    let mut account =
        ah_credentials::Account::new(ACCOUNT.to_string(), ah_credentials::AgentSoftware::Claude);
    account.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    let login = serde_json::json!({ "claudeAiOauth": {
        "accessToken": "invented-vp3-oauth-access",
        "refreshToken": ROTATING_REFRESH,
        "expiresAt": 4_102_444_800_000_i64,
        "scopes": ["user:inference", "user:profile"],
        "subscriptionType": "max"
    }});
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.accounts.push(account.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
    ah_credentials::storage::write_account_credentials(&config, &account, &login, None, None)
        .await
        .expect("write the rotating login");
    let mut vault = ah_vault::Vault::open(host.credentials_dir());
    vault.unlock(PASSPHRASE).expect("unlock the test vault");
    let copy = ah_credentials::RegistryVaultPayload::from_account(&account, login, None);
    vault
        .seal_registry_credential(ACCOUNT, "claude", &copy.to_bytes().expect("bytes"))
        .expect("seal the rotating login for every device");
    vault.lock();
    host.remove_while_locked();
    assert_eq!(
        sealed_account(&host, ROTATING_REFRESH),
        (true, Some("rotating-token".to_string())),
        "the locked removal leaves the pre-removal rotating login in the vault"
    );
    host.mint(TOKEN_2, mint_unlock);
    (env, relay, host)
}

/// The account object a real `push --account` with the passphrase file
/// uploads; asserts that the push withholds nothing and the relay stores it.
async fn push_with_passphrase(host: &Host, relay: &Relay) {
    let object = ah_vault::object_id(ACCOUNT, "claude");
    let pushed = host.must_json(
        &[
            "credentials",
            "--json",
            "push",
            "--server",
            RELAY_NAME,
            "--account",
            ACCOUNT,
        ],
        Unlock::PassphraseFile,
    );
    assert!(
        ids(&pushed["withheld"]).is_empty(),
        "the push withholds nothing: {pushed}"
    );
    assert!(
        relay.listed_ids().await.contains(&object),
        "the relay stores {object} after the push: {pushed}"
    );
}

/// Candidates 1 and 2 with the mint run with the vault unlocked: the mint
/// records the setup token as a long-lived issued token in the registry and
/// seals it at once over the pre-removal object; the dry-run with the
/// passphrase lists the object as pushed and withholds nothing, and the real
/// push uploads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_setup_token_minted_unlocked_into_a_removed_name_is_pushed() {
    let (_env, relay, host) = reproduction(Unlock::Passphrase).await;
    let object = ah_vault::object_id(ACCOUNT, "claude");
    assert_eq!(
        host.recorded_kind().as_deref(),
        Some("long-lived-issued-token"),
        "candidate 1: the registry records the setup token's kind"
    );
    assert_eq!(
        sealed_account(&host, TOKEN_2),
        (true, Some("long-lived-issued-token".to_string())),
        "candidate 2: the mint sealed the new token, as a long-lived issued token, over the \
         pre-removal object"
    );

    let preview = host.dry_run_json(Unlock::PassphraseFile);
    assert!(
        ids(&preview["pushed"]).contains(&object) && ids(&preview["withheld"]).is_empty(),
        "the dry-run with the passphrase lists {object} as pushed and withholds nothing: \
         {preview}"
    );
    push_with_passphrase(&host, &relay).await;
}

/// The same with the mint run with the vault locked, as on the proxy's store
/// (no non-interactive passphrase): the mint cannot seal, so until the next
/// unlocked push the vault holds only the pre-removal object (candidate 2).
/// It is a long-lived issued token too, so the dry-run with the passphrase
/// lists it as pushed, and the real push seals the new token over it before
/// uploading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_setup_token_minted_locked_into_a_removed_name_is_pushed() {
    let (_env, relay, host) = reproduction(Unlock::Locked).await;
    let object = ah_vault::object_id(ACCOUNT, "claude");
    assert_eq!(
        host.recorded_kind().as_deref(),
        Some("long-lived-issued-token"),
        "candidate 1: the registry records the setup token's kind"
    );
    assert_eq!(
        sealed_account(&host, TOKEN),
        (true, Some("long-lived-issued-token".to_string())),
        "candidate 2: the locked mint left the pre-removal object, itself a long-lived token"
    );

    let preview = host.dry_run_json(Unlock::PassphraseFile);
    assert!(
        ids(&preview["pushed"]).contains(&object) && ids(&preview["withheld"]).is_empty(),
        "the dry-run with the passphrase lists {object} as pushed and withholds nothing: \
         {preview}"
    );
    push_with_passphrase(&host, &relay).await;
    assert_eq!(
        sealed_account(&host, TOKEN_2),
        (true, Some("long-lived-issued-token".to_string())),
        "the push sealed the new token over the pre-removal object before uploading it"
    );
}

/// Candidate 3, the cause, a locked vault in the dry-run: the account's object
/// is withheld (its kind is known only once opened), and the report says the
/// vault is locked rather than calling it a rotating login. Run against both
/// stores of the reproduction: minted with the vault unlocked and locked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_locked_dry_run_says_the_vault_is_locked_not_rotating() {
    for mint_unlock in [Unlock::Passphrase, Unlock::Locked] {
        let (_env, _relay, host) = reproduction(mint_unlock).await;
        let object = ah_vault::object_id(ACCOUNT, "claude");

        let preview = host.dry_run_json(Unlock::Locked);
        assert!(
            ids(&preview["withheld"]).contains(&object)
                && !ids(&preview["pushed"]).contains(&object),
            "a locked dry-run withholds {object}: {preview}"
        );
        assert_eq!(
            preview["withheld_locked"],
            Value::Bool(true),
            "the JSON report says the withheld kinds are unknown: {preview}"
        );

        let shown = String::from_utf8_lossy(&host.dry_run(Unlock::Locked).stdout).into_owned();
        assert!(
            !shown.contains("rotating logins are never uploaded"),
            "a locked dry-run does not call the withheld objects rotating logins:\n{shown}"
        );
        assert!(
            shown.contains("the vault is locked") && shown.contains(&object),
            "a locked dry-run names the withheld object and says the vault is locked:\n{shown}"
        );

        // With the passphrase the same store knows each kind.
        let unlocked = host.dry_run_json(Unlock::PassphraseFile);
        assert_eq!(
            unlocked["withheld_locked"],
            Value::Bool(false),
            "an unlocked dry-run knows each kind: {unlocked}"
        );
    }
}

/// Candidate 2 where it could matter: the name held a rotating login before
/// its removal, and the setup token is minted into it with the vault unlocked
/// or, as on the proxy's store, locked (so until the next unlocked push the
/// vault holds only the rotating login). The dry-run with the passphrase
/// previews what the real push does: it reconciles the registry into the
/// vault first, so the object is listed as pushed, not as a withheld rotating
/// login; and the real push seals the setup token over the rotating login and
/// uploads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_setup_token_minted_over_a_rotating_login_is_pushed() {
    for mint_unlock in [Unlock::Passphrase, Unlock::Locked] {
        let (_env, relay, host) = reproduction_over_a_rotating_login(mint_unlock).await;
        let object = ah_vault::object_id(ACCOUNT, "claude");
        assert_eq!(
            host.recorded_kind().as_deref(),
            Some("long-lived-issued-token"),
            "the registry records the setup token's kind"
        );

        let preview = host.dry_run_json(Unlock::PassphraseFile);
        assert!(
            ids(&preview["pushed"]).contains(&object) && ids(&preview["withheld"]).is_empty(),
            "the dry-run with the passphrase lists {object} as pushed and withholds nothing: \
             {preview}"
        );
        // A pull previews nothing pushed, resealed or not.
        let pull_preview = host.must_json(
            &[
                "credentials",
                "--json",
                "pull",
                "--dry-run",
                "--server",
                RELAY_NAME,
            ],
            Unlock::PassphraseFile,
        );
        assert!(
            ids(&pull_preview["pushed"]).is_empty(),
            "a pull dry-run shows nothing pushed: {pull_preview}"
        );
        push_with_passphrase(&host, &relay).await;
        assert_eq!(
            sealed_account(&host, TOKEN_2),
            (true, Some("long-lived-issued-token".to_string())),
            "the push sealed the setup token over the rotating login before uploading it"
        );
    }
}
