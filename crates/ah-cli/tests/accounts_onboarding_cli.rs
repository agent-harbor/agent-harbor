// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah accounts add|list|show|remove` for a key-shaped provider, and the
//! initial policy `--only`/`--scope`, run through the real `ah` binary
//! (`specs/Account-Onboarding.md` milestones OB3 and OB4, § "CLI: `ah
//! accounts`", § "Probe-then-seal" and § "Initial policy (`--only`)").
//!
//! The library under these verbs (`ah_credentials::onboarding`) has its own
//! tests; until these, no test had run the CLI over it, so the flag rules
//! (`--only` and `--scope` require each other), the secret's path (stdin,
//! never a flag), the `--json` objects and the exit status of a refusal were
//! type-checked only. Each test here runs the binary a user runs.
//!
//! Every test runs `ah` in a namespace of its own (`common/private_daemon.rs`:
//! `AH_HOME`, the sockets, the daemon database, `HOME` and the XDG
//! directories under one temporary directory), with `AH_DAEMON_INPROC` so that
//! no command starts a daemon. The registry and the sealed credential files
//! are the real files under that root, read back through `ah-credentials`'
//! own readers; the policy is read back from the user layer
//! (`$AH_HOME/config.toml`) through `config_core::account_policy_store`.
//!
//! # Mocks
//!
//! One: the provider. MiniMax's `coding_plan/remains` endpoint is served on
//! loopback by `ah-cred-test-server`, and the binary's MiniMax collector is
//! pointed at it with `AH_ACCOUNT_LIMITS_TEST_MINIMAX_BASE_URL`, which only a
//! `test-support` build honours and only for a loopback URL
//! (`ah_account_limits::api_collectors::daemon_base_url`). Justification:
//! provider responses are not ours, are rate-limited and change without
//! notice; the spec's § Verification names the provider endpoint as the only
//! mock. The private namespace also sets `LOOPBACK_ONLY_ENV`, so a binary
//! built without `test-support` fails to connect instead of reaching MiniMax.
//!
//! Every key and group id is an invented fixture; the key is a marker the
//! tests assert never reaches any output.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_account_limits::api_collectors::{BASE_URL_OVERRIDE_ENVS, MINIMAX_BASE_URL_OVERRIDE_ENV};
use ah_cred_test_server::usage::{UsageFixture, UsageReply, UsageScript};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::registry::AccountRegistry;
use ah_credentials::{AgentSoftware, CredentialsConfig};
use private_daemon::PrivateDaemon;
use serde_json::Value;

/// How long one `ah` command may take on a loaded host.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(150);
/// The invented MiniMax key: it must reach the seal and nothing else.
const KEY: &str = "OBCLIMARKER-minimax-key-5c2e";
/// The part of [`KEY`] an output is searched for.
const KEY_MARKER: &str = "OBCLIMARKER";
/// The invented MiniMax Group ID (not a secret).
const GROUP_ID: &str = "obcli-group-1";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// A retained per-test log; its path and size are printed when the test
/// fails.
struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!(
            "accounts-onboarding-cli-{name}-{}-{}.log",
            std::process::id(),
            now_ms()
        ));
        std::fs::write(&path, format!("test {name}\n")).expect("write log");
        Self { path }
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).expect("open log");
        writeln!(file, "{}", text.as_ref()).expect("append log");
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

/// A finished `ah` command.
#[derive(Debug)]
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    /// The one JSON value on stdout.
    #[track_caller]
    fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim()).unwrap_or_else(|error| {
            panic!(
                "stdout is not exactly one JSON value ({error}):\n{}",
                self.stdout
            )
        })
    }

    fn all(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }

    /// The key never reaches stdout or stderr, whatever the outcome.
    #[track_caller]
    fn assert_no_key(&self) {
        assert!(
            !self.all().contains(KEY_MARKER),
            "the key leaked into the output:\n{}",
            self.all()
        );
    }
}

/// The loopback MiniMax, counting its calls.
struct Provider {
    state: AppState,
    base_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    async fn start() -> Self {
        let state = AppState::new(ServerConfig::default());
        let (addr, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        Self {
            state,
            base_url: format!("http://{addr}"),
            task,
        }
    }

    fn minimax_calls(&self) -> u64 {
        self.state
            .usage_calls()
            .get(UsageFixture::Minimax.as_str())
            .copied()
            .unwrap_or(0)
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One device: a namespace of its own, whose MiniMax is `provider`.
struct Device {
    daemon: PrivateDaemon,
    provider_url: String,
    _root: tempfile::TempDir,
}

impl Device {
    fn new(prefix: &str, provider: &Provider) -> Self {
        // Short, under /tmp: socket paths must fit `SUN_LEN`.
        let root = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in("/tmp")
            .expect("create the namespace directory");
        for dir in ["h", "xdg-config", "xdg-state", "xdg-data", "xdg-cache"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("create a directory");
        }
        Self {
            daemon: PrivateDaemon::new(root.path()),
            provider_url: provider.base_url.clone(),
            _root: root,
        }
    }

    fn home(&self) -> &Path {
        self.daemon.home()
    }

    fn config(&self) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(self.home().to_path_buf()),
            ..CredentialsConfig::default()
        }
    }

    /// The user configuration layer `--scope user` writes.
    fn user_config(&self) -> PathBuf {
        self.home().join("config.toml")
    }

    /// `ah <args>` to completion, with `stdin` fed.
    async fn ah(&self, log: &TestLog, args: &[&str], stdin: Option<&str>) -> Run {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        self.daemon.configure(&mut command);
        let home = self.home();
        // Only MiniMax is served; every other provider stays unreachable.
        for variable in BASE_URL_OVERRIDE_ENVS {
            command.env_remove(variable);
        }
        command
            .env(MINIMAX_BASE_URL_OVERRIDE_ENV, &self.provider_url)
            .env("HOME", home.join("h"))
            .env("_AH_TEST_HOME", home.join("h"))
            .env("XDG_CONFIG_HOME", home.join("xdg-config"))
            .env("XDG_DATA_HOME", home.join("xdg-data"))
            .env("XDG_CACHE_HOME", home.join("xdg-cache"))
            .env("AH_DAEMON_INPROC", "1")
            .env_remove("AH_USER_CONFIG_LOCATION")
            .env_remove("AH_VAULT_PASSPHRASE")
            .env_remove("CREDENTIALS_DIRECTORY")
            .env_remove("RUST_LOG")
            .env_remove("AH_API_KEY")
            .env_remove("AH_API_KEY_FILE")
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut command = tokio::process::Command::from(command);
        command.kill_on_drop(true);
        let mut child = command.spawn().expect("spawn ah");
        if let Some(text) = stdin {
            use tokio::io::AsyncWriteExt as _;
            let mut pipe = child.stdin.take().expect("stdin");
            pipe.write_all(text.as_bytes()).await.expect("write stdin");
            drop(pipe);
        }
        let output = tokio::time::timeout(COMMAND_TIMEOUT, child.wait_with_output())
            .await
            .unwrap_or_else(|_| panic!("`ah {args:?}` did not finish"))
            .expect("wait for ah");
        let run = Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "$ ah {}\nexit: {:?}\n--- stdout\n{}--- stderr\n{}",
            args.join(" "),
            run.code,
            run.stdout,
            run.stderr
        ));
        run
    }

    /// The OpenCode accounts in the registry (where key-shaped accounts are
    /// sealed), by label.
    async fn opencode_labels(&self) -> Vec<String> {
        let registry = AccountRegistry::new(self.config());
        registry.load().await.expect("load the registry");
        let mut labels: Vec<String> = registry
            .all_accounts()
            .await
            .into_iter()
            .filter(|account| account.agent == AgentSoftware::Opencode)
            .map(|account| account.name)
            .collect();
        labels.sort();
        labels
    }

    /// The sealed payload of `opencode:<label>`.
    async fn sealed(&self, label: &str) -> Value {
        let config = self.config();
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.expect("load the registry");
        let account = registry
            .find_account_by_name_and_agent(label, &AgentSoftware::Opencode)
            .await
            .unwrap_or_else(|| panic!("opencode:{label} is registered"));
        ah_credentials::storage::read_account_credentials(&config, &account, None)
            .await
            .expect("read the sealed credentials")
    }
}

/// `ah accounts add minimax` with the key on stdin, plus `extra` flags.
fn add_args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["accounts", "add", "minimax", "--key-stdin", "--json"];
    args.extend_from_slice(extra);
    args
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// OB3: a MiniMax key and its Group ID are checked with the provider once,
/// then sealed where the limits collector reads them; `--json` is one object
/// with the account and no key; `list` and `show` (by label and by
/// `<agent>:<label>`) name it without the key; re-adding the same key changes
/// nothing and calls nothing; `remove` takes it out.
#[tokio::test(flavor = "multi_thread")]
async fn a_minimax_key_and_group_are_checked_sealed_listed_shown_and_removed() {
    let log = TestLog::new("lifecycle");
    let provider = Provider::start().await;
    let device = Device::new("obcli-a", &provider);

    let add = device.ah(&log, &add_args(&["--group-id", GROUP_ID]), Some(KEY)).await;
    add.assert_no_key();
    assert_eq!(add.code, Some(0), "add succeeds:\n{}", add.all());
    let outcome = add.json();
    assert_eq!(outcome["label"], "minimax");
    assert_eq!(outcome["provider"], "minimax");
    assert_eq!(outcome["accountId"], "opencode:minimax");
    assert_eq!(outcome["method"], "api_key");
    assert_eq!(outcome["credentialKind"], "static-key");
    assert_eq!(outcome["changed"], true);
    assert_eq!(outcome["probe"]["status"], "verified", "{outcome}");
    assert!(
        outcome.get("policy").is_none(),
        "no --only, no policy: {outcome}"
    );
    assert_eq!(provider.minimax_calls(), 1, "exactly one check");

    // The account is labelled `minimax`, but its key is sealed under the
    // OpenCode member `minimax-coding-plan` (KeyPlan::Minimax, M22).
    let sealed = device.sealed("minimax").await;
    assert_eq!(sealed["minimax-coding-plan"]["key"], KEY);
    assert_eq!(sealed["minimax-coding-plan"]["group_id"], GROUP_ID);
    assert!(
        sealed.get("minimax").is_none(),
        "not the pay-as-you-go member"
    );

    // The same key again: nothing written, no second check.
    let again = device.ah(&log, &add_args(&["--group-id", GROUP_ID]), Some(KEY)).await;
    again.assert_no_key();
    assert_eq!(again.code, Some(0), "{}", again.all());
    assert_eq!(again.json()["changed"], false);
    assert_eq!(again.json()["probe"]["status"], "unchanged");
    assert_eq!(provider.minimax_calls(), 1, "no check for an unchanged key");

    let list = device.ah(&log, &["accounts", "list", "--json"], None).await;
    list.assert_no_key();
    assert_eq!(list.code, Some(0), "{}", list.all());
    let listed = list.json();
    let ids: Vec<&str> = listed
        .as_array()
        .expect("list --json is an array")
        .iter()
        .filter_map(|view| view["accountId"].as_str())
        .collect();
    assert_eq!(ids, ["opencode:minimax"], "{listed}");
    assert_eq!(listed[0]["credentialKind"], "static-key");

    for name in ["minimax", "opencode:minimax"] {
        let show = device.ah(&log, &["accounts", "show", name, "--json"], None).await;
        show.assert_no_key();
        assert_eq!(show.code, Some(0), "show {name}:\n{}", show.all());
        assert_eq!(show.json()["accountId"], "opencode:minimax", "show {name}");
    }
    let missing = device.ah(&log, &["accounts", "show", "nobody", "--json"], None).await;
    assert_ne!(missing.code, Some(0), "an unknown account is an error");
    assert!(missing.stderr.contains("nobody"), "{}", missing.all());

    let remove = device.ah(&log, &["accounts", "remove", "minimax", "--json"], None).await;
    remove.assert_no_key();
    assert_eq!(remove.code, Some(0), "{}", remove.all());
    assert!(device.opencode_labels().await.is_empty(), "removed");
    let list = device.ah(&log, &["accounts", "list", "--json"], None).await;
    assert_eq!(
        list.json(),
        serde_json::json!([]),
        "the list is empty again"
    );
}

/// OB3: a key the provider refuses (401) exits non-zero, names the console to
/// re-mint at, never prints the key, and seals nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_key_exits_non_zero_and_is_not_sealed() {
    let log = TestLog::new("refused");
    let provider = Provider::start().await;
    provider.state.set_usage_script(UsageScript::default().with(
        UsageFixture::Minimax,
        UsageReply {
            status: 401,
            ..UsageReply::json(serde_json::json!({"error": "invalid api key"}))
        },
    ));
    let device = Device::new("obcli-r", &provider);

    let add = device.ah(&log, &add_args(&["--group-id", GROUP_ID]), Some(KEY)).await;
    add.assert_no_key();
    assert_ne!(add.code, Some(0), "a refused key fails:\n{}", add.all());
    assert!(
        add.stdout.trim().is_empty(),
        "no outcome on stdout: {}",
        add.stdout
    );
    assert!(
        add.stderr.contains("platform.minimax.io"),
        "the refusal names the console:\n{}",
        add.stderr
    );
    assert_eq!(provider.minimax_calls(), 1, "the key was checked");
    assert!(device.opencode_labels().await.is_empty(), "nothing sealed");
}

/// OB3: a MiniMax key without its Group ID is refused before any request,
/// and nothing is sealed.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_group_id_is_refused_before_any_request() {
    let log = TestLog::new("missing-group");
    let provider = Provider::start().await;
    let device = Device::new("obcli-g", &provider);

    let add = device.ah(&log, &add_args(&[]), Some(KEY)).await;
    add.assert_no_key();
    assert_ne!(add.code, Some(0), "{}", add.all());
    assert!(
        add.stderr.contains("group_id"),
        "names the field:\n{}",
        add.stderr
    );
    assert!(provider.state.usage_calls().is_empty(), "no request at all");
    assert!(device.opencode_labels().await.is_empty(), "nothing sealed");
}

/// OB4: `--only` and `--scope` require each other (a usage error, before
/// anything is read or checked), and a fleet scope this version cannot write
/// is refused before the provider is called.
#[tokio::test(flavor = "multi_thread")]
async fn only_and_scope_require_each_other_and_an_unwritable_scope_calls_nothing() {
    let log = TestLog::new("only-scope-rules");
    let provider = Provider::start().await;
    let device = Device::new("obcli-o", &provider);

    for (extra, missing) in [
        (&["--only", "open-source"][..], "--scope"),
        (&["--scope", "user"][..], "--only"),
    ] {
        let mut flags = vec!["--group-id", GROUP_ID];
        flags.extend_from_slice(extra);
        let add = device.ah(&log, &add_args(&flags), Some(KEY)).await;
        add.assert_no_key();
        assert_eq!(
            add.code,
            Some(2),
            "a usage error for {extra:?}:\n{}",
            add.all()
        );
        assert!(
            add.stderr.contains(missing),
            "{extra:?} names {missing}:\n{}",
            add.stderr
        );
    }

    let org = device
        .ah(
            &log,
            &add_args(&[
                "--group-id",
                GROUP_ID,
                "--only",
                "open-source",
                "--scope",
                "org",
            ]),
            Some(KEY),
        )
        .await;
    org.assert_no_key();
    assert_ne!(org.code, Some(0), "{}", org.all());
    assert!(org.stderr.contains("--scope user"), "{}", org.stderr);

    assert!(provider.state.usage_calls().is_empty(), "no request at all");
    assert!(device.opencode_labels().await.is_empty(), "nothing sealed");
    assert!(!device.user_config().exists(), "no policy written");
}

/// OB4: `--only open-source --scope user` writes the account's policy into
/// the user layer and seals the key, and `--json` reports the policy.
/// Re-running with the same key adds no second check and leaves the policy
/// unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn only_with_user_scope_writes_the_policy_and_seals() {
    let log = TestLog::new("only-user");
    let provider = Provider::start().await;
    let device = Device::new("obcli-p", &provider);
    let flags = [
        "--group-id",
        GROUP_ID,
        "--only",
        "open-source",
        "--scope",
        "user",
    ];

    let add = device.ah(&log, &add_args(&flags), Some(KEY)).await;
    add.assert_no_key();
    assert_eq!(add.code, Some(0), "{}", add.all());
    let outcome = add.json();
    assert_eq!(outcome["changed"], true);
    assert_eq!(outcome["policy"]["scope"], "user", "{outcome}");
    assert_eq!(outcome["policy"]["account"], "opencode:minimax");
    assert_eq!(
        outcome["policy"]["allowedClassifications"],
        serde_json::json!(["open-source"])
    );
    assert_eq!(outcome["policy"]["changed"], true);
    assert_eq!(provider.minimax_calls(), 1);
    assert_eq!(
        device.sealed("minimax").await["minimax-coding-plan"]["key"],
        KEY
    );

    let table = config_core::account_policy_store::read_layer(&device.user_config())
        .expect("read the user layer");
    let policy = table
        .get("opencode:minimax")
        .unwrap_or_else(|| panic!("the user layer holds the account's policy: {table:?}"));
    assert_eq!(
        policy.allowed_classifications.as_deref(),
        Some(&["open-source".to_string()][..])
    );
    let text = std::fs::read_to_string(device.user_config()).expect("read config.toml");
    assert!(
        !text.contains(KEY_MARKER),
        "the key is not in the configuration"
    );

    let again = device.ah(&log, &add_args(&flags), Some(KEY)).await;
    assert_eq!(again.code, Some(0), "{}", again.all());
    assert_eq!(again.json()["changed"], false);
    assert_eq!(again.json()["policy"]["changed"], false, "{}", again.stdout);
    assert_eq!(provider.minimax_calls(), 1, "no check for an unchanged key");
}
