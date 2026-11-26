// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests print diagnostics through the per-test log.
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]

//! Self-Hosted-Fleet **M7** -- credentials on every executor
//! (`specs/Self-Hosted-Fleet.md` § 3.6 and gaps G2, G9a, G9b, G9c), driven
//! through the real `ah` binary against a real in-process `ah-rest-server`
//! (single user, API key) as the blind relay.
//!
//! Exact milestone test names in this file:
//!
//! * [`test_second_device_enrolls_pulls_and_launches`] -- a second host, with no
//!   vault, runs `ah credentials device enroll`; an enrolled device approves it
//!   by the fingerprint the operator reads off the joining screen (a wrong
//!   fingerprint approves nothing); the joiner is a device of the same vault
//!   with a passphrase of its own, has pulled the sealed accounts into its
//!   registry, and `ah agent start --account` launches with the pulled setup
//!   token and with an account that is encrypted at rest (G2, G9a, G9b). The
//!   relay's enrollment store and object store hold no plaintext.
//! * [`test_tombstone_prevents_resurrection`] -- an account removed on one
//!   device is removed on the other by its next pull, is not brought back by
//!   either device's later push or pull (including a stale copy restored on the
//!   second device), and is back only when the operator re-adds the name (G9c).
//!
//! Further tests in this file cover the edges of those deliverables:
//! [`test_background_pass_materializes_retries_and_applies_tombstones`] (the
//! daemon pass, called directly), [`test_removal_edges_unsealed_account_and_locked_vault`]
//! (no tombstone for an account the sync policy never sealed; a removal made
//! with the vault locked), [`test_enroll_pinned_to_another_vault_is_refused`]
//! (`--vault-fingerprint` fails closed), [`test_enroll_resumes_after_timeout_and_later_approval`]
//! (an approval after `enroll` stopped waiting is finished by the next `enroll`)
//! and [`test_enroll_drops_a_saved_request_gone_from_the_server`] (an expired or
//! removed request is dropped with a clear message).
//!
//! The declared vault join (`specs/Self-Hosted-Fleet.md` § 3.2.2) is driven
//! through the per-user daemon's own pass (`DeclaredEnrollments::run_vault_join_with`,
//! the function the daemon's reconciliation passes and retry loop call), not
//! the CLI command: [`test_declared_vault_join_posts_waits_joins_and_settles`]
//! (posts a request that `ah login status` shows, resumes rather than
//! re-posts it, posts a new one when the relay drops it, joins and pulls after
//! the approval, then does nothing), [`test_declared_vault_join_moves_a_shared_copy_aside`]
//! (a symlinked copy of `umk.json` is moved aside, its target untouched, and a
//! grant of another vault is refused),
//! [`test_declared_vault_join_replaces_a_foreign_device_vault`] (a whole
//! vault directory of another device is moved aside after the approval; a
//! symlinked `vault/` directory is refused before anything is posted) and
//! [`test_declared_vault_join_without_a_passphrase_records_the_error`].
//!
//! [`e2e_pulled_account_launches_with_host_home`] (Host-Home Launch Composition
//! HL10) launches the accounts a second device received -- by `enroll`'s pull,
//! encrypted at rest on their origin, or only by the daemon's background pass --
//! with `ah claude --home-isolation host --account` and in an isolated HOME,
//! through a real `ah server start` process as the relay. Its background pass
//! is the second device's own `ah daemon serve`, authenticated to the relay by
//! the catalog entry's API key alone.
//!
//! # Mocks and substitutions (justification)
//!
//! None of the credential path is mocked: the `ah` binary, the vault, the
//! enrollment relay and object relay (a real single-user `ah-rest-server`), the
//! registry bridge and the launch path are production code. The substitutions
//! are the *inputs*: every identity and token is invented
//! (`*.example.test`); the agent a launch starts is a stand-in script pinned
//! through the production `AH_CLAUDE_BINARY` seam, which records the
//! environment it was given (the property under test is what the agent process
//! received, and a real agent would talk to a provider); each "device" is an
//! isolated `AH_HOME` on this machine. The one fixture written through the
//! library is the encrypted-at-rest account, because `ah credentials add` runs
//! an interactive agent login.
//!
//! No secret is printed: the per-test log records command lines and exit
//! statuses, and output only for commands whose output cannot carry a value.

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use serde_json::Value;

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;
use oss_hub_harness::{ExecutorHost, Hub, TestLog as HubLog, server_db, wait_for_connection};

/// The `[servers.<name>]` catalog name the relay is registered under.
const RELAY_NAME: &str = "fleet-m7-relay";
/// Device A's vault passphrase.
const PASS_A: &str = "fleet-m7-device-a-passphrase";
/// Device B's own passphrase: a joined device never learns A's.
const PASS_B: &str = "fleet-m7-device-b-own-passphrase";
/// The invented setup token minted on device A.
const SETUP_TOKEN: &str = "sk-ant-oat01-FLEET-M7-INVENTED-SETUP-TOKEN-000111";
/// A second, invented setup token (the re-created account).
const SETUP_TOKEN_2: &str = "sk-ant-oat01-FLEET-M7-INVENTED-SETUP-TOKEN-222333";
/// The invented token of the encrypted-at-rest account.
const ENCRYPTED_TOKEN: &str = "sk-ant-oat01-FLEET-M7-INVENTED-ENCRYPTED-444555";
/// Account names.
const ACCOUNT: &str = "fleet";
const ENCRYPTED_ACCOUNT: &str = "vaulted";

// =============================================================================
// Per-test log
// =============================================================================

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-fleet-m7-{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::write(&path, format!("fleet m7 {name}\n")).expect("create test log");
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
    passphrase: &'static str,
    _root: Option<tempfile::TempDir>,
    home: PathBuf,
}

impl Host {
    fn new(name: &'static str, passphrase: &'static str) -> Self {
        let root = tempfile::tempdir().expect("host tempdir");
        let home = root.path().join("home");
        std::fs::create_dir_all(&home).expect("mkdir host home");
        Self {
            name,
            passphrase,
            _root: Some(root),
            home,
        }
    }

    /// A host rooted at an existing directory (an executor host the hub harness
    /// created), instead of a fresh temporary one.
    fn at(name: &'static str, passphrase: &'static str, home: PathBuf) -> Self {
        std::fs::create_dir_all(&home).expect("mkdir host home");
        Self {
            name,
            passphrase,
            _root: None,
            home,
        }
    }

    fn credentials_dir(&self) -> PathBuf {
        self.home.join("credentials")
    }

    fn credentials_config(&self) -> ah_credentials::CredentialsConfig {
        ah_credentials::CredentialsConfig {
            storage_path: Some(self.credentials_dir()),
            ..Default::default()
        }
    }

    /// An `ah` command isolated to this host. `unlocked` supplies the vault
    /// passphrase in the environment; without it nothing can unlock the vault
    /// non-interactively (the keystore fallback is disabled and stdin is null).
    fn ah_with(&self, args: &[&str], unlocked: bool) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.args(args)
            .env("HOME", &self.home)
            .env("AH_HOME", &self.home)
            .env("_AH_TEST_HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            // The managed layer defaults to the machine's own
            // `/etc/agent-harbor/users/<account>.toml`, which a NixOS host
            // fills with its real `[servers.<name>]` entries: a second catalog
            // entry makes the device's single server ambiguous, and its
            // daemon would enroll with that real server. Point it at a file
            // that does not exist, as `common/private_daemon.rs` does.
            .env("AH_MANAGED_CONFIG", self.home.join("managed-config.toml"))
            .env(
                "AGENT_BROWSER_PROFILES_DIR",
                self.home.join("browser-profiles"),
            )
            .env("CODEX_HOME", self.home.join("codex-home"))
            .env("GROK_HOME", self.home.join("grok-home"))
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
            .env_remove("AH_VAULT_PASSPHRASE")
            .env_remove("AH_VAULT_PASSPHRASE_FILE")
            .env_remove("AH_PERSONAL_BROWSER_HOME")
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
        if unlocked {
            cmd.env("AH_VAULT_PASSPHRASE", self.passphrase);
        }
        cmd
    }

    fn ah(&self, args: &[&str]) -> Command {
        self.ah_with(args, true)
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

    /// The account names in this host's registry.
    async fn registry_names(&self) -> BTreeSet<String> {
        ah_credentials::storage::load_registry(&self.credentials_config())
            .await
            .map(|r| r.accounts.iter().map(|a| a.name.clone()).collect())
            .unwrap_or_default()
    }

    /// Register the relay in this host's server catalog (`ah servers add`).
    fn register_relay(&self, relay: &Relay, log: &TestLog) {
        self.register_server(relay.url(), &relay.api_key, log);
    }

    /// Register a server (the in-process relay or the hub process) under
    /// [`RELAY_NAME`], with its API key in a key file.
    fn register_server(&self, url: &str, api_key: &str, log: &TestLog) {
        let key_file = self.home.join(format!("{RELAY_NAME}.apikey"));
        std::fs::write(&key_file, format!("{}\n", api_key)).expect("write relay key");
        // Recorded so another host can register the same relay (`register_relay_for`).
        std::fs::write(self.home.join(format!("{RELAY_NAME}.url")), url).expect("record relay url");
        let key_file = key_file.to_string_lossy().to_string();
        self.must(
            &[
                "servers",
                "add",
                RELAY_NAME,
                url,
                "--api-key-file",
                &key_file,
            ],
            log,
        );
    }

    /// Mint a Claude setup-token account from stdin (the production path).
    fn mint_setup_token(&self, account: &str, token: &str, log: &TestLog) {
        let output = self.run(
            self.ah(&[
                "credentials",
                "mint",
                "--provider",
                "claude",
                "--account",
                account,
                "--from-stdin",
            ]),
            &format!("mint {account}"),
            Some(&format!("{token}\n")),
            log,
            false,
        );
        assert!(
            output.status.success(),
            "mint {account} failed; {}",
            log.context()
        );
    }

    /// An `ah agent start --account` launch with a stand-in Claude that
    /// records `CLAUDE_CODE_OAUTH_TOKEN` / `ANTHROPIC_API_KEY` into the work
    /// directory. Returns the launch output and the recorded lines.
    fn launch_claude(&self, account: &str, unlocked: bool, log: &TestLog) -> (Output, Vec<String>) {
        let work = self.home.join("work");
        std::fs::create_dir_all(&work).expect("mkdir work");
        let observed = work.join("observed-env.txt");
        let _ = std::fs::remove_file(&observed);
        let agent = self.home.join("fake-claude");
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
                 {{\n\
                 echo \"oauth=${{CLAUDE_CODE_OAUTH_TOKEN:-<unset>}}\"\n\
                 echo \"api_key=${{ANTHROPIC_API_KEY:-<empty>}}\"\n\
                 }} > \"{}\" 2>&1\n\
                 exit 0\n",
                observed.display()
            ),
        )
        .expect("write the stand-in agent");
        init_git_repo(&work);
        let mut cmd = self.ah_with(
            &[
                "agent",
                "start",
                "--agent",
                "claude",
                "--no-record",
                "--non-interactive",
                "--working-copy",
                "in-place",
                "--cwd",
                &work.to_string_lossy(),
                "--account",
                account,
                "--prompt",
                "report the environment",
            ],
            unlocked,
        );
        cmd.current_dir(&work)
            .env("AH_CLAUDE_BINARY", &agent)
            // A host environment variable must not decide the answer.
            .env("ANTHROPIC_API_KEY", "sk-ant-api03-FLEET-M7-AMBIENT-KEY")
            .env("AH_LOG_LEVEL", "error");
        let output = self.run(cmd, &format!("launch {account}"), None, log, true);
        let lines = std::fs::read_to_string(&observed)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
        (output, lines)
    }
}

fn init_git_repo(path: &Path) {
    if path.join(".git").exists() {
        return;
    }
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(path)
            .reliable_output()
            .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.invalid"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(path.join("README.md"), "scratch\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
}

// =============================================================================
// The relay: a real in-process ah-rest-server
// =============================================================================

struct Relay {
    harness: RestHarness,
    api_key: String,
    objects_dir: tempfile::TempDir,
    enrollments_dir: tempfile::TempDir,
}

impl Relay {
    /// Start a single-user `ah-rest-server` with API-key auth. Its blind object
    /// and enrollment relays store under per-run directories read per request
    /// (`AH_VAULT_OBJECTS_DIR`, `AH_VAULT_ENROLLMENTS_DIR`); the tests are
    /// `#[serial]` so no two share them.
    async fn start() -> Self {
        let objects_dir = tempfile::tempdir().expect("relay objects dir");
        let enrollments_dir = tempfile::tempdir().expect("relay enrollments dir");
        std::env::set_var("AH_VAULT_OBJECTS_DIR", objects_dir.path());
        std::env::set_var("AH_VAULT_ENROLLMENTS_DIR", enrollments_dir.path());
        let api_key = format!("fleet-m7-relay-key-{}", uuid::Uuid::new_v4());
        let harness = RestHarness::start_with_config(
            Arc::new(TestTaskController::new()),
            ah_rest_server::ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("REST bind addr"),
                api_key: Some(api_key.clone()),
                jwt_secret: Some(format!("fleet-m7-session-secret-{}", uuid::Uuid::new_v4())),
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
            enrollments_dir,
        }
    }

    fn url(&self) -> &str {
        &self.harness.rest_url
    }

    /// Every stored file's raw text under `dir`.
    fn stored_under(dir: &Path) -> Vec<String> {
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
        walk(dir, &mut out);
        out
    }

    /// The relay holds only ciphertext: none of its stored bytes, objects or
    /// enrollments, contain any of `needles`.
    fn assert_blind(&self, needles: &[&str], log: &TestLog) {
        let blobs: Vec<String> = Self::stored_under(self.objects_dir.path())
            .into_iter()
            .chain(Self::stored_under(self.enrollments_dir.path()))
            .collect();
        assert!(!blobs.is_empty(), "the relay stored something to inspect");
        for blob in &blobs {
            for needle in needles {
                assert!(
                    !blob.contains(needle),
                    "the relay stored a plaintext value; {}",
                    log.context()
                );
            }
        }
    }

    /// The stored version of an object, read from the relay's own store (the
    /// object id is the file name; the file holds `{version, ciphertext}`).
    fn object_version(&self, object_id: &str) -> Option<i64> {
        let path = Self::find_file(self.objects_dir.path(), &format!("{object_id}.json"))?;
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        doc.get("version").and_then(Value::as_i64)
    }

    /// The file named `file_name` anywhere under `dir` (a relay store).
    fn find_file(dir: &Path, file_name: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = Self::find_file(&path, file_name) {
                    return Some(found);
                }
            } else if path.file_name().and_then(|n| n.to_str()) == Some(file_name) {
                return Some(path);
            }
        }
        None
    }
}

// =============================================================================
// Scenario helpers
// =============================================================================

/// Device A with a vault and one minted setup-token account `fleet`,
/// registered with the relay and pushed.
async fn device_a_with_account(relay: &Relay, log: &TestLog) -> Host {
    let a = Host::new("device-a", PASS_A);
    a.must(&["credentials", "init", "--device-name", "device-a"], log);
    a.mint_setup_token(ACCOUNT, SETUP_TOKEN, log);
    a.register_relay(relay, log);
    a.must(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        log,
    );
    a
}

/// Enroll `b` into `a`'s vault through the relay, the way an operator does:
/// `b` runs `device enroll`, reads the fingerprint off its screen, and `a`
/// approves it. A wrong fingerprint approves nothing. Returns `b`'s exit output.
fn enroll_through_relay(a: &Host, b: &Host, log: &TestLog) -> Output {
    b.register_relay_for(a, log);
    // A fresh joiner has no vault; one holding a copied `umk.json` has one
    // that is not a device (decision Q49).
    let had_vault = ah_vault::Vault::open(b.credentials_dir()).is_initialized();
    let mut child = spawn_enroll(b, &[], log);
    // The joiner is waiting on the relay: nothing is written before approval.
    let fingerprint = wait_for_pending_fingerprint(a, log);
    let waiting = ah_vault::Vault::open(b.credentials_dir());
    assert!(
        waiting.is_initialized() == had_vault && !waiting.is_device(),
        "the joiner's vault is unchanged before it is approved"
    );

    // Operator-present approval: a fingerprint that is not the one the joining
    // screen shows approves nothing.
    let wrong = a.run(
        a.ah(&[
            "credentials",
            "device",
            "approve",
            "0000:0000:0000:0000",
            "--server",
            RELAY_NAME,
        ]),
        "approve (wrong fingerprint)",
        None,
        log,
        true,
    );
    assert!(
        !wrong.status.success(),
        "a wrong fingerprint must approve nothing"
    );
    assert!(
        child.try_wait().expect("poll joiner").is_none(),
        "the joiner keeps waiting"
    );

    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        log,
    );
    wait_for_exit(&mut child, Duration::from_secs(120), log)
}

impl Host {
    /// Register the same relay on this host (it shares `a`'s relay catalog entry).
    fn register_relay_for(&self, a: &Host, log: &TestLog) {
        let key_file = a.home.join(format!("{RELAY_NAME}.apikey"));
        let url = std::fs::read_to_string(a.home.join(format!("{RELAY_NAME}.url")))
            .expect("relay url recorded by register");
        let own_key = self.home.join(format!("{RELAY_NAME}.apikey"));
        std::fs::copy(&key_file, &own_key).expect("copy relay key");
        self.must(
            &[
                "servers",
                "add",
                RELAY_NAME,
                url.trim(),
                "--api-key-file",
                &own_key.to_string_lossy(),
            ],
            log,
        );
    }
}

fn spawn_enroll(b: &Host, extra: &[&str], log: &TestLog) -> Child {
    let mut cmd_line = vec![
        "credentials",
        "device",
        "enroll",
        "--server",
        RELAY_NAME,
        "--device-name",
        "device-b",
        "--wait",
        "120",
    ];
    cmd_line.extend_from_slice(extra);
    log.record(format!("== [{}] spawn ah {}", b.name, cmd_line.join(" ")));
    b.ah(&cmd_line).spawn().expect("spawn device enroll")
}

fn wait_for_pending_fingerprint(a: &Host, log: &TestLog) -> String {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let out = a.run(
            a.ah(&[
                "credentials",
                "--json",
                "device",
                "pending",
                "--server",
                RELAY_NAME,
            ]),
            "device pending",
            None,
            log,
            false,
        );
        if out.status.success() {
            if let Ok(doc) = serde_json::from_slice::<Value>(&out.stdout) {
                if let Some(first) = doc["pending"].as_array().and_then(|p| p.first()) {
                    assert_eq!(first["name"], "device-b", "{doc}");
                    return first["fingerprint"].as_str().expect("fingerprint").to_string();
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "no pending enrollment appeared; {}",
            log.context()
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn wait_for_exit(child: &mut Child, limit: Duration, log: &TestLog) -> Output {
    let deadline = Instant::now() + limit;
    loop {
        if child.try_wait().expect("poll child").is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "device enroll did not finish; {}",
            log.context()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    // The status was consumed by `try_wait`; collect what the child wrote.
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = std::io::Read::read_to_end(&mut pipe, &mut stdout);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::read_to_end(&mut pipe, &mut stderr);
    }
    let status = child.wait().expect("child status");
    log.record(format!("== device enroll: {status}"));
    Output {
        status,
        stdout,
        stderr,
    }
}

fn string_set(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// The outcome row for `label` in a `--json` push / pull report.
fn outcome<'a>(report: &'a Value, label: &str) -> &'a Value {
    report["registry"]["outcomes"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["label"] == label))
        .unwrap_or_else(|| panic!("no outcome for {label}: {report}"))
}

/// Create an encrypted-at-rest registry account on `host` (the `.enc` file under
/// `registry_passphrase`) and seal it into the host's vault. The library path:
/// `ah credentials add` runs an interactive agent login.
async fn add_encrypted_account(host: &Host, name: &str, token: &str, registry_passphrase: &str) {
    let config = host.credentials_config();
    let mut account =
        ah_credentials::Account::new(name.to_string(), ah_credentials::AgentSoftware::Claude);
    account.encrypted = true;
    account.credential_kind = Some(ah_credentials::CredentialKind::LongLivedIssuedToken);
    let credential = serde_json::json!({
        "CLAUDE_CODE_OAUTH_TOKEN": token,
        "token_kind": "setup-token",
    });
    ah_credentials::storage::write_account_credentials(
        &config,
        &account,
        &credential,
        Some(registry_passphrase),
        Some(config.kdf_params().expect("kdf params")),
    )
    .await
    .expect("write the encrypted credential");
    let mut registry =
        ah_credentials::storage::load_registry(&config).await.expect("load registry");
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");

    let mut vault = ah_vault::Vault::open(host.credentials_dir());
    vault.unlock(host.passphrase).expect("unlock the vault");
    ah_cli::credentials::vault_bridge::seal_account(
        &mut vault,
        &config,
        &account,
        Some(registry_passphrase),
    )
    .await
    .expect("seal the encrypted account");
}

// =============================================================================
// Tests
// =============================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_second_device_enrolls_pulls_and_launches() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("second-device");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    // An account that is encrypted at rest on its origin, sealed into the vault.
    add_encrypted_account(&a, ENCRYPTED_ACCOUNT, ENCRYPTED_TOKEN, PASS_A).await;
    a.must(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );

    // --- G2: the second device enrolls ----------------------------------------
    let b = Host::new("device-b", PASS_B);
    assert!(
        b.registry_names().await.is_empty(),
        "the joiner starts empty"
    );
    let enrolled = enroll_through_relay(&a, &b, &log);
    assert!(
        enrolled.status.success(),
        "device enroll failed; {}",
        log.context()
    );

    // B is a device of the SAME vault, with a passphrase of its own.
    let roster_a = a.must_json(&["credentials", "--json", "device", "list"], &log);
    let roster_b = b.must_json(&["credentials", "--json", "device", "list"], &log);
    assert_eq!(
        roster_a["vault_fingerprint"], roster_b["vault_fingerprint"],
        "{roster_b}"
    );
    assert_eq!(
        roster_b["devices"].as_array().map(Vec::len),
        Some(2),
        "{roster_b}"
    );
    let mut vault_b = ah_vault::Vault::open(b.credentials_dir());
    assert!(
        vault_b.unlock(PASS_A).is_err(),
        "B's vault is not protected by A's passphrase"
    );
    vault_b.unlock(PASS_B).expect("B unlocks with its own passphrase");
    let mut vault_a = ah_vault::Vault::open(a.credentials_dir());
    assert!(
        vault_a.unlock(PASS_B).is_err(),
        "A's vault is not protected by B's passphrase"
    );

    // The enroll command also pulled: both accounts are in B's registry.
    let names = b.registry_names().await;
    assert!(
        names.contains(ACCOUNT) && names.contains(ENCRYPTED_ACCOUNT),
        "pulled: {names:?}"
    );

    // --- the relay stayed blind ----------------------------------------------------
    relay.assert_blind(&[SETUP_TOKEN, ENCRYPTED_TOKEN, PASS_A, PASS_B], &log);

    // --- launches with the pulled accounts ----------------------------------------------
    let (out, seen) = b.launch_claude(ACCOUNT, true, &log);
    assert!(
        out.status.success(),
        "launch with the pulled setup token failed; {}",
        log.context()
    );
    assert!(
        seen.contains(&format!("oauth={SETUP_TOKEN}")),
        "the agent was given the pulled setup token (G2, G9a); {}",
        log.context()
    );
    assert!(
        seen.contains(&"api_key=<empty>".to_string()),
        "an ambient ANTHROPIC_API_KEY is blanked by the launch projection; {}",
        log.context()
    );

    // G9b: the encrypted-at-rest account launches through the unlocked vault.
    let (out, seen) = b.launch_claude(ENCRYPTED_ACCOUNT, true, &log);
    assert!(
        out.status.success(),
        "launch with the encrypted account failed; {}",
        log.context()
    );
    assert!(
        seen.contains(&format!("oauth={ENCRYPTED_TOKEN}")),
        "the encrypted account launched through the vault (G9b); {}",
        log.context()
    );
    // ... and with the vault locked it fails with a message that names the
    // remedy rather than launching with nothing.
    let (out, seen) = b.launch_claude(ENCRYPTED_ACCOUNT, false, &log);
    assert!(
        !out.status.success(),
        "a locked vault cannot supply an encrypted account"
    );
    assert!(seen.is_empty(), "the agent never started");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("unlock"),
        "the failure names the unlock remedy: {stderr}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_tombstone_prevents_resurrection() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("tombstone");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let b = Host::new("device-b", PASS_B);
    let enrolled = enroll_through_relay(&a, &b, &log);
    assert!(
        enrolled.status.success(),
        "enroll failed; {}",
        log.context()
    );
    assert!(
        b.registry_names().await.contains(ACCOUNT),
        "B pulled the account"
    );

    // A stale copy of the account, as a device that has not seen the removal
    // (or a restored backup) would hold it.
    let stale = b.home.join("stale-copy");
    copy_dir(&b.credentials_dir(), &stale);
    let object_id = ah_vault::object_id(ACCOUNT, "claude");

    // --- A removes the account --------------------------------------------------
    let removed = a.must_json(&["credentials", "--json", "remove", ACCOUNT], &log);
    assert_eq!(removed["vault_removal"], "tombstoned", "{removed}");
    assert!(!a.registry_names().await.contains(ACCOUNT));
    let pushed = a.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );
    assert!(
        string_set(&pushed["pushed"]).contains(&object_id),
        "the tombstone is uploaded: {pushed}"
    );
    let version_after_removal =
        relay.object_version(&object_id).expect("the object stays on the relay");
    assert!(
        version_after_removal >= 2,
        "the tombstone replaced the credential"
    );
    // The tombstone is ciphertext too.
    relay.assert_blind(&[SETUP_TOKEN, "deleted_at", "tombstone"], &log);

    // --- B's pull removes it; nothing is materialized from the tombstone ----------------
    let pulled = b.must_json(
        &["credentials", "--json", "pull", "--server", RELAY_NAME],
        &log,
    );
    assert_eq!(
        outcome(&pulled, "fleet/claude")["status"],
        "removed",
        "{pulled}"
    );
    assert!(
        !b.registry_names().await.contains(ACCOUNT),
        "B's copy is gone"
    );
    let (out, _) = b.launch_claude(ACCOUNT, true, &log);
    assert!(
        !out.status.success(),
        "B can no longer launch with the removed account"
    );

    // --- neither device resurrects it --------------------------------------------------
    a.must(&["credentials", "pull", "--server", RELAY_NAME], &log);
    assert!(
        !a.registry_names().await.contains(ACCOUNT),
        "A's pull does not bring it back"
    );
    a.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    b.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    // (A re-push of an unchanged object re-presents it to the relay, so its version
    // may advance; what matters is what the object IS.)
    for host in [&a, &b] {
        assert!(
            local_envelope(host, &object_id)["tombstone"] == true,
            "[{}] later pushes and pulls leave the deletion tombstone in place",
            host.name
        );
    }
    assert!(relay.object_version(&object_id) >= Some(version_after_removal));

    // A stale copy restored on B is not sealed over the tombstone by B's push
    // reconcile, and A's pull still does not see it.
    restore_registry(&stale, &b.credentials_dir());
    assert!(
        b.registry_names().await.contains(ACCOUNT),
        "the stale copy is back on B"
    );
    let pushed_b = b.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );
    assert!(
        pushed_b["registry"]["sealed"].as_array().is_some_and(|s| s.is_empty()),
        "nothing was sealed over the tombstone: {pushed_b}"
    );
    let skipped = outcome(&pushed_b, "fleet/claude");
    assert_eq!(skipped["status"], "skipped", "{skipped}");
    assert!(
        skipped["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("removed on another device"),
        "{skipped}"
    );
    assert!(
        local_envelope(&b, &object_id)["tombstone"] == true,
        "B's tombstone stands"
    );
    assert!(relay.object_version(&object_id) >= Some(version_after_removal));
    a.must(&["credentials", "pull", "--server", RELAY_NAME], &log);
    assert!(!a.registry_names().await.contains(ACCOUNT));

    // --- the operator re-adds the name: the new account wins ------------------------------
    a.mint_setup_token(ACCOUNT, SETUP_TOKEN_2, &log);
    a.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    let pulled = b.must_json(
        &["credentials", "--json", "pull", "--server", RELAY_NAME],
        &log,
    );
    assert!(
        matches!(
            outcome(&pulled, "fleet/claude")["status"].as_str(),
            Some("materialized")
        ),
        "the re-created account reaches B: {pulled}"
    );
    let (out, seen) = b.launch_claude(ACCOUNT, true, &log);
    assert!(
        out.status.success(),
        "launch after re-creation failed; {}",
        log.context()
    );
    assert!(
        seen.contains(&format!("oauth={SETUP_TOKEN_2}")),
        "B launches with the re-created account's token; {}",
        log.context()
    );
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir copy target");
    for entry in std::fs::read_dir(from).expect("read dir").flatten() {
        let path = entry.path();
        let target = to.join(entry.file_name());
        if entry.file_name() == "stale-copy" {
            continue;
        }
        if path.is_dir() {
            copy_dir(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("copy file");
        }
    }
}

/// Put the registry (`accounts.toml`) and key files of `stale` back into
/// `credentials`, leaving the vault as it is.
fn restore_registry(stale: &Path, credentials: &Path) {
    for name in ["accounts.toml", "keys"] {
        let source = stale.join(name);
        let target = credentials.join(name);
        if source.is_dir() {
            copy_dir(&source, &target);
        } else if source.is_file() {
            std::fs::copy(&source, &target).expect("restore file");
        }
    }
}

/// The decrypted registry envelope of `object_id` in `host`'s local vault.
fn local_envelope(host: &Host, object_id: &str) -> Value {
    let mut vault = ah_vault::Vault::open(host.credentials_dir());
    vault.unlock(host.passphrase).expect("unlock the vault");
    let bytes = vault.open_object(object_id).expect("open the local object");
    serde_json::from_slice(&bytes).expect("envelope json")
}

/// `device enroll --vault-fingerprint` fails closed: a grant from a vault whose
/// fingerprint is not the pinned one is refused, nothing is written on the
/// joining host (no vault, no registry entry) and its request does not linger on
/// the relay; the same grant is accepted by a host that pins the right one (G2).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_enroll_pinned_to_another_vault_is_refused() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("enroll-pin");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let roster = a.must_json(&["credentials", "--json", "device", "list"], &log);
    let real_pin = roster["vault_fingerprint"].as_str().expect("vault fingerprint").to_string();

    // A joiner that expects some other vault.
    let wrong = Host::new("device-b", PASS_B);
    wrong.register_relay_for(&a, &log);
    let mut child = spawn_enroll(
        &wrong,
        &["--vault-fingerprint", "0000:0000:0000:0000"],
        &log,
    );
    let fingerprint = wait_for_pending_fingerprint(&a, &log);
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    let refused = wait_for_exit(&mut child, Duration::from_secs(120), &log);
    assert!(
        !refused.status.success(),
        "a grant from an unexpected vault is refused"
    );
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("not the expected one"),
        "the refusal says why: {stderr}"
    );
    assert!(
        !ah_vault::Vault::open(wrong.credentials_dir()).is_initialized(),
        "nothing was joined"
    );
    assert!(
        wrong.registry_names().await.is_empty(),
        "nothing was pulled"
    );
    let pending = a.must_json(
        &[
            "credentials",
            "--json",
            "device",
            "pending",
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    assert!(
        pending["pending"].as_array().is_some_and(Vec::is_empty),
        "the refused request was removed from the relay: {pending}"
    );

    // A joiner that pins the real vault joins it.
    let right = Host::new("device-c", PASS_B);
    right.register_relay_for(&a, &log);
    let mut child = spawn_enroll(&right, &["--vault-fingerprint", &real_pin], &log);
    let fingerprint = wait_for_pending_fingerprint(&a, &log);
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    let joined = wait_for_exit(&mut child, Duration::from_secs(120), &log);
    assert!(
        joined.status.success(),
        "the pinned join succeeds; {}",
        log.context()
    );
    assert!(right.registry_names().await.contains(ACCOUNT));
}

// -----------------------------------------------------------------------------
// Resuming a pending enrollment (an approval after `enroll` stopped waiting)
// -----------------------------------------------------------------------------

/// `b`'s saved pending enrollment (`vault/pending-enrollment.json`), if any.
fn saved_pending(b: &Host) -> Option<Value> {
    let path = b.credentials_dir().join("vault").join("pending-enrollment.json");
    let text = std::fs::read_to_string(path).ok()?;
    Some(serde_json::from_str(&text).expect("the pending enrollment is JSON"))
}

/// Run `device enroll` on `b` to completion with `wait` seconds and `b`'s own
/// passphrase (or `passphrase` when given).
fn enroll_once(b: &Host, wait: &str, passphrase: Option<&str>, log: &TestLog) -> Output {
    let args = [
        "credentials",
        "device",
        "enroll",
        "--server",
        RELAY_NAME,
        "--device-name",
        "device-b",
        "--wait",
        wait,
    ];
    let mut cmd = b.ah_with(&args, passphrase.is_none());
    if let Some(passphrase) = passphrase {
        cmd.env("AH_VAULT_PASSPHRASE", passphrase);
    }
    b.run(
        cmd,
        &format!("device enroll --wait {wait}"),
        None,
        log,
        true,
    )
}

/// The relay's pending requests, as `a` lists them.
fn relay_pending(a: &Host, log: &TestLog) -> Vec<Value> {
    a.must_json(
        &[
            "credentials",
            "--json",
            "device",
            "pending",
            "--server",
            RELAY_NAME,
        ],
        log,
    )["pending"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// Enroll times out: the request stays on the relay and on the joining host,
/// sealed under its passphrase. The approval then happens with nothing waiting,
/// and the next `device enroll` finishes with the saved keypair (the joined
/// device is the one that was approved). A wrong passphrase opens nothing and
/// drops nothing (G2, `specs/Self-Hosted-Fleet.md` § 3.6.1).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_enroll_resumes_after_timeout_and_later_approval() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("enroll-resume");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let b = Host::new("device-b", PASS_B);
    b.register_relay_for(&a, &log);

    let timed_out = enroll_once(&b, "2", None, &log);
    assert!(!timed_out.status.success(), "nothing approved it in time");
    let stderr = String::from_utf8_lossy(&timed_out.stderr);
    assert!(
        stderr.contains("stays on the server") && stderr.contains("enroll` here again"),
        "the timeout says the request is kept and how to finish: {stderr}"
    );
    assert!(
        !ah_vault::Vault::open(b.credentials_dir()).is_initialized(),
        "no vault before the approval"
    );
    let saved = saved_pending(&b).expect("the request is saved on the joining host");
    let request_id = saved["request"]["id"].as_str().expect("request id").to_string();
    {
        use std::os::unix::fs::PermissionsExt as _;
        let vault_dir = b.credentials_dir().join("vault");
        let file = vault_dir.join("pending-enrollment.json");
        let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode(&file), 0o600, "the saved request is owner-only");
        assert_eq!(mode(&vault_dir), 0o700, "in the owner-only vault directory");
        let text = std::fs::read_to_string(&file).expect("read saved request");
        assert!(!text.contains(PASS_B), "the passphrase is not stored");
        assert!(
            saved["wrapped_x25519_secret"].as_str().is_some_and(|s| !s.is_empty())
                && saved["wrapped_ed25519_seed"].as_str().is_some_and(|s| !s.is_empty()),
            "the private half is stored wrapped"
        );
    }
    let pending = relay_pending(&a, &log);
    assert_eq!(
        pending.len(),
        1,
        "the timeout keeps the request on the relay: {pending:?}"
    );
    let fingerprint = pending[0]["fingerprint"].as_str().expect("fingerprint").to_string();

    // A run with another passphrase cannot open the saved keypair and drops nothing.
    let wrong = enroll_once(&b, "2", Some("not-the-passphrase-it-was-saved-with"), &log);
    assert!(!wrong.status.success());
    assert!(
        String::from_utf8_lossy(&wrong.stderr).contains("could not open the pending enrollment"),
        "the refusal says why: {}",
        String::from_utf8_lossy(&wrong.stderr)
    );
    assert!(saved_pending(&b).is_some(), "the saved request is kept");
    assert_eq!(relay_pending(&a, &log).len(), 1, "and so is the relay's");

    // The approval happens while nothing on the joining host is waiting.
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    let resumed = enroll_once(&b, "60", None, &log);
    assert!(
        resumed.status.success(),
        "the next enroll finishes the approved request; {}",
        log.context()
    );
    let vault = ah_vault::Vault::open(b.credentials_dir());
    assert!(vault.is_initialized(), "the host joined the vault");
    assert_eq!(
        vault.read_this_device().expect("this device").id,
        request_id,
        "it joined as the device that was approved, with the saved keypair"
    );
    assert!(saved_pending(&b).is_none(), "the saved request is removed");
    assert!(
        relay_pending(&a, &log).is_empty(),
        "and the relay entry is removed"
    );
    assert!(b.registry_names().await.contains(ACCOUNT), "and it pulled");
}

/// A saved request the relay no longer has is dropped with a clear message:
/// one that expired (the relay keeps a request for an hour) and one that was
/// removed on the server (an approver withdrawing it). Nothing is joined.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_enroll_drops_a_saved_request_gone_from_the_server() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("enroll-gone");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let b = Host::new("device-b", PASS_B);
    b.register_relay_for(&a, &log);

    // Expired: the relay's copy is made older than its one-hour lifetime.
    assert!(!enroll_once(&b, "2", None, &log).status.success());
    let id = saved_pending(&b).expect("saved")["request"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let entry = Relay::find_file(relay.enrollments_dir.path(), &format!("{id}.json"))
        .expect("the relay stores the request");
    let mut stored: Value =
        serde_json::from_str(&std::fs::read_to_string(&entry).expect("read entry")).expect("json");
    stored["created_at_ms"] = Value::from(chrono::Utc::now().timestamp_millis() - 2 * 3_600_000);
    std::fs::write(&entry, stored.to_string()).expect("age the relay entry");
    let expired = enroll_once(&b, "2", None, &log);
    assert!(!expired.status.success());
    let stderr = String::from_utf8_lossy(&expired.stderr);
    assert!(
        stderr.contains("no longer on the server") && stderr.contains("saved request was deleted"),
        "the expiry is explained: {stderr}"
    );
    assert!(saved_pending(&b).is_none(), "the saved request is dropped");
    assert!(!ah_vault::Vault::open(b.credentials_dir()).is_initialized());

    // Removed on the server: a new request (the next run posts one), withdrawn.
    assert!(!enroll_once(&b, "2", None, &log).status.success());
    let id = saved_pending(&b).expect("a new request is saved")["request"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let response = reqwest::Client::new()
        .delete(format!("{}/api/v1/vault/enrollments/{id}", relay.url()))
        .header("authorization", format!("ApiKey {}", relay.api_key))
        .send()
        .await
        .expect("DELETE enrollment");
    assert!(response.status().is_success(), "{}", response.status());
    let removed = enroll_once(&b, "2", None, &log);
    assert!(!removed.status.success());
    assert!(
        String::from_utf8_lossy(&removed.stderr).contains("no longer on the server"),
        "the removal is explained: {}",
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(saved_pending(&b).is_none(), "the saved request is dropped");
    assert!(!ah_vault::Vault::open(b.credentials_dir()).is_initialized());
    assert!(relay_pending(&a, &log).is_empty());
}

/// Copy `from`'s `vault/umk.json` (only that file) into `to`: a host that
/// received the vault key by hand, the way a proxy host was set up before
/// decision Q49.
fn copy_umk(from: &Host, to: &Host) {
    let vault_dir = to.credentials_dir().join("vault");
    std::fs::create_dir_all(&vault_dir).expect("mkdir the copied vault");
    std::fs::copy(
        from.credentials_dir().join("vault").join("umk.json"),
        vault_dir.join("umk.json"),
    )
    .expect("copy umk.json");
}

/// Decision Q49 (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § The proxy
/// host's vault device): a host whose vault came as a copied `umk.json` was
/// refused by `device enroll` ("already has a vault") and so could never
/// become the vault device custody needs. Now it enrolls into the vault it
/// holds like a new host: an enrolled device approves it by fingerprint, it
/// gets a device record of its own (the one `serve-remote` names in the proxy
/// store marker), the approving device's roster lists it (what a `push`
/// handover needs), and the copied key file is replaced by its own wrapping
/// under its own passphrase. A host holding a copy of another vault is
/// refused when the grant arrives, and keeps its copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_host_with_a_copied_vault_enrolls_as_a_device() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("copied-umk-enroll");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;

    let b = Host::new("device-b", PASS_B);
    copy_umk(&a, &b);
    let copied = ah_vault::Vault::open(b.credentials_dir());
    assert!(
        copied.is_initialized() && !copied.is_device(),
        "a copied umk.json is a vault but not a device"
    );
    assert!(
        ah_credentials::held::this_host_device_id(&b.credentials_config()).is_none(),
        "a copy has no device id for the proxy store to name"
    );

    let joined = enroll_through_relay(&a, &b, &log);
    assert!(
        joined.status.success(),
        "a host holding a copy of the vault enrolls; {}",
        log.context()
    );
    let vault = ah_vault::Vault::open(b.credentials_dir());
    assert!(vault.is_device(), "the host is a device now");
    let device_id = ah_credentials::held::this_host_device_id(&b.credentials_config())
        .expect("the device id a proxy store marker names");
    let roster = a.must_json(&["credentials", "--json", "device", "list"], &log);
    assert!(
        roster["devices"]
            .as_array()
            .is_some_and(|devices| devices.iter().any(|d| d["id"] == device_id.as_str())),
        "the approving device's roster lists the new device: {roster}"
    );
    {
        let mut vault = ah_vault::Vault::open(b.credentials_dir());
        assert!(
            vault.unlock(PASS_A).is_err(),
            "the copied key file was replaced"
        );
        vault.unlock(PASS_B).expect("the host's own passphrase opens the vault");
    }
    // Self-Hosted-Fleet.md §3.2.2: the copy is moved aside, never deleted.
    let displaced: Vec<PathBuf> = std::fs::read_dir(b.credentials_dir().join("vault/displaced"))
        .expect("the copy was moved under vault/displaced/")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .collect();
    assert!(
        displaced.len() == 1 && displaced[0].join("umk.json").is_file(),
        "the copied umk.json is kept in one backup directory: {displaced:?}; {}",
        log.context()
    );
    assert!(
        b.registry_names().await.contains(ACCOUNT),
        "the enrolled host pulled the vault's accounts"
    );

    // A copy of another vault: the grant of this vault is refused and the
    // copy is left as it was.
    let stranger_dir = tempfile::tempdir().expect("stranger vault dir");
    let stranger = Host::at(
        "stranger",
        "stranger-passphrase",
        stranger_dir.path().join("home"),
    );
    {
        let mut vault = ah_vault::Vault::open(stranger.credentials_dir());
        vault
            .create_first_device("stranger-passphrase", "stranger")
            .expect("another vault");
    }
    let c = Host::new("device-c", PASS_B);
    copy_umk(&stranger, &c);
    let copied_umk =
        std::fs::read(c.credentials_dir().join("vault").join("umk.json")).expect("read the copy");
    c.register_relay_for(&a, &log);
    let mut child = spawn_enroll(&c, &[], &log);
    let fingerprint = wait_for_pending_fingerprint(&a, &log);
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    let refused = wait_for_exit(&mut child, Duration::from_secs(120), &log);
    assert!(
        !refused.status.success(),
        "a grant of another vault than the copy is refused; {}",
        log.context()
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("this host holds the vault"),
        "the refusal names the vault the host holds; {}",
        log.context()
    );
    assert!(!ah_vault::Vault::open(c.credentials_dir()).is_device());
    assert_eq!(
        std::fs::read(c.credentials_dir().join("vault").join("umk.json")).expect("read"),
        copied_umk,
        "the copy is unchanged"
    );
}

/// Names of the accounts in `host`'s registry, as `name/agent` labels.
async fn registry_labels(host: &Host) -> BTreeSet<String> {
    ah_credentials::storage::load_registry(&host.credentials_config())
        .await
        .map(|r| r.accounts.iter().map(|a| format!("{}/{}", a.name, a.agent.cli_arg())).collect())
        .unwrap_or_default()
}

/// The daemon's background pass (`sync::run_background_pass`), called directly
/// against the real relay with device B's real vault: it materializes what it
/// pulls, retries a materialization that did not stick, applies a deletion
/// tombstone, only moves ciphertext while the vault is locked (materializing
/// when a later pass can open it), and changes nothing the second time it runs
/// (G9a, G9c).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_background_pass_materializes_retries_and_applies_tombstones() {
    let _env = env_snapshot::EnvSnapshot::take();
    use ah_cli::credentials::sync::run_background_pass;
    use ah_vault_sync_client::{VaultSyncClient, VaultSyncTransport};

    let log = TestLog::new("background-pass");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let b = Host::new("device-b", PASS_B);
    let enrolled = enroll_through_relay(&a, &b, &log);
    assert!(
        enrolled.status.success(),
        "enroll failed; {}",
        log.context()
    );
    assert!(
        registry_labels(&b).await.contains("fleet/claude"),
        "B pulled the first account"
    );

    let client = VaultSyncClient::new(
        VaultSyncTransport::from_url_api_key(relay.url(), &relay.api_key).expect("relay transport"),
    );
    let config = b.credentials_config();
    let second_id = ah_vault::object_id("second", "claude");
    let unlocked_pass = || async {
        let mut vault = ah_vault::Vault::open(b.credentials_dir());
        vault.unlock(PASS_B).expect("B unlocks with its own passphrase");
        let report = run_background_pass(&client, &config, &mut vault, Some(PASS_B))
            .await
            .expect("the background pass");
        vault.lock();
        report
    };

    // --- a new account on A reaches B's registry in one pass -------------------------
    a.mint_setup_token("second", SETUP_TOKEN_2, &log);
    a.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    let pass = unlocked_pass().await;
    assert!(
        pass.sync.pulled.contains(&second_id),
        "the object was pulled: {:?}",
        pass.sync.pulled
    );
    assert!(
        pass.bridge.materialized.contains(&"second/claude".to_string()),
        "the pulled account was written into the registry: {:?}",
        pass.bridge.materialized
    );
    assert!(registry_labels(&b).await.contains("second/claude"));

    // --- a pass with nothing new changes nothing ---------------------------------------
    let registry_before =
        std::fs::read(b.credentials_dir().join("accounts.toml")).expect("registry file");
    let again = unlocked_pass().await;
    assert!(
        again.sync.pulled.is_empty(),
        "nothing new to pull: {:?}",
        again.sync.pulled
    );
    assert!(
        again.bridge.materialized.is_empty() && again.bridge.removed.is_empty(),
        "an idempotent pass rewrites nothing: {:?} {:?}",
        again.bridge.materialized,
        again.bridge.removed
    );
    assert_eq!(
        registry_before,
        std::fs::read(b.credentials_dir().join("accounts.toml")).expect("registry file"),
        "the registry is byte-identical after a no-op pass"
    );

    // --- a materialization that did not stick is retried -------------------------------
    // The sync ledger already says "synced"; the registry lost the entry (as after a
    // failed write). Nothing is pulled, yet the next pass writes it again.
    let registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    let lost = registry.find_account("second").cloned().expect("second is registered");
    ah_cli::credentials::vault_bridge::remove_local_account(&config, &lost)
        .await
        .expect("drop the registry entry");
    assert!(!registry_labels(&b).await.contains("second/claude"));
    let retry = unlocked_pass().await;
    assert!(
        retry.sync.pulled.is_empty(),
        "the ledger is current: {:?}",
        retry.sync.pulled
    );
    assert!(
        retry.bridge.materialized.contains(&"second/claude".to_string()),
        "the pass re-applied the envelope it had already pulled: {:?}",
        retry.bridge.materialized
    );
    assert!(registry_labels(&b).await.contains("second/claude"));

    // --- a locked vault moves ciphertext and materializes nothing -------------------------
    a.mint_setup_token("third", SETUP_TOKEN, &log);
    a.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    {
        let mut locked = ah_vault::Vault::open(b.credentials_dir());
        let report = run_background_pass(&client, &config, &mut locked, None)
            .await
            .expect("a locked pass still syncs");
        assert!(
            report.sync.pulled.contains(&ah_vault::object_id("third", "claude")),
            "the ciphertext was installed: {:?}",
            report.sync.pulled
        );
        assert!(
            report.bridge.materialized.is_empty(),
            "nothing can be opened while locked"
        );
    }
    assert!(
        !registry_labels(&b).await.contains("third/claude"),
        "no account without the vault key"
    );
    let later = unlocked_pass().await;
    assert!(
        later.bridge.materialized.contains(&"third/claude".to_string()),
        "the next unlocked pass materializes what the locked one installed: {:?}",
        later.bridge.materialized
    );

    // --- a deletion tombstone is applied, once ---------------------------------------------
    let removed = a.must_json(&["credentials", "--json", "remove", "second"], &log);
    assert_eq!(removed["vault_removal"], "tombstoned", "{removed}");
    a.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    let pass = unlocked_pass().await;
    assert!(
        pass.bridge.removed.contains(&"second/claude".to_string()),
        "the tombstone removed B's copy: {:?}",
        pass.bridge.removed
    );
    let labels = registry_labels(&b).await;
    assert!(!labels.contains("second/claude"), "{labels:?}");
    assert!(
        labels.contains("fleet/claude") && labels.contains("third/claude"),
        "only the removed account went: {labels:?}"
    );
    let once_more = unlocked_pass().await;
    assert!(
        once_more.bridge.removed.is_empty() && once_more.bridge.materialized.is_empty(),
        "the tombstone does not resurrect the account on the next pass: {:?} {:?}",
        once_more.bridge.removed,
        once_more.bridge.materialized
    );
    assert!(!registry_labels(&b).await.contains("second/claude"));
}

/// The edges of a removal: a rotating login the sync policy never seals is
/// still recorded in the vault, as a held entry with no secret (the vault is
/// the account registry, VAR-AREQ1, `specs/Vault-Account-Credentials.md`), so
/// its removal is a tombstone that reaches every device; and a removal made
/// while the vault is locked is recorded in `pending-removals.json`
/// (owner-only, no credential) and sealed by the next unlocked push (G9c).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_removal_edges_unsealed_account_and_locked_vault() {
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("removal-edges");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;

    // A rotating login that was not opted in to sync is skipped by the policy: it is
    // never sealed.
    let config = a.credentials_config();
    let mut local = ah_credentials::Account::new(
        "local-only".to_string(),
        ah_credentials::AgentSoftware::Claude,
    );
    local.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    ah_credentials::storage::write_account_credentials(
        &config,
        &local,
        &serde_json::json!({ "claudeAiOauth": { "accessToken": "invented-access", "refreshToken": "invented-refresh" } }),
        None,
        None,
    )
    .await
    .expect("write the local-only credential");
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.add_account(local.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("save registry");
    let local_id = ah_vault::object_id("local-only", "claude");
    let pushed = a.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );
    let row = outcome(&pushed, "local-only/claude");
    assert!(
        matches!(row["status"].as_str(), Some("skipped" | "refused")),
        "the policy keeps it local: {row}"
    );
    let held = local_envelope(&a, &local_id);
    assert!(
        held["tombstone"] == true
            && held["credential"].is_null()
            && !contains_bytes(held.to_string().as_bytes(), b"invented-refresh"),
        "only its held entry, with no secret, is in the vault: {held}"
    );

    let removed = a.must_json(&["credentials", "--json", "remove", "local-only"], &log);
    assert_eq!(removed["vault_removal"], "tombstoned", "{removed}");
    let pushed = a.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );
    assert!(
        string_set(&pushed["pushed"]).contains(&local_id),
        "the removal is uploaded: {pushed}"
    );
    let removal = local_envelope(&a, &local_id);
    assert!(
        removal["tombstone"] == true
            && removal["deleted_at"].is_string()
            && removal["entry"]["state"] == "removed",
        "the held entry became a deletion tombstone: {removal}"
    );

    // A removal while the vault is locked is recorded, not lost.
    let fleet_id = ah_vault::object_id(ACCOUNT, "claude");
    let locked = a.run(
        a.ah_with(&["credentials", "--json", "remove", ACCOUNT], false),
        "remove with the vault locked",
        None,
        &log,
        false,
    );
    assert!(
        locked.status.success(),
        "the removal itself succeeds; {}",
        log.context()
    );
    let report: Value = serde_json::from_slice(&locked.stdout).expect("remove --json");
    assert_eq!(report["vault_removal"], "pending", "{report}");
    assert!(!a.registry_names().await.contains(ACCOUNT));
    let pending_path = a.credentials_dir().join("pending-removals.json");
    let pending = std::fs::read(&pending_path).expect("pending-removals.json exists");
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&pending_path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the pending ledger is owner-only");
    }
    assert!(
        !contains_bytes(&pending, SETUP_TOKEN.as_bytes())
            && !contains_bytes(&pending, b"CLAUDE_CODE_OAUTH_TOKEN"),
        "the pending ledger carries no credential"
    );
    assert!(
        local_envelope(&a, &fleet_id)["tombstone"] != true,
        "nothing is sealed while the vault is locked"
    );
    let pushed = a.must_json(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );
    assert!(
        string_set(&pushed["pushed"]).contains(&fleet_id),
        "the next unlocked push uploads the tombstone: {pushed}"
    );
    assert!(local_envelope(&a, &fleet_id)["tombstone"] == true);
    assert!(!pending_path.exists(), "the ledger is cleared once sealed");
}

// =============================================================================
// Launcher projection to a remote executor (Self-Hosted-Fleet M7)
// =============================================================================

/// Every regular file under `dir` (recursively), as bytes.
fn all_files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // A socket or a symlink is not a stored document.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                walk(&path, out);
            } else if meta.is_file() {
                if let Ok(bytes) = std::fs::read(&path) {
                    out.push((path, bytes));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// A session started from a client machine and placed on a remote executor
/// (a real hub process and a real enrolled-executor daemon on this machine)
/// receives the Claude setup token by launcher projection:
///
/// * the agent the executor starts sees `CLAUDE_CODE_OAUTH_TOKEN` and a blank
///   `ANTHROPIC_API_KEY` although the client's environment carries an ambient
///   API key;
/// * the token was sealed on the client for the executor's vault device: not
///   one byte under the hub's `AH_HOME` (its database and write-ahead log, the
///   vault object and enrollment relays, its logs) contains the token or the
///   vault passphrases, while the sealed projection does ride the placed
///   command through the hub's database;
/// * the placement is refused before any task exists when no executor is named
///   or the account is unknown (the refusals for an executor that is not a vault
///   device and for an account that is not a Claude setup-token account are
///   unit-tested: `vault_device_from_features`, `ProjectionPayload::for_account`);
/// * the hub's session and session-list answers, and every file under its home,
///   carry no `agentHarbor.credentialProjection` label.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn test_remote_session_gets_projected_setup_token() -> anyhow::Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    use anyhow::Context as _;
    let mut hub_log = HubLog::create(
        "fleet-credentials-m7",
        "test_remote_session_gets_projected_setup_token",
    )?;
    let log = TestLog::new("projection");
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = tmp.path();
    let hub = Hub::new(root.join("hub-home"), "hub-m7")?;
    let mut server = hub.start(&[], &mut hub_log, "hub start").await?;

    // The user's own machine: a vault, a setup-token account, the hub in its
    // server catalog.
    let client = Host::new("client", PASS_A);
    client.must(&["credentials", "init", "--device-name", "client"], &log);
    client.mint_setup_token(ACCOUNT, SETUP_TOKEN, &log);
    client.register_server(&hub.rest_base(), &hub.api_key, &log);

    // The executor machine becomes a device of the same vault (G2) BEFORE its
    // daemon starts, so the daemon advertises its vault device.
    let executor_host = ExecutorHost::under(root, "m7-exec")?;
    let executor_vault = Host::at("executor", PASS_B, executor_host.home.clone());
    let enrolled = enroll_through_relay(&client, &executor_vault, &log);
    assert!(
        enrolled.status.success(),
        "the executor's device enroll failed; {}",
        log.context()
    );

    // The stand-in agent: records what its environment holds, then exits 0.
    let bin_dir = root.join("m7-exec").join("bin");
    std::fs::create_dir_all(&bin_dir)?;
    let marker = root.join("m7-exec.ran");
    let agent = bin_dir.join("claude");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\n\
             {{\n\
             echo \"oauth=${{CLAUDE_CODE_OAUTH_TOKEN-<unset>}}\"\n\
             echo \"vault_passphrase_set=${{AH_VAULT_PASSPHRASE+1}}\"\n\
             if [ \"${{ANTHROPIC_API_KEY+set}}\" = set ]; then echo \"api_key_set=1\"; echo \"api_key=${{ANTHROPIC_API_KEY}}\"; else echo \"api_key_set=0\"; fi\n\
             }} >> '{}'\n\
             exit 0\n",
            marker.display()
        ),
    )?;
    let mut path = std::ffi::OsString::from(bin_dir.as_os_str());
    if let Some(inherited) = std::env::var_os("PATH") {
        path.push(":");
        path.push(inherited);
    }
    let (bootstrap, executor_id) = hub.mint_token("m7-exec").await?;
    let token_file = root.join("m7-exec.token");
    std::fs::write(&token_file, format!("{bootstrap}\n"))?;
    executor_host.enroll_install(&hub, &token_file, &hub_log)?;
    let manifest = root.join("m7-exec.features.yaml");
    let _daemon = executor_host.spawn_daemon(
        &mut hub_log,
        "enrollment-agent-m7-exec",
        &[
            ("PATH", path),
            ("AH_EXECUTOR_FEATURES_MANIFEST", manifest.into_os_string()),
            // The executor opens projections with the passphrase of ITS vault.
            ("AH_VAULT_PASSPHRASE", PASS_B.into()),
            // The executor serves session workspaces from the test directory.
            ("AH_EXECUTOR_WORKSPACE_ROOTS", root.as_os_str().to_owned()),
        ],
    )?;
    wait_for_connection(&hub.db_path, &executor_id, None, 0, &mut hub_log).await?;

    // --- refusals before any task exists ------------------------------------------
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let sessions_before = session_count(&hub.db_path).await?;
    let start = |extra: &[&str], launch_log: &TestLog| {
        let mut args = vec![
            "agent",
            "start",
            "--agent",
            "claude",
            "--server",
            RELAY_NAME,
            "--non-interactive",
            "--output-format",
            "json",
            "--prompt",
            "Self-Hosted-Fleet M7 projection probe",
            "--cwd",
        ];
        let workspace = workspace.to_string_lossy().to_string();
        args.push(&workspace);
        args.extend_from_slice(extra);
        let mut cmd = client.ah(&args);
        // An ambient API key on the client must not shadow the projected token.
        cmd.env("ANTHROPIC_API_KEY", "sk-ant-api03-FLEET-M7-AMBIENT-KEY")
            .current_dir(&workspace);
        client.run(cmd, "agent start", None, launch_log, true)
    };
    let no_executor = start(&["--account", ACCOUNT, "--requires", "os.linux"], &log);
    assert!(
        !no_executor.status.success(),
        "a projection needs a named executor"
    );
    assert!(
        String::from_utf8_lossy(&no_executor.stderr).contains("--executor"),
        "the refusal names --executor: {}",
        String::from_utf8_lossy(&no_executor.stderr)
    );
    let unknown = start(
        &["--account", "no-such-account", "--executor", &executor_id],
        &log,
    );
    assert!(!unknown.status.success(), "an unknown account is refused");
    assert_eq!(
        session_count(&hub.db_path).await?,
        sessions_before,
        "no task was created by a refusal"
    );

    // --- the projected launch ----------------------------------------------------------
    let launched = start(&["--account", ACCOUNT, "--executor", &executor_id], &log);
    assert!(
        launched.status.success(),
        "the projected launch failed: {}; {}",
        String::from_utf8_lossy(&launched.stderr),
        log.context()
    );
    let response: Value = serde_json::from_slice(&launched.stdout).context("CreateTaskResponse")?;
    let session_id = response["session_ids"]
        .as_array()
        .or_else(|| response["sessionIds"].as_array())
        .and_then(|ids| ids.first())
        .and_then(Value::as_str)
        .context("a session id")?
        .to_string();

    // The executor ran the stand-in agent, which saw the projected credential.
    let deadline = Instant::now() + Duration::from_secs(240);
    let seen = loop {
        let text = std::fs::read_to_string(&marker).unwrap_or_default();
        if text.contains("api_key_set=") {
            break text;
        }
        let pool = server_db(&hub.db_path).await?;
        let status: Option<(String,)> = sqlx::query_as("SELECT status FROM sessions WHERE id = ?")
            .bind(&session_id)
            .fetch_optional(&pool)
            .await?;
        if status.as_ref().is_some_and(|s| s.0 == "failed") {
            // The run ended without the agent recording: say why (session log events
            // carry the executor's refusal, never a credential).
            let events: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT kind, payload FROM session_events WHERE session_id = ? ORDER BY seq",
            )
            .bind(&session_id)
            .fetch_all(&pool)
            .await?;
            pool.close().await;
            anyhow::bail!(
                "the placed session failed before the agent ran: {events:?}; {}",
                log.context()
            );
        }
        pool.close().await;
        anyhow::ensure!(
            Instant::now() < deadline,
            "the executor never ran the placed session; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let lines: Vec<&str> = seen.lines().collect();
    assert!(
        lines.contains(&format!("oauth={SETUP_TOKEN}").as_str()),
        "the placed session saw CLAUDE_CODE_OAUTH_TOKEN; {}",
        log.context()
    );
    assert!(
        lines.contains(&"api_key_set=1") && lines.contains(&"api_key="),
        "ANTHROPIC_API_KEY is blanked, not inherited from the client; {}",
        log.context()
    );
    // The executor daemon needs the vault passphrase to open the envelope; the
    // agent it starts (which runs model-chosen commands) must not inherit it.
    assert!(
        lines.contains(&"vault_passphrase_set="),
        "the agent process does not inherit AH_VAULT_PASSPHRASE; {}",
        log.context()
    );
    let placed_on = {
        let pool = server_db(&hub.db_path).await?;
        let row: Option<(String,)> = sqlx::query_as(
            "SELECT executor_id FROM hosted_executor_assignments WHERE session_id = ?",
        )
        .bind(&session_id)
        .fetch_optional(&pool)
        .await?;
        pool.close().await;
        row.map(|r| r.0)
    };
    assert_eq!(
        placed_on.as_deref(),
        Some(executor_id.as_str()),
        "the hub placed the session on the executor"
    );

    // Let the run finish before the hub is inspected and stopped.
    let deadline = Instant::now() + Duration::from_secs(240);
    loop {
        let pool = server_db(&hub.db_path).await?;
        let status: Option<(String,)> = sqlx::query_as("SELECT status FROM sessions WHERE id = ?")
            .bind(&session_id)
            .fetch_optional(&pool)
            .await?;
        pool.close().await;
        if status.as_ref().is_some_and(|s| s.0 == "completed") {
            break;
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "the placed session never completed ({status:?}); {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // --- the server strips the label: no API surface echoes the envelope -------------------
    // The projection label is ciphertext addressed to the executor, not task
    // metadata: the session and the session list the hub serves must not carry it.
    for path in [
        format!("/api/v1/sessions/{session_id}"),
        "/api/v1/sessions".to_string(),
    ] {
        let body = reqwest::Client::new()
            .get(format!("{}{path}", hub.rest_base()))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("ApiKey {}", hub.api_key),
            )
            .send()
            .await?
            .text()
            .await?;
        assert!(
            body.contains(&session_id),
            "{path} answered with the session it was asked about; {}",
            log.context()
        );
        assert!(
            !body.contains("credentialProjection") && !body.contains("envelope"),
            "{path} echoed the sealed projection label; {}",
            log.context()
        );
    }

    // --- the hub holds only ciphertext -----------------------------------------------------
    server.stop();
    let files = all_files_under(&hub.ah_home);
    assert!(!files.is_empty(), "the hub stored something to inspect");
    let mut projection_traveled = false;
    // The envelope rides the command hex-encoded (and its sealed part is hex inside
    // that), so a projection that was not actually encrypted would show the token as
    // hex or hex-of-hex, not as raw bytes: look for all three spellings.
    let hex = |text: &str| text.bytes().map(|b| format!("{b:02x}")).collect::<String>();
    let token_hex = hex(SETUP_TOKEN);
    let token_hex_hex = hex(&token_hex);
    for (path, bytes) in &files {
        for secret in [
            SETUP_TOKEN,
            PASS_A,
            PASS_B,
            token_hex.as_str(),
            token_hex_hex.as_str(),
        ] {
            assert!(
                !contains_bytes(bytes, secret.as_bytes()),
                "the hub stored a plaintext secret in {}; {}",
                path.display(),
                log.context()
            );
        }
        // The label the client sent is removed before anything is stored: it is
        // never persisted with the task's or the session's labels.
        assert!(
            !contains_bytes(bytes, b"agentHarbor.credentialProjection"),
            "the hub persisted the projection label in {}; {}",
            path.display(),
            log.context()
        );
        if contains_bytes(bytes, b"credential_projection") {
            projection_traveled = true;
        }
    }
    assert!(
        projection_traveled,
        "the sealed projection rode the placed command through the hub's database; {}",
        log.context()
    );
    // The client never wrote the token anywhere on the executor side either.
    for (path, bytes) in all_files_under(&executor_host.home) {
        if path.ends_with("credentials/accounts.toml") {
            continue;
        }
        assert!(
            !contains_bytes(&bytes, SETUP_TOKEN.as_bytes()),
            "the executor host stored the token at {} (it must hold it only in the agent's environment)",
            path.display()
        );
    }
    drop(_daemon);
    Ok(())
}

/// How many sessions the hub holds.
async fn session_count(db_path: &Path) -> anyhow::Result<i64> {
    let pool = server_db(db_path).await?;
    let (count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sessions").fetch_one(&pool).await?;
    pool.close().await;
    Ok(count)
}

// =============================================================================
// HL10: a pulled account launches with the host HOME and in an isolated HOME
// =============================================================================

/// An account the daemon's background pass materialized; never `pull`ed.
const SYNCED_ACCOUNT: &str = "synced";

/// Stops the per-user daemon a launch may have started under `AH_HOME` (its
/// `server.pid`) however the test ends, so no `ah daemon serve` outlives the
/// device directory it serves.
struct DaemonStop(PathBuf);

impl Drop for DaemonStop {
    fn drop(&mut self) {
        let pid = std::fs::read_to_string(self.0.join("server.pid"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.get("pid").and_then(Value::as_i64));
        if let Some(pid) = pid {
            let _ = Command::new("kill")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// A device's `ah daemon serve`, started by the test and killed (and reaped)
/// when dropped, however the test ends.
struct SyncDaemon {
    child: Child,
    /// The daemon's log file (`AH_LOG_FILE`, at `info`).
    log: PathBuf,
}

impl Drop for SyncDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Host {
    /// Start this host's daemon in the foreground (the production
    /// `ah daemon serve`, with the vault passphrase in its environment as a
    /// headless device supplies it), with a one-second background-sync
    /// interval (`AH_VAULT_SYNC_INTERVAL_SECS`) so the test does not wait the
    /// default five minutes. Its PID file, control socket and log live in the
    /// host's directory; the REST, ACP and recording listeners are off because
    /// background sync needs none of them.
    fn spawn_sync_daemon(&self, log: &TestLog) -> SyncDaemon {
        let daemon_log = self.home.join("sync-daemon.log");
        let sockets = self.home.join("sockets");
        std::fs::create_dir_all(&sockets).expect("mkdir sockets");
        let pid_file = self.home.join("sync-daemon.pid").to_string_lossy().into_owned();
        let control = sockets.join("sync-daemon.sock").to_string_lossy().into_owned();
        let mut cmd = self.ah_with(
            &[
                "daemon",
                "serve",
                "--no-rest",
                "--no-acp",
                "--no-recording",
                "--pid-file",
                &pid_file,
                "--control-sock",
                &control,
            ],
            true,
        );
        cmd.env("AH_VAULT_SYNC_INTERVAL_SECS", "1")
            .env("AH_SOCKET_DIR", &sockets)
            .env("AH_LOG_FILE", &daemon_log)
            .env("AH_LOG_LEVEL", "info")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().expect("spawn ah daemon serve");
        log.record(format!(
            "== [{}] ah daemon serve: pid {}",
            self.name,
            child.id()
        ));
        SyncDaemon {
            child,
            log: daemon_log,
        }
    }
}

/// What the stand-in agent of one direct launch reported.
struct DirectLaunch {
    output: Output,
    /// `oauth=…`, `api_key=…` and `home=…` lines, empty when the agent never ran.
    seen: Vec<String>,
}

impl DirectLaunch {
    fn saw(&self, line: &str) -> bool {
        self.seen.iter().any(|l| l == line)
    }
}

impl Host {
    /// The unsandboxed direct launch the `ai --ah-lite` wrapper composes
    /// (`ah claude --no-sandbox --working-copy in-place --fs-snapshots disable
    /// --home-isolation <mode> --account <name>`), one-shot, with a stand-in
    /// Claude that records the credential and the HOME it was given.
    ///
    /// Recording (`--no-record`) and request capture (`--no-monitoring`) are
    /// off: with capture on, Claude is handed a placeholder and the capture
    /// proxy presents the stored credential, so the agent's environment would
    /// no longer show which credential the launch read. Neither changes how
    /// the account is resolved or read from the registry.
    fn launch_direct(
        &self,
        home_isolation: &str,
        account: &str,
        unlocked: bool,
        log: &TestLog,
    ) -> DirectLaunch {
        let work = self.home.join("work");
        std::fs::create_dir_all(&work).expect("mkdir work");
        init_git_repo(&work);
        let observed = self.home.join("observed-direct-env.txt");
        let _ = std::fs::remove_file(&observed);
        let agent = self.home.join("fake-claude-direct");
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
                 {{\n\
                 echo \"oauth=${{CLAUDE_CODE_OAUTH_TOKEN:-<unset>}}\"\n\
                 echo \"api_key=${{ANTHROPIC_API_KEY:-<empty>}}\"\n\
                 echo \"home=$HOME\"\n\
                 }} > \"{}\" 2>&1\n\
                 echo OK\n\
                 exit 0\n",
                observed.display()
            ),
        )
        .expect("write the stand-in agent");
        let mut cmd = self.ah_with(
            &[
                "claude",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--fs-snapshots",
                "disable",
                "--home-isolation",
                home_isolation,
                "--account",
                account,
                "--no-record",
                "--no-monitoring",
                "--",
                "-p",
                "report the environment",
            ],
            unlocked,
        );
        cmd.current_dir(&work)
            .env("AH_CLAUDE_BINARY", &agent)
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("AH_SOCKET_DIR", self.home.join("sockets"))
            // A host environment variable must not decide the answer.
            .env("ANTHROPIC_API_KEY", "sk-ant-api03-HL10-AMBIENT-KEY")
            .env("AH_LOG_LEVEL", "error")
            .env_remove("TMUX");
        let output = self.run(
            cmd,
            &format!("ah claude --home-isolation {home_isolation} --account {account}"),
            None,
            log,
            true,
        );
        let seen = std::fs::read_to_string(&observed)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
        DirectLaunch { output, seen }
    }
}

/// Host-Home Launch Composition **HL10**: an account pushed from one device
/// and received on a second launches with an explicit `--account` in the
/// host-home direct launch (`--home-isolation host`) and in an isolated HOME,
/// through a real `ah server start` process as the relay:
///
/// * a plaintext account the second device received by `device enroll`'s pull;
/// * an account encrypted at rest on its origin, with the vault unlocked
///   (`AH_VAULT_PASSPHRASE`), and refused with the unlock remedy named when
///   the vault is locked, before the agent starts;
/// * an account known only through the background pass of the second
///   device's own `ah daemon serve`, which syncs with the relay by the catalog
///   entry's API key (no `ah login` session) and is never asked to `pull`;
///
/// and the host-home launches leave the host's own Claude configuration
/// without the stored credential.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(env)]
async fn e2e_pulled_account_launches_with_host_home() -> anyhow::Result<()> {
    let _env = env_snapshot::EnvSnapshot::take();
    use anyhow::Context as _;

    let mut hub_log = HubLog::create(
        "fleet-credentials-m7",
        "e2e_pulled_account_launches_with_host_home",
    )?;
    let log = TestLog::new("host-home");
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = Hub::new(tmp.path().join("hub-home"), "hub-hl10")?;
    let mut server = hub.start(&[], &mut hub_log, "hub start").await?;

    // --- device A: a plaintext and an encrypted-at-rest account, pushed ----------------
    let a = Host::new("device-a", PASS_A);
    let _daemon_a = DaemonStop(a.home.clone());
    a.must(&["credentials", "init", "--device-name", "device-a"], &log);
    a.mint_setup_token(ACCOUNT, SETUP_TOKEN, &log);
    add_encrypted_account(&a, ENCRYPTED_ACCOUNT, ENCRYPTED_TOKEN, PASS_A).await;
    a.register_server(&hub.rest_base(), &hub.api_key, &log);
    a.must(
        &["credentials", "--json", "push", "--server", RELAY_NAME],
        &log,
    );

    // --- device B joins the vault; its enroll pulls both accounts ---------------------
    let b = Host::new("device-b", PASS_B);
    let _daemon_b = DaemonStop(b.home.clone());
    let enrolled = enroll_through_relay(&a, &b, &log);
    assert!(
        enrolled.status.success(),
        "device enroll failed; {}",
        log.context()
    );
    let names = b.registry_names().await;
    assert!(
        names.contains(ACCOUNT) && names.contains(ENCRYPTED_ACCOUNT),
        "pulled: {names:?}"
    );

    // --- an account B learns only from the daemon's background pass ------------------
    a.mint_setup_token(SYNCED_ACCOUNT, SETUP_TOKEN_2, &log);
    a.must(&["credentials", "push", "--server", RELAY_NAME], &log);
    assert!(
        !b.registry_names().await.contains(SYNCED_ACCOUNT),
        "B has not received the new account yet"
    );
    // B's own daemon syncs: it is a vault device whose only credential for
    // the relay is the catalog entry's API key (no `ah login` session), and
    // its background pass materializes the account without any `pull`
    // (Self-Hosted-Fleet.md § 3.6.2).
    assert!(
        !ah_cli::login::session::SessionStore::path_in(&b.credentials_dir()).exists(),
        "B holds no login session: the API key is its only credential"
    );
    {
        let daemon = b.spawn_sync_daemon(&log);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !b.registry_names().await.contains(SYNCED_ACCOUNT) {
            if Instant::now() >= deadline {
                // The daemon log lives in B's temporary home, which is gone
                // by the time anyone reads the failure, so quote its end.
                let text = std::fs::read_to_string(&daemon.log).unwrap_or_default();
                let tail: Vec<&str> = text.lines().rev().take(40).collect();
                let tail: Vec<&str> = tail.into_iter().rev().collect();
                panic!(
                    "B's daemon did not sync the account on its own within 30 s; daemon log {} ends:\n{}\n{}",
                    daemon.log.display(),
                    tail.join("\n"),
                    log.context()
                );
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let daemon_log = std::fs::read_to_string(&daemon.log).unwrap_or_default();
        assert!(
            daemon_log.contains("starting daemon background credential sync")
                && daemon_log.contains("api-key"),
            "the daemon started sync with the API key: {}",
            daemon.log.display()
        );
        assert!(
            !daemon_log.contains(&hub.api_key),
            "the daemon log never carries the API key"
        );
    }

    let home_line = format!("home={}", b.home.display());
    for mode in ["host", "isolated"] {
        // The plaintext accounts are ordinary registry accounts: they launch
        // with the vault locked.
        for (account, token) in [(ACCOUNT, SETUP_TOKEN), (SYNCED_ACCOUNT, SETUP_TOKEN_2)] {
            let launch = b.launch_direct(mode, account, false, &log);
            assert!(
                launch.output.status.success(),
                "{mode}: the launch with {account} failed; {}",
                log.context()
            );
            assert!(
                launch.saw(&format!("oauth={token}")),
                "{mode}: the agent was given {account}'s token; {}",
                log.context()
            );
            assert!(
                launch.saw("api_key=<empty>"),
                "{mode}: an ambient ANTHROPIC_API_KEY is blanked; {}",
                log.context()
            );
            assert_eq!(
                launch.saw(&home_line),
                mode == "host",
                "{mode}: the agent runs with the caller's HOME only in host mode; {}",
                log.context()
            );
        }

        // The encrypted-at-rest account launches through the unlocked vault ...
        let launch = b.launch_direct(mode, ENCRYPTED_ACCOUNT, true, &log);
        assert!(
            launch.output.status.success(),
            "{mode}: the launch with the encrypted account failed; {}",
            log.context()
        );
        assert!(
            launch.saw(&format!("oauth={ENCRYPTED_TOKEN}")),
            "{mode}: the encrypted account launched through the vault; {}",
            log.context()
        );
        // ... and with the vault locked it is refused, naming the remedy,
        // before the agent starts.
        let launch = b.launch_direct(mode, ENCRYPTED_ACCOUNT, false, &log);
        assert!(
            !launch.output.status.success(),
            "{mode}: a locked vault cannot supply an encrypted account"
        );
        assert!(launch.seen.is_empty(), "{mode}: the agent never started");
        let stderr = String::from_utf8_lossy(&launch.output.stderr);
        assert!(
            stderr.contains("unlock") && stderr.contains("AH_VAULT_PASSPHRASE"),
            "{mode}: the failure names the unlock remedy: {stderr}"
        );

        if mode == "host" {
            // The stored credentials were projected, not written into the
            // caller's HOME (HL5).
            for (path, bytes) in all_files_under(&b.home.join(".claude")).into_iter().chain(
                all_files_under(&b.home).into_iter().filter(|(p, _)| {
                    p.parent() == Some(b.home.as_path())
                        && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".claude"))
                }),
            ) {
                for token in [SETUP_TOKEN, SETUP_TOKEN_2, ENCRYPTED_TOKEN] {
                    assert!(
                        !contains_bytes(&bytes, token.as_bytes()),
                        "a host-home launch wrote a stored credential to {}",
                        path.display()
                    );
                }
            }
        }
    }

    server.stop();
    Ok(())
}

// =============================================================================
// Declared vault join through the per-user daemon (Self-Hosted-Fleet.md §3.2.2)
// =============================================================================

/// The catalog name the declaration uses.
const DECLARED_NAME: &str = "hub";

/// The declarations the daemon of `host` reads: `[servers.hub]` naming the
/// relay with an API key file, `join_vault = true`, and `extra` keys. The
/// returned value carries the daemon's authority, as `FleetContext::for_daemon`
/// gives it; a second call is a restarted daemon (no remembered schedule).
fn declared_join(
    host: &Host,
    relay: &Relay,
    extra: serde_json::Value,
) -> ah_cli::fleet::declared::DeclaredEnrollments {
    let key_file = host.home.join("declared-hub.key");
    std::fs::write(&key_file, format!("{}\n", relay.api_key)).expect("write the key file");
    let mut entry = serde_json::json!({
        "url": relay.url(),
        "auth_mode": "api_key",
        "api_key_file": key_file,
        "join_vault": true,
        "device_name": host.name,
    });
    if let (Some(entry), Some(extra)) = (entry.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            entry.insert(key.clone(), value.clone());
        }
    }
    let declared = ah_cli::fleet::declared::DeclaredEnrollments::from_resolved(
        &serde_json::json!({ "servers": { DECLARED_NAME: entry } }),
    );
    assert!(
        declared.vault_join.is_some() && declared.vault_join_errors.is_empty(),
        "{declared:?}"
    );
    declared.with_exchange(host.credentials_dir())
}

/// One daemon pass of the declared join, run now (as a start or a poke runs
/// it), with `host`'s passphrase as `AH_VAULT_PASSPHRASE_FILE` supplies it.
async fn join_pass(
    declared: &ah_cli::fleet::declared::DeclaredEnrollments,
    host: &Host,
    log: &TestLog,
) -> ah_cli::fleet::vault_join::VaultJoinOutcome {
    let file = host.home.join("vault-passphrase");
    std::fs::write(&file, format!("{}\n", host.passphrase)).expect("write the passphrase file");
    let passphrase = ah_vault::passphrase_or_reason(None, Some(file.into_os_string()));
    // Boxed, so that the test's own future stays small on the test thread.
    let outcome = Box::pin(declared.run_vault_join_with(passphrase, true)).await;
    log.record(format!(
        "== [{}] declared join pass: {outcome:?}",
        host.name
    ));
    outcome
}

/// The status record the pass left for `ah login status`.
fn join_status(host: &Host) -> ah_cli::fleet::vault_join::VaultJoinStatus {
    ah_cli::fleet::vault_join::read_status(&host.credentials_dir())
        .expect("the declared join wrote its status record")
}

/// The declared join, pass by pass: the first pass posts a request and
/// records its fingerprint, which `ah login status` shows (text and JSON) with
/// the command to run on a trusted device; the next pass resumes it rather than
/// posting another; when the relay drops it (expired, or removed) a pass posts
/// a new one with a new fingerprint; after the approval on device A the next
/// pass joins and pulls the vault's account; a further pass, and a restarted
/// daemon's first, do nothing (no request, the relay holds none). No
/// passphrase reaches the status record.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_declared_vault_join_posts_waits_joins_and_settles() {
    use ah_cli::fleet::vault_join::{VaultJoinOutcome, VaultJoinState};
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("declared-join");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let b = Host::new("device-b", PASS_B);
    let declared = declared_join(&b, &relay, serde_json::json!({}));

    // First pass: a request is posted and recorded; nothing of a vault yet.
    let first = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Pending {
            fingerprint,
            posted: true,
            replaced_expired: false,
            ..
        } => fingerprint,
        other => panic!(
            "the first pass posts a request: {other:?}; {}",
            log.context()
        ),
    };
    assert!(!ah_vault::Vault::open(b.credentials_dir()).is_initialized());
    let status = join_status(&b);
    assert_eq!(status.state, VaultJoinState::Pending, "{status:?}");
    assert_eq!(
        status.request.as_ref().map(|r| r.fingerprint.as_str()),
        Some(first.as_str())
    );
    let pending = relay_pending(&a, &log);
    assert_eq!(pending.len(), 1, "one request on the relay: {pending:?}");
    assert_eq!(pending[0]["fingerprint"], first.as_str());
    assert_eq!(pending[0]["name"], "device-b");

    // `ah login status` shows the fingerprint and the command, without the daemon.
    let text = b.must(&["login", "status"], &log);
    assert!(
        text.contains(&first) && text.contains(&format!("ah credentials device approve {first}")),
        "login status shows the fingerprint to approve: {text}"
    );
    let rows = b.must_json(&["login", "status", "--json"], &log);
    let row = rows
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row.get("vault_join").is_some()))
        .unwrap_or_else(|| panic!("a vault_join element: {rows}"));
    assert_eq!(row["vault_join"]["state"], "pending", "{row}");
    assert_eq!(row["vault_join"]["request"]["fingerprint"], first.as_str());
    assert_eq!(
        row["vault_join"]["approve_command"],
        format!("ah credentials device approve {first}")
    );

    // Second pass: resumed, not re-posted.
    match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Pending {
            fingerprint,
            posted: false,
            ..
        } => assert_eq!(fingerprint, first),
        other => panic!("the second pass resumes: {other:?}; {}", log.context()),
    }
    assert_eq!(relay_pending(&a, &log).len(), 1, "no second request");

    // The relay drops the request: the next pass posts a new one.
    let transport =
        ah_vault_sync_client::VaultSyncTransport::from_url_api_key(relay.url(), &relay.api_key)
            .expect("relay transport");
    let request_id = saved_pending(&b).expect("saved request")["request"]["id"]
        .as_str()
        .expect("request id")
        .to_string();
    transport.delete_enrollment(&request_id).await.expect("drop the request");
    let second = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Pending {
            fingerprint,
            replaced_expired: true,
            ..
        } => fingerprint,
        other => panic!(
            "a dropped request is replaced: {other:?}; {}",
            log.context()
        ),
    };
    assert_ne!(second, first, "a new request has a new fingerprint");
    assert_eq!(
        join_status(&b).request.map(|r| r.fingerprint),
        Some(second.clone())
    );

    // The approval on the trusted device, then the next pass joins and pulls.
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &second,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Joined {
            pull_error: None,
            moved_aside: None,
            ..
        } => {}
        other => panic!(
            "the pass after the approval joins: {other:?}; {}",
            log.context()
        ),
    }
    let vault = ah_vault::Vault::open(b.credentials_dir());
    assert!(vault.is_device());
    assert!(vault.opens_as_this_device(PASS_B).expect("read the vault"));
    assert!(saved_pending(&b).is_none(), "the saved request is consumed");
    assert!(
        b.registry_names().await.contains(ACCOUNT),
        "the join pulled the vault's account; {}",
        log.context()
    );
    let status = join_status(&b);
    assert_eq!(status.state, VaultJoinState::Joined, "{status:?}");
    assert_eq!(status.pulled, Some(true));
    let text = b.must(&["login", "status"], &log);
    assert!(text.contains("joined the vault"), "{text}");

    // Settled: a further pass does nothing, and so does a restarted daemon's.
    assert_eq!(
        join_pass(&declared, &b, &log).await,
        VaultJoinOutcome::NotDue
    );
    let restarted = declared_join(&b, &relay, serde_json::json!({}));
    assert_eq!(
        join_pass(&restarted, &b, &log).await,
        VaultJoinOutcome::AlreadyJoined
    );
    assert!(relay_pending(&a, &log).is_empty(), "no new request");
    assert!(saved_pending(&b).is_none());

    let record =
        std::fs::read_to_string(ah_cli::fleet::vault_join::status_path(&b.credentials_dir()))
            .expect("read the status record");
    for secret in [PASS_B, relay.api_key.as_str()] {
        assert!(!record.contains(secret), "the status record holds a secret");
    }
}

/// A host whose `umk.json` is a symlink into a secrets mount holding a copy of
/// the vault: the declared join pins itself to the copy's vault and leaves the
/// copy in place while the request waits; after the approval the link is moved
/// aside (kept, its target untouched), this device's own vault is written, and
/// the account is pulled. A host holding a copy of another vault has the grant
/// of this one refused, and keeps its copy.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_declared_vault_join_moves_a_shared_copy_aside() {
    use ah_cli::fleet::vault_join::{VaultJoinOutcome, VaultJoinState};
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("declared-join-copy");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let vault_a = ah_vault::Vault::open(a.credentials_dir())
        .vault_fingerprint()
        .expect("A's vault fingerprint");

    /// `host`'s `vault/umk.json` as a symlink to a copy of `from`'s in a
    /// "secrets mount" of its own; returns the link's target.
    fn symlinked_copy(from: &Path, host: &Host) -> PathBuf {
        let secrets = host.home.join("secrets");
        std::fs::create_dir_all(&secrets).expect("mkdir secrets");
        let target = secrets.join("umk.json");
        std::fs::copy(from.join("vault").join("umk.json"), &target).expect("copy umk.json");
        let vault_dir = host.credentials_dir().join("vault");
        std::fs::create_dir_all(&vault_dir).expect("mkdir vault");
        std::os::unix::fs::symlink(&target, vault_dir.join("umk.json")).expect("symlink");
        target
    }

    let b = Host::new("device-b", PASS_B);
    let target = symlinked_copy(&a.credentials_dir(), &b);
    let target_bytes = std::fs::read(&target).expect("read the target");
    let declared = declared_join(&b, &relay, serde_json::json!({}));
    let fingerprint = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Pending { fingerprint, .. } => fingerprint,
        other => panic!(
            "a copy-holding host posts a request: {other:?}; {}",
            log.context()
        ),
    };
    let link = b.credentials_dir().join("vault").join("umk.json");
    assert!(
        std::fs::symlink_metadata(&link).expect("stat").file_type().is_symlink(),
        "nothing moves before the approval"
    );
    let pin = saved_pending(&b).expect("saved request")["expect_vault_fingerprint"]
        .as_str()
        .map(str::to_string);
    assert_eq!(
        pin.as_deref(),
        Some(vault_a.digest_hex.as_str()),
        "pinned to the copy"
    );

    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    let moved = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Joined {
            moved_aside: Some(moved),
            pull_error: None,
            vault_fingerprint,
            ..
        } => {
            assert_eq!(vault_fingerprint, vault_a.short);
            moved
        }
        other => panic!(
            "the approved copy-holder joins: {other:?}; {}",
            log.context()
        ),
    };
    let moved_link = moved.join("umk.json");
    assert!(
        std::fs::symlink_metadata(&moved_link).expect("stat").file_type().is_symlink(),
        "the link itself was moved aside; {}",
        log.context()
    );
    assert_eq!(std::fs::read_link(&moved_link).expect("readlink"), target);
    assert_eq!(
        std::fs::read(&target).expect("read"),
        target_bytes,
        "target untouched"
    );
    assert!(
        std::fs::symlink_metadata(&link).expect("stat").file_type().is_file(),
        "this device's own umk.json is a regular file"
    );
    assert!(
        ah_vault::Vault::open(b.credentials_dir())
            .opens_as_this_device(PASS_B)
            .expect("read")
    );
    assert!(b.registry_names().await.contains(ACCOUNT));
    let status = join_status(&b);
    assert_eq!(status.moved_aside.as_deref(), Some(moved.as_path()));
    assert!(status.status_line().contains("moved aside"), "{status:?}");

    // A copy of another vault: A's grant is refused, the copy stays.
    let stranger_dir = tempfile::tempdir().expect("stranger dir");
    let stranger = stranger_dir.path().join("credentials");
    ah_vault::Vault::open(&stranger)
        .create_first_device("stranger-passphrase", "stranger")
        .expect("another vault");
    let c = Host::new("device-c", PASS_B);
    let c_target = symlinked_copy(&stranger, &c);
    let declared_c = declared_join(&c, &relay, serde_json::json!({}));
    let fingerprint = match join_pass(&declared_c, &c, &log).await {
        VaultJoinOutcome::Pending { fingerprint, .. } => fingerprint,
        other => panic!("C posts a request: {other:?}; {}", log.context()),
    };
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    match join_pass(&declared_c, &c, &log).await {
        VaultJoinOutcome::Failed(message) => assert!(
            message.contains("not the expected one") || message.contains("this host holds"),
            "{message}"
        ),
        other => panic!(
            "a grant of another vault is refused: {other:?}; {}",
            log.context()
        ),
    }
    let c_link = c.credentials_dir().join("vault").join("umk.json");
    assert_eq!(std::fs::read_link(&c_link).expect("still a link"), c_target);
    assert!(!c.credentials_dir().join("vault").join("displaced").exists());
    assert!(!ah_vault::Vault::open(c.credentials_dir()).is_device());
    assert_eq!(join_status(&c).state, VaultJoinState::Error);
}

/// A declaration without a usable passphrase is a recorded error naming the
/// passphrase file, never its contents, and posts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_declared_vault_join_without_a_passphrase_records_the_error() {
    use ah_cli::fleet::vault_join::{VaultJoinOutcome, VaultJoinState};
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("declared-join-no-passphrase");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let b = Host::new("device-b", PASS_B);
    let declared = declared_join(&b, &relay, serde_json::json!({}));

    let missing = b.home.join("absent-vault-passphrase");
    let outcome = declared
        .run_vault_join_with(
            ah_vault::passphrase_or_reason(None, Some(missing.clone().into_os_string())),
            true,
        )
        .await;
    log.record(format!("missing file: {outcome:?}"));
    let VaultJoinOutcome::Failed(message) = outcome else {
        panic!(
            "a missing passphrase file is an error: {outcome:?}; {}",
            log.context()
        );
    };
    assert!(
        message.contains(&missing.display().to_string()),
        "{message}"
    );
    assert!(message.contains("AH_VAULT_PASSPHRASE_FILE"), "{message}");
    let status = join_status(&b);
    assert_eq!(status.state, VaultJoinState::Error);
    assert!(status.last_error.as_deref().is_some_and(|e| e.contains("cannot be read")));

    // An empty file: named, and nothing of it quoted; still nothing posted.
    let empty = b.home.join("empty-vault-passphrase");
    std::fs::write(&empty, "\n").expect("write");
    let outcome = declared
        .run_vault_join_with(
            ah_vault::passphrase_or_reason(None, Some(empty.clone().into_os_string())),
            true,
        )
        .await;
    assert!(
        matches!(&outcome, VaultJoinOutcome::Failed(m) if m.contains("holds no passphrase")),
        "{outcome:?}"
    );
    assert!(relay_pending(&a, &log).is_empty(), "nothing was posted");
    assert!(saved_pending(&b).is_none());
    let text = b.must(&["login", "status"], &log);
    assert!(
        text.contains("vault join") && text.contains("error"),
        "{text}"
    );
}

/// A host on which a whole vault directory of another device was deployed
/// (its `this-device.json` included), which the configured passphrase does not
/// open as this device's own: the declared join pins itself to that vault,
/// posts its request beside it (the plain save refuses a host that has a
/// `this-device.json`), and after the approval moves every membership file
/// aside into one directory and joins as a device of its own. A host whose
/// `vault/` directory is itself a symlink is refused before anything is
/// posted, so nothing is written through it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_declared_vault_join_replaces_a_foreign_device_vault() {
    use ah_cli::fleet::vault_join::{VaultJoinOutcome, VaultJoinState};
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("declared-join-foreign-device");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    let vault_a = ah_vault::Vault::open(a.credentials_dir())
        .vault_fingerprint()
        .expect("A's vault fingerprint");

    let b = Host::new("device-b", PASS_B);
    copy_dir(
        &a.credentials_dir().join("vault"),
        &b.credentials_dir().join("vault"),
    );
    let a_device = std::fs::read(a.credentials_dir().join("vault/this-device.json"))
        .expect("read A's this-device.json");
    assert!(ah_vault::Vault::open(b.credentials_dir()).is_device());
    let declared = declared_join(&b, &relay, serde_json::json!({}));
    let fingerprint = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Pending {
            fingerprint,
            posted: true,
            ..
        } => fingerprint,
        other => panic!(
            "a host holding a foreign device vault posts a request: {other:?}; {}",
            log.context()
        ),
    };
    assert_eq!(
        saved_pending(&b).expect("saved request")["expect_vault_fingerprint"].as_str(),
        Some(vault_a.digest_hex.as_str()),
        "pinned to the vault the host holds"
    );
    assert_eq!(
        std::fs::read(b.credentials_dir().join("vault/this-device.json")).expect("read"),
        a_device,
        "nothing moves before the approval"
    );

    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    let moved = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Joined {
            moved_aside: Some(moved),
            pull_error: None,
            ..
        } => moved,
        other => panic!(
            "the approved host joins and moves the foreign vault aside: {other:?}; {}",
            log.context()
        ),
    };
    for name in ["umk.json", "this-device.json", "devices.json"] {
        assert!(
            moved.join(name).is_file(),
            "{name} was moved aside; {}",
            log.context()
        );
    }
    assert_eq!(
        std::fs::read(moved.join("this-device.json")).expect("read"),
        a_device
    );
    let vault = ah_vault::Vault::open(b.credentials_dir());
    assert!(vault.opens_as_this_device(PASS_B).expect("read the vault"));
    assert_eq!(join_status(&b).state, VaultJoinState::Joined);
    assert!(b.registry_names().await.contains(ACCOUNT));

    // A symlinked `vault/` directory holding a copy: refused before posting.
    #[cfg(unix)]
    {
        let c = Host::new("device-c", PASS_B);
        let shared = c.home.join("shared-vault");
        std::fs::create_dir_all(&shared).expect("mkdir shared");
        std::fs::copy(
            a.credentials_dir().join("vault/umk.json"),
            shared.join("umk.json"),
        )
        .expect("copy umk.json");
        std::fs::create_dir_all(c.credentials_dir()).expect("mkdir credentials");
        std::os::unix::fs::symlink(&shared, c.credentials_dir().join("vault"))
            .expect("symlink the vault directory");
        let pending_before = relay_pending(&a, &log).len();
        let declared_c = declared_join(&c, &relay, serde_json::json!({}));
        match join_pass(&declared_c, &c, &log).await {
            VaultJoinOutcome::Failed(message) => {
                assert!(message.contains("is a symlink"), "{message}");
            }
            other => panic!(
                "a symlinked vault directory is refused: {other:?}; {}",
                log.context()
            ),
        }
        assert_eq!(
            relay_pending(&a, &log).len(),
            pending_before,
            "nothing posted"
        );
        let mut entries: Vec<String> = std::fs::read_dir(&shared)
            .expect("read shared")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        // The status record is the only file the pass writes, and it lands in
        // the link's target like any `vault/` file the host writes; the
        // membership files are untouched and nothing was moved or saved.
        entries.retain(|name| name != ah_cli::fleet::vault_join::STATUS_FILE);
        assert_eq!(entries, vec!["umk.json".to_string()], "{}", log.context());
    }
}

/// `host`'s `vault/` as a copy of the vault directory under `from` (its
/// `this-device.json`, `devices.json`, `objects/`, `sync-state.toml`) whose
/// `umk.json` is a symlink into a "secrets mount" that no longer carries it:
/// what a secrets manager leaves when it stops deploying a linked vault key.
/// Returns the link's (missing) target.
#[cfg(unix)]
fn vault_with_a_dangling_key(from: &Path, host: &Host) -> PathBuf {
    let vault_dir = host.credentials_dir().join("vault");
    copy_dir(&from.join("vault"), &vault_dir);
    std::fs::remove_file(vault_dir.join("umk.json")).expect("remove the copied umk.json");
    let target = host.home.join("secrets-mount").join("vault").join("umk.json");
    std::os::unix::fs::symlink(&target, vault_dir.join("umk.json")).expect("symlink");
    target
}

/// Invite one throwaway device into the vault under `credentials` (unlocked
/// with `passphrase`), so that its roster carries the vault identity's
/// signature, as the roster of any vault with a second device does.
#[cfg(unix)]
fn invite_a_device(credentials: &Path, passphrase: &str) {
    let mut vault = ah_vault::Vault::open(credentials);
    if !vault.is_unlocked() {
        vault.unlock(passphrase).expect("unlock the inviting vault");
    }
    let request = ah_vault::new_enrollment_request(&ah_vault::generate_device(), "device-x");
    vault
        .approve_enrollment(&request, &request.computed_fingerprint())
        .expect("invite a device");
    vault.lock();
}

/// The reported state of a host the operator declared once: its vault key was
/// deployed as a symlink into a secrets mount, the deployment stopped deploying
/// it, and the link dangles while `this-device.json`, `devices.json`,
/// `objects/` and `sync-state.toml` stay. Before the fix every pass failed
/// with "the vault key file ... cannot be read" and never posted a request.
///
/// Now the first pass posts a request pinned by the roster (the vault identity
/// signed its invited devices), and `ah login status` shows the dangling link
/// and the pin. After the approval on device A the next pass joins A's vault:
/// the link (as the link) and the membership files are in
/// `vault/displaced/<stamp>/`, the link's missing target was never created,
/// the objects stay, and the account is pulled; the next passes do nothing. A
/// host whose keyless roster is another vault's has A's grant refused with
/// nothing moved; one whose roster pins nothing posts an unpinned request,
/// says so, and says so again once joined.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(env)]
async fn test_declared_vault_join_from_a_dangling_vault_key_link() {
    use ah_cli::fleet::vault_join::{VaultJoinOutcome, VaultJoinState};
    let _env = env_snapshot::EnvSnapshot::take();
    let log = TestLog::new("declared-join-dangling-key");
    let relay = Relay::start().await;
    let a = device_a_with_account(&relay, &log).await;
    invite_a_device(&a.credentials_dir(), PASS_A);
    let vault_a = ah_vault::Vault::open(a.credentials_dir())
        .vault_fingerprint()
        .expect("A's vault fingerprint");

    let b = Host::new("device-b", PASS_B);
    let target = vault_with_a_dangling_key(&a.credentials_dir(), &b);
    let vault_dir = b.credentials_dir().join("vault");
    let link = vault_dir.join("umk.json");
    let objects_before: BTreeSet<String> = std::fs::read_dir(vault_dir.join("objects"))
        .expect("the copy has objects/")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!objects_before.is_empty(), "the copy holds sealed objects");
    let declared = declared_join(&b, &relay, serde_json::json!({}));

    // First pass: a request, pinned by the roster; nothing of the host's vault moves.
    let fingerprint = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Pending {
            fingerprint,
            posted: true,
            pinned: true,
            held_key_missing: true,
            ..
        } => fingerprint,
        other => panic!(
            "a host whose vault key link dangles posts a pinned request: {other:?}; {}",
            log.context()
        ),
    };
    let saved = saved_pending(&b).expect("saved request");
    assert_eq!(
        saved["expect_vault_signed_devices"].as_array().map(Vec::len),
        Some(1),
        "pinned by the invited device of the roster: {saved}"
    );
    assert!(
        std::fs::symlink_metadata(&link).expect("stat").file_type().is_symlink(),
        "the link stays until the approval"
    );
    assert!(!vault_dir.join("displaced").exists(), "nothing moved yet");
    let status = join_status(&b);
    assert_eq!(status.state, VaultJoinState::Pending, "{status:?}");
    assert_eq!(status.held_key_dangling.as_deref(), Some(link.as_path()));
    assert_eq!(status.pinned_to_held_roster, Some(1));
    assert!(!status.unpinned, "{status:?}");
    let text = b.must(&["login", "status"], &log);
    assert!(
        text.contains(&fingerprint)
            && text.contains("dangling symlink")
            && text.contains("pinned to the vault that signed the 1 invited device(s)"),
        "login status shows the dangling key and the pin: {text}"
    );

    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    let moved = match join_pass(&declared, &b, &log).await {
        VaultJoinOutcome::Joined {
            moved_aside: Some(moved),
            pull_error: None,
            vault_fingerprint,
            ..
        } => {
            assert_eq!(vault_fingerprint, vault_a.short);
            moved
        }
        other => panic!(
            "the approved host joins A's vault: {other:?}; {}",
            log.context()
        ),
    };
    assert!(
        moved.starts_with(vault_dir.join("displaced")),
        "{}",
        log.context()
    );
    let moved_link = moved.join("umk.json");
    assert!(
        std::fs::symlink_metadata(&moved_link).expect("stat").file_type().is_symlink(),
        "the link itself was moved aside; {}",
        log.context()
    );
    assert_eq!(std::fs::read_link(&moved_link).expect("readlink"), target);
    assert!(
        std::fs::symlink_metadata(&target).is_err() && !b.home.join("secrets-mount").exists(),
        "the link's target was never created; {}",
        log.context()
    );
    for name in ["this-device.json", "devices.json"] {
        assert!(
            moved.join(name).is_file(),
            "{name} was moved aside; {}",
            log.context()
        );
    }
    assert!(
        std::fs::symlink_metadata(&link).expect("stat").file_type().is_file(),
        "this device's own umk.json is a regular file"
    );
    let objects_after: BTreeSet<String> = std::fs::read_dir(vault_dir.join("objects"))
        .expect("objects/ stays")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        objects_after.is_superset(&objects_before),
        "the objects stay"
    );
    assert!(
        ah_vault::Vault::open(b.credentials_dir())
            .opens_as_this_device(PASS_B)
            .expect("read the joined vault")
    );
    assert!(b.registry_names().await.contains(ACCOUNT));
    let status = join_status(&b);
    assert_eq!(status.state, VaultJoinState::Joined, "{status:?}");
    assert!(
        !status.unpinned && status.held_key_dangling.is_none(),
        "{status:?}"
    );

    // Settled: nothing more, and nothing for a restarted daemon either.
    assert_eq!(
        join_pass(&declared, &b, &log).await,
        VaultJoinOutcome::NotDue
    );
    let restarted = declared_join(&b, &relay, serde_json::json!({}));
    assert_eq!(
        join_pass(&restarted, &b, &log).await,
        VaultJoinOutcome::AlreadyJoined
    );
    assert!(relay_pending(&a, &log).is_empty(), "no new request");
    assert!(!target.exists(), "still no target");

    // A keyless roster of another vault: A's grant is refused, nothing moves.
    let stranger_dir = tempfile::tempdir().expect("stranger dir");
    let stranger = stranger_dir.path().join("credentials");
    ah_vault::Vault::open(&stranger)
        .create_first_device("stranger-passphrase", "stranger")
        .expect("another vault");
    invite_a_device(&stranger, "stranger-passphrase");
    let c = Host::new("device-c", PASS_B);
    let c_target = vault_with_a_dangling_key(&stranger, &c);
    let declared_c = declared_join(&c, &relay, serde_json::json!({}));
    let fingerprint = match join_pass(&declared_c, &c, &log).await {
        VaultJoinOutcome::Pending {
            fingerprint,
            pinned: true,
            ..
        } => fingerprint,
        other => panic!("C posts a pinned request: {other:?}; {}", log.context()),
    };
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    match join_pass(&declared_c, &c, &log).await {
        VaultJoinOutcome::Failed(message) => assert!(
            message.contains("did not sign the devices of the vault this host held"),
            "{message}"
        ),
        other => panic!(
            "a grant of another vault than the roster's is refused: {other:?}; {}",
            log.context()
        ),
    }
    let c_vault = c.credentials_dir().join("vault");
    assert_eq!(
        std::fs::read_link(c_vault.join("umk.json")).expect("still a link"),
        c_target
    );
    assert!(!c_vault.join("displaced").exists(), "nothing was moved");
    assert!(
        saved_pending(&c).is_none(),
        "the refused request is dropped"
    );
    assert_eq!(join_status(&c).state, VaultJoinState::Error);

    // A keyless roster with only a first device: joinable, but not pinned.
    let lone_dir = tempfile::tempdir().expect("lone dir");
    let lone = lone_dir.path().join("credentials");
    ah_vault::Vault::open(&lone)
        .create_first_device("lone-passphrase", "lone")
        .expect("a vault with one device");
    let d = Host::new("device-d", PASS_B);
    vault_with_a_dangling_key(&lone, &d);
    let declared_d = declared_join(&d, &relay, serde_json::json!({}));
    let fingerprint = match join_pass(&declared_d, &d, &log).await {
        VaultJoinOutcome::Pending {
            fingerprint,
            pinned: false,
            held_key_missing: true,
            ..
        } => fingerprint,
        other => panic!("D posts an unpinned request: {other:?}; {}", log.context()),
    };
    let status = join_status(&d);
    assert!(
        status.unpinned && status.pinned_to_held_roster.is_none(),
        "{status:?}"
    );
    let text = d.must(&["login", "status"], &log);
    assert!(
        text.contains("NOT pinned to a vault") && text.contains("dangling symlink"),
        "{text}"
    );
    a.must(
        &[
            "credentials",
            "device",
            "approve",
            &fingerprint,
            "--server",
            RELAY_NAME,
        ],
        &log,
    );
    match join_pass(&declared_d, &d, &log).await {
        VaultJoinOutcome::Joined {
            moved_aside: Some(_),
            ..
        } => {}
        other => panic!("D joins unpinned: {other:?}; {}", log.context()),
    }
    let line = join_status(&d).status_line();
    assert!(
        line.contains(&format!(
            "joined without a vault pin: compare the vault fingerprint {}",
            vault_a.short
        )),
        "{line}"
    );
}
