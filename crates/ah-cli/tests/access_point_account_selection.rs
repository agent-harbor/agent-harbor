// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! An ACP server selects the account of every session before it starts the
//! session's adapter, and keys its adapter processes by (agent, account)
//! (`specs/ACP.md` § "Credentials", approved 2026-11-12; issue
//! `2026-11-12-an-acp-server-launch-runs-its-agent-without-account-selection`).
//!
//! Each test runs the real `ah agent access-point` (the foreground ACP server
//! of `ACP.md`) against a real credential registry in the test's own
//! `AH_HOME`, and talks ACP to it over its Unix socket as a client would. The
//! server is given no strategy, and no account except in the tests of the
//! operator's account pin (`ACP.md` § "An operator's account pin", approved
//! 2026-11-17: `--account`, which never falls back to another account, and
//! which only `ah agent access-point` takes). What
//! otherwise steers the selection is what steers any launch's, the governed
//! repository's LLM policy (`[repo.llm-policy] allowed-accounts`, in real git
//! repositories) of the session's `cwd`.
//!
//! Local mode is exercised end to end. Remote mode is exercised up to the
//! proxy: with `[llm-proxy] url` set to an address nothing listens on, a
//! session is decided remote, never falls back to a local account, and fails
//! with no adapter started. Wrapping a served adapter in the device relay
//! needs a proxy host, a hub and a CA, which only the Linux-only
//! `remote_llm_proxy_e2e.rs` stands up; that path is not run here.
//!
//! # Mocks
//!
//! - **Stand-in adapter.** A Python script installed as `claude-agent-acp`
//!   (so the server serves it as Claude's adapter, by name, exactly as it
//!   does the real one) answers `initialize` and `session/new`, and for each
//!   `session/new` appends what its process was started with (its pid, the
//!   Anthropic credential variables, and whether its environment holds a
//!   refresh token or its argv any token) to a file. The same script, installed
//!   as `mystery-acp`, is an adapter that names no agent. Justification:
//!   the properties under test are which process the server starts and with
//!   which environment; the real adapter would need a real Claude login and
//!   would spend quota. The server's own startup model probe starts it too,
//!   with no account (`ACP.md` § "Credentials"); those starts are told apart
//!   by carrying no `ANTHROPIC_AUTH_TOKEN`.
//! - **Invented accounts.** claude.ai accounts whose tokens are invented and
//!   expire hours from now, so no refresh is attempted and nothing reaches
//!   the network.
//!
//! Every location the server could write (HOME, AH_HOME, XDG_*,
//! AH_SOCKET_DIR, the log) is in the test's directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

const STEP: Duration = Duration::from_secs(60);
/// A credential the operator exported in the server's environment; a selected
/// account must displace it.
const AMBIENT_KEY: &str = "sk-ant-invented-ambient-operator-key";

fn token_of(account: &str) -> String {
    format!("invented-access-token-{account}")
}

fn refresh_of(account: &str) -> String {
    format!("invented-refresh-token-{account}")
}

/// The test's private world: directories, the stand-in adapter and its record.
struct World {
    _dir: TempDir,
    home: PathBuf,
    ah_home: PathBuf,
    sockets: PathBuf,
    adapter: PathBuf,
    mystery_adapter: PathBuf,
    record: PathBuf,
    log: PathBuf,
    base: PathBuf,
}

impl World {
    fn new() -> Self {
        let dir = TempDir::new().expect("test directory");
        let base = dir.path().to_path_buf();
        let home = base.join("home");
        let ah_home = base.join("ah-home");
        // Unix socket paths are short-lived and short: keep them under the
        // temporary directory's root.
        let sockets = base.join("s");
        let bin = base.join("bin");
        for path in [&home, &ah_home, &sockets, &bin] {
            std::fs::create_dir_all(path).expect("create test directory");
        }
        let record = base.join("adapter-starts.jsonl");
        let adapter = bin.join("claude-agent-acp");
        write_adapter(&adapter, &record);
        let mystery_adapter = bin.join("mystery-acp");
        write_adapter(&mystery_adapter, &record);
        Self {
            _dir: dir,
            home,
            ah_home,
            sockets,
            adapter,
            mystery_adapter,
            record,
            log: base.join("access-point.log"),
            base,
        }
    }

    /// A git repository of its own whose LLM policy allows only `accounts`
    /// (`[repo.llm-policy] allowed-accounts`), as a session's `cwd`.
    fn governed_repository(&self, name: &str, accounts: &[&str]) -> PathBuf {
        // Each repository under a parent of its own, so no other is a member
        // of its workspace.
        let repository = self.base.join(format!("ws-{name}")).join(name);
        std::fs::create_dir_all(repository.join(".agents")).expect("create the repository");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repository)
            .status()
            .expect("run git init");
        assert!(status.success(), "git init {}", repository.display());
        let allowed: Vec<String> = accounts.iter().map(|account| format!("{account:?}")).collect();
        std::fs::write(
            repository.join(".agents").join("config.toml"),
            format!(
                "[repo.llm-policy]\nallowed-accounts = [{}]\n",
                allowed.join(", ")
            ),
        )
        .expect("write the repository's LLM policy");
        repository
    }

    /// Turn remote LLM proxy mode on for every launch of this host
    /// (`[llm-proxy] url`), pointed at a port nothing listens on.
    fn configure_unreachable_llm_proxy(&self) {
        std::fs::write(
            self.ah_home.join("config.toml"),
            "[llm-proxy]\nurl = \"https://127.0.0.1:9\"\n",
        )
        .expect("write the remote proxy configuration");
    }

    /// Turn remote LLM proxy mode on, pointed at a listener that counts the
    /// connections it gets, in order, and closes each. A connection whose
    /// first byte is `S` is the test's own sentinel: once the listener has
    /// seen it (the flag), every earlier connection has been counted.
    fn configure_counting_llm_proxy(&self) -> (Arc<AtomicUsize>, Arc<AtomicBool>, u16) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the counter");
        let port = listener.local_addr().expect("the counter's address").port();
        let contacts = Arc::new(AtomicUsize::new(0));
        let sentinel = Arc::new(AtomicBool::new(false));
        let (counted, seen) = (Arc::clone(&contacts), Arc::clone(&sentinel));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut first = [0_u8; 1];
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                if matches!(std::io::Read::read(&mut stream, &mut first), Ok(1) if first[0] == b'S')
                {
                    seen.store(true, Ordering::SeqCst);
                } else {
                    counted.fetch_add(1, Ordering::SeqCst);
                }
            }
        });
        std::fs::write(
            self.ah_home.join("config.toml"),
            format!("[llm-proxy]\nurl = \"https://127.0.0.1:{port}\"\n"),
        )
        .expect("write the remote proxy configuration");
        (contacts, sentinel, port)
    }

    /// Store the claude.ai accounts `names` in the test's registry.
    async fn store_accounts(&self, names: &[&str]) {
        let config = CredentialsConfig {
            ah_home_override: Some(self.ah_home.clone()),
            ..CredentialsConfig::default()
        };
        let now = chrono::Utc::now();
        let mut registry = AccountRegistry::new();
        let mut stored = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let mut account = Account::new((*name).to_string(), AgentSoftware::Claude);
            account.last_used = now - chrono::Duration::minutes(10 * (index as i64 + 1));
            account.created = account.last_used - chrono::Duration::hours(1);
            registry.add_account(account.clone());
            stored.push(account);
        }
        ah_credentials::storage::save_registry(&config, &registry)
            .await
            .expect("write the fixture registry");
        for account in stored {
            let oauth = json!({
                "accessToken": token_of(&account.name),
                "refreshToken": refresh_of(&account.name),
                "expiresAt": now.timestamp_millis() + 6 * 3_600_000,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max"
            });
            ah_credentials::storage::write_account_credentials(
                &config,
                &account,
                &json!({ "claudeAiOauth": oauth }),
                None,
                None,
            )
            .await
            .expect("write the fixture credential");
        }
    }

    /// Start the access point with the stand-in Claude adapter, and wait for
    /// its socket.
    async fn start_access_point(&self) -> (Child, PathBuf) {
        self.start_access_point_with(&self.adapter).await
    }

    /// Start the access point serving `adapter`, and wait for its socket.
    async fn start_access_point_with(&self, adapter: &Path) -> (Child, PathBuf) {
        self.start_access_point_pinned(adapter, None).await
    }

    /// The access point's command serving `adapter`, pinned to `account`
    /// (`--account`) when one is given.
    fn access_point_command(&self, adapter: &Path, account: Option<&str>) -> (Command, PathBuf) {
        let uds = self.sockets.join("acp.sock");
        let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
        let mut command = Command::new(&ah);
        command
            .arg("--log-file")
            .arg(&self.log)
            .args(["agent", "access-point", "--acp-uds"])
            .arg(&uds)
            .args([
                "--acp-standard-agents",
                "false",
                "--fs-snapshots",
                "disable",
            ])
            .arg("--acp-agent-cmd")
            .arg(adapter)
            .args(account.map(|account| ["--account", account]).into_iter().flatten())
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env(ah_core::AH_TEST_HOME_ENV, &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_SOCKET_DIR", &self.sockets)
            .env("AH_LOG_LEVEL", "debug")
            .env("ANTHROPIC_API_KEY", AMBIENT_KEY)
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_ACP_AGENT_CMD")
            .env_remove("AH_LLM_PROXY_URL")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        (command, uds)
    }

    /// Start the access point serving `adapter`, pinned to `account` when one
    /// is given, and wait for its socket.
    async fn start_access_point_pinned(
        &self,
        adapter: &Path,
        account: Option<&str>,
    ) -> (Child, PathBuf) {
        let (command, uds) = self.access_point_command(adapter, account);
        self.wait_for_access_point(command, uds).await
    }

    /// Start the access point serving `adapter` with `bin` first on its
    /// `PATH`, and wait for its socket.
    async fn start_access_point_on_path(&self, adapter: &Path, bin: &Path) -> (Child, PathBuf) {
        let (mut command, uds) = self.access_point_command(adapter, None);
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut entries = vec![bin.to_path_buf()];
        entries.extend(std::env::split_paths(&path));
        command.env("PATH", std::env::join_paths(entries).expect("a PATH"));
        self.wait_for_access_point(command, uds).await
    }

    async fn wait_for_access_point(&self, mut command: Command, uds: PathBuf) -> (Child, PathBuf) {
        let mut child = command.spawn().expect("start the access point");
        let started = Instant::now();
        while !uds.exists() {
            if let Some(status) = child.try_wait().expect("probe the access point") {
                panic!(
                    "the access point exited with {status} before listening; log:\n{}",
                    self.log_text()
                );
            }
            assert!(
                started.elapsed() < STEP,
                "no access point socket after {STEP:?}; log:\n{}",
                self.log_text()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        (child, uds)
    }

    /// The adapter starts recorded so far.
    fn starts(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("adapter record line"))
            .collect()
    }

    /// What the adapters serving sessions (not the startup probe) recorded,
    /// one entry per `session/new` they answered: those that carry a
    /// selected account's token.
    fn session_starts(&self) -> Vec<Value> {
        self.starts()
            .into_iter()
            .filter(|start| start["auth_token"].is_string())
            .collect()
    }

    /// The adapter processes that served sessions: [`Self::session_starts`]
    /// with one entry per process.
    fn session_adapters(&self) -> Vec<Value> {
        let mut adapters: Vec<Value> = Vec::new();
        for start in self.session_starts() {
            if !adapters.iter().any(|known| known["pid"] == start["pid"]) {
                adapters.push(start);
            }
        }
        adapters
    }

    /// The server's log once each `(line, count)` of `expected` occurs
    /// exactly `count` times, waiting up to [`STEP`] for the log writer;
    /// fails with the log otherwise.
    async fn log_with(&self, expected: &[(&str, usize)]) -> String {
        let deadline = Instant::now() + STEP;
        loop {
            let log = self.log_text();
            let counts: Vec<usize> =
                expected.iter().map(|(line, _)| log.matches(line).count()).collect();
            if expected.iter().zip(&counts).all(|((_, want), got)| want == got) {
                return log;
            }
            assert!(
                Instant::now() < deadline
                    && expected.iter().zip(&counts).all(|((_, want), got)| got <= want),
                "expected {expected:?} in the log, found {counts:?}:\n{log}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn log_text(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
}

/// Install the stand-in adapter at `path`, recording to `record`.
fn write_adapter(path: &Path, record: &Path) {
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, sys

RECORD = {record:?}

def reply(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

def environment():
    names = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY_FILE",
             "CLAUDE_CODE_OAUTH_TOKEN", "AH_CLAUDE_CREDENTIALS_JSON_FILE"]
    seen = {{name.lower(): os.environ.get(name) for name in names}}
    seen["refresh_token_in_env"] = any("refresh-token" in value for value in os.environ.values())
    seen["refresh_token_in_argv"] = any("refresh-token" in arg for arg in sys.argv)
    seen["token_in_argv"] = any("invented-" in arg for arg in sys.argv)
    seen["pid"] = os.getpid()
    return seen

for line in sys.stdin:
    try:
        message = json.loads(line)
    except ValueError:
        continue
    method = message.get("method")
    ident = message.get("id")
    if method == "initialize":
        reply({{"jsonrpc": "2.0", "id": ident, "result": {{
            "protocolVersion": 1, "agentCapabilities": {{}}, "authMethods": [],
            "agentInfo": {{"name": "claude-agent-acp"}}}}}})
    elif method == "session/new":
        start = environment()
        # Normalise the token's variable name for the test.
        start["auth_token"] = start.pop("anthropic_auth_token")
        with open(RECORD, "a") as handle:
            handle.write(json.dumps(start) + "\n")
        meta = (message.get("params") or {{}}).get("_meta") or {{}}
        session = meta.get("sessionId") or "stand-in-%d" % os.getpid()
        reply({{"jsonrpc": "2.0", "id": ident, "result": {{"sessionId": session}}}})
    elif ident is not None:
        reply({{"jsonrpc": "2.0", "id": ident,
               "error": {{"code": -32601, "message": "not implemented"}}}})
"#,
        record = record.display().to_string(),
    );
    std::fs::write(path, script).expect("write the stand-in adapter");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in adapter executable");
}

/// An ACP client connection to the access point.
struct Client {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
}

impl Client {
    async fn connect(uds: &Path) -> Self {
        let stream = UnixStream::connect(uds).await.expect("connect to the access point");
        let (read, writer) = stream.into_split();
        Self {
            reader: BufReader::new(read),
            writer,
        }
    }

    /// Send a request and wait for the answer with its id.
    async fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.writer
            .write_all(format!("{message}\n").as_bytes())
            .await
            .expect("send to the access point");
        let deadline = Instant::now() + STEP;
        loop {
            let mut line = String::new();
            let read = tokio::time::timeout_at(deadline.into(), self.reader.read_line(&mut line))
                .await
                .unwrap_or_else(|_| panic!("no answer to {method} within {STEP:?}"))
                .expect("read from the access point");
            assert!(
                read > 0,
                "the access point closed the connection before answering {method}"
            );
            let Ok(answer) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if answer.get("id") == Some(&json!(id)) {
                return answer;
            }
        }
    }

    /// `initialize`, then `session/new` without a `cwd`; the `session/new`
    /// answer.
    async fn new_session(uds: &Path) -> (Self, Value) {
        Self::new_session_in(uds, None).await
    }

    /// `initialize`, then `session/new` in `cwd`; the `session/new` answer.
    async fn new_session_in(uds: &Path, cwd: Option<&Path>) -> (Self, Value) {
        let mut client = Self::connect(uds).await;
        let init = client
            .request(
                1,
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            )
            .await;
        assert!(init.get("result").is_some(), "initialize failed: {init}");
        let mut params = json!({"mcpServers": []});
        if let Some(cwd) = cwd {
            params["cwd"] = json!(cwd.display().to_string());
        }
        let answer = client.request(2, "session/new", params).await;
        (client, answer)
    }
}

/// Every adapter a session started carries its account's access token, in
/// `ANTHROPIC_AUTH_TOKEN`, and nothing else: the operator's exported key is
/// removed, the projected credential file is not named, and the refresh token
/// is in neither its environment nor its argv.
fn assert_projected(start: &Value, accounts: &[&str]) {
    let token = start["auth_token"].as_str().expect("a session's adapter carries a token");
    assert!(
        accounts.iter().any(|account| token == token_of(account)),
        "the adapter's token is no selected account's: {start}"
    );
    assert!(
        start["anthropic_api_key"].is_null(),
        "the operator's exported key reached the adapter: {start}"
    );
    assert!(start["anthropic_api_key_file"].is_null(), "{start}");
    assert!(start["claude_code_oauth_token"].is_null(), "{start}");
    assert!(
        start["ah_claude_credentials_json_file"].is_null(),
        "the projected credential file was named to the adapter: {start}"
    );
    assert_eq!(start["refresh_token_in_env"], json!(false), "{start}");
    assert_eq!(start["refresh_token_in_argv"], json!(false), "{start}");
    assert_eq!(
        start["token_in_argv"],
        json!(false),
        "no credential is passed in the adapter's argv: {start}"
    );
}

/// Fail unless `answer` is a successful `session/new` answer.
fn assert_session_created(world: &World, answer: &Value) {
    assert!(
        answer.get("result").is_some(),
        "session/new failed: {answer}; log:\n{}",
        world.log_text()
    );
}

/// The message of a failed `session/new` answer.
fn session_error(answer: &Value) -> String {
    answer["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("session/new must fail: {answer}"))
        .to_string()
}

/// Local mode, (agent, account) keying: sessions in two repositories whose
/// LLM policies allow one account each are selected onto those accounts, so
/// the first two sessions get one adapter each, each started with its own
/// account's token, and a third session, on an account that already has an
/// adapter, joins it instead of starting another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_account_gets_its_own_adapter_and_a_session_joins_its_accounts() {
    let world = World::new();
    world.store_accounts(&["alpha", "beta"]).await;
    let on_alpha = world.governed_repository("on-alpha", &["alpha"]);
    let on_beta = world.governed_repository("on-beta", &["beta"]);
    let (mut server, uds) = world.start_access_point().await;
    let probe_starts = world.starts().len();

    let mut clients = Vec::new();
    for cwd in [&on_alpha, &on_beta, &on_alpha] {
        let (client, answer) = Client::new_session_in(&uds, Some(cwd)).await;
        assert_session_created(&world, &answer);
        clients.push(client);
    }

    let served = world.session_starts();
    assert_eq!(
        served.len(),
        3,
        "every session reached an adapter: {served:?}"
    );
    for start in &served {
        assert_projected(start, &["alpha", "beta"]);
    }
    assert_eq!(
        served[0]["auth_token"],
        json!(token_of("alpha")),
        "the first session is on its repository's account"
    );
    assert_eq!(served[1]["auth_token"], json!(token_of("beta")));
    assert_eq!(served[2]["auth_token"], json!(token_of("alpha")));
    assert_ne!(
        served[0]["pid"], served[1]["pid"],
        "two accounts, two adapters"
    );
    assert_eq!(
        served[0]["pid"], served[2]["pid"],
        "a session on an account that has an adapter joins it"
    );
    assert_eq!(
        world.session_adapters().len(),
        2,
        "three sessions on two accounts start two adapters; log:\n{}",
        world.log_text()
    );
    // The server's startup probe ran the adapter without an account before
    // any session (`ACP.md` § "Credentials"); nothing else started it.
    assert!(
        probe_starts >= 1,
        "the startup probe ran: {:?}",
        world.starts()
    );
    assert_eq!(
        world.starts().len(),
        probe_starts + served.len(),
        "{:?}",
        world.starts()
    );

    // The account of every session is recorded in the server's log, and no
    // credential is. The log is written asynchronously, so it is read once
    // the expected lines have arrived.
    let log = world
        .log_with(&[
            ("access-point session starts an adapter on its account", 2),
            ("access-point session joins the adapter of its account", 1),
        ])
        .await;
    for account in ["alpha", "beta"] {
        assert!(
            !log.contains(&refresh_of(account)),
            "a refresh token was logged"
        );
        assert!(
            !log.contains(&token_of(account)),
            "an access token was logged"
        );
    }

    drop(clients);
    server.kill().await.expect("stop the access point");
}

/// Local mode, the default selection (the route a client such as the voice
/// brain takes: no `cwd` policy, nothing given to the server): the host's one
/// stored account is chosen for every session, so one adapter serves them
/// all, and it was started with that account's token in place of the
/// operator's exported key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_default_selection_serves_every_session_from_one_adapter() {
    let world = World::new();
    world.store_accounts(&["solo"]).await;
    let (mut server, uds) = world.start_access_point().await;

    let mut clients = Vec::new();
    for _ in 0..2 {
        let (client, answer) = Client::new_session(&uds).await;
        assert_session_created(&world, &answer);
        clients.push(client);
    }

    let served = world.session_starts();
    assert_eq!(
        served.len(),
        2,
        "every session reached an adapter: {served:?}"
    );
    let adapters = world.session_adapters();
    assert_eq!(
        adapters.len(),
        1,
        "{adapters:?}; log:\n{}",
        world.log_text()
    );
    assert_projected(&adapters[0], &["solo"]);

    // Stopped as a bench stops it (SIGTERM), the server retires its adapter
    // processes: nothing is left running.
    let server_pid = server.id().expect("the access point is running");
    let status = std::process::Command::new("kill")
        .args(["-TERM", &server_pid.to_string()])
        .status()
        .expect("signal the access point");
    assert!(status.success(), "SIGTERM the access point");
    tokio::time::timeout(STEP, server.wait())
        .await
        .expect("the access point stops on SIGTERM")
        .expect("wait for the access point");
    for start in world.starts() {
        let pid = start["pid"].as_i64().expect("adapter pid").to_string();
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("probe an adapter")
            .success()
        {
            assert!(
                Instant::now() < deadline,
                "adapter {pid} outlived the access point; log:\n{}",
                world.log_text()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    drop(clients);
}

/// A selection that fails (here: the session's repository allows no account
/// this host has) fails the session with the selection's error, and no
/// adapter is started for it; the server goes on serving other sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_selection_fails_the_session_and_starts_no_adapter() {
    let world = World::new();
    world.store_accounts(&["alpha"]).await;
    let refused = world.governed_repository("refused", &["nobody"]);
    let (mut server, uds) = world.start_access_point().await;
    let probe_starts = world.starts().len();

    let (_client, answer) = Client::new_session_in(&uds, Some(&refused)).await;
    let message = session_error(&answer);
    assert!(
        message.contains("select the account") && message.contains("no LLM account in common"),
        "the error names the selection and why it failed: {message}"
    );
    assert_eq!(
        world.starts().len(),
        probe_starts,
        "no adapter starts for a session whose selection failed: {:?}",
        world.starts()
    );

    // The spawn lock was released: the next session is served.
    let (_client, answer) = Client::new_session(&uds).await;
    assert_session_created(&world, &answer);
    assert_projected(&world.session_starts()[0], &["alpha"]);

    server.kill().await.expect("stop the access point");
}

/// An adapter that names no agent Agent Harbor knows has no account to
/// choose among: it keeps its own login, as it would without Agent Harbor.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adapter_that_names_no_agent_keeps_its_own_login() {
    let world = World::new();
    world.store_accounts(&["alpha"]).await;
    let (mut server, uds) = world.start_access_point_with(&world.mystery_adapter).await;
    let probe_starts = world.starts().len();

    let (_client, answer) = Client::new_session(&uds).await;
    assert_session_created(&world, &answer);
    let starts = world.starts();
    assert_eq!(starts.len(), probe_starts + 1, "{starts:?}");
    let start = starts.last().expect("the session's start");
    assert!(
        start["auth_token"].is_null(),
        "no account was projected: {start}"
    );
    assert_eq!(
        start["anthropic_api_key"],
        json!(AMBIENT_KEY),
        "the adapter keeps the login it would have without Agent Harbor: {start}"
    );

    server.kill().await.expect("stop the access point");
}

/// Remote mode is decided for an adapter as for the ACP client's bridged
/// agent, and it never falls back to a local account: with `[llm-proxy] url`
/// set and the proxy unreachable, a session on Claude's adapter fails with
/// the proxy's error although a local account exists, and an adapter remote
/// mode cannot serve is refused; neither starts an adapter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_mode_fails_closed_and_never_falls_back_to_a_local_account() {
    for (adapter, why) in [
        ("claude-agent-acp", "an unreachable proxy"),
        ("mystery-acp", "an adapter remote mode cannot serve"),
    ] {
        let world = World::new();
        world.store_accounts(&["alpha"]).await;
        world.configure_unreachable_llm_proxy();
        let adapter = if adapter == "mystery-acp" {
            world.mystery_adapter.clone()
        } else {
            world.adapter.clone()
        };
        let (mut server, uds) = world.start_access_point_with(&adapter).await;
        let probe_starts = world.starts().len();

        let (_client, answer) = Client::new_session(&uds).await;
        let message = session_error(&answer);
        assert!(
            message.contains("remote LLM proxy"),
            "{why}: the session fails with the remote proxy's error: {message}"
        );
        assert_eq!(
            world.starts().len(),
            probe_starts,
            "{why}: no adapter starts: {:?}",
            world.starts()
        );
        assert!(
            world.session_starts().is_empty(),
            "{why}: no local account is used"
        );

        server.kill().await.expect("stop the access point");
    }
}

/// The access point asks a Cursor CLI adapter (`cursor-agent acp`, found on
/// its `PATH`) first, before remote mode is decided or the proxy is
/// contacted: one that does not answer as Cursor CLI fails the session with
/// that refusal, naming the program, with no contact to the proxy and
/// nothing but the version question reaching the program. Cursor CLI's own
/// answer gets past the question, to remote mode's decision, which refuses
/// the command that answered (`acp_bridge::SERVED_BRIDGED_AGENTS`), named by
/// its path: the negative control.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_mode_asks_a_cursor_adapter_before_the_proxy_hears_of_it() {
    for (answer, answers_as_cursor_cli) in [
        (
            "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]",
            false,
        ),
        ("2026.12.10-bbb5732", true),
    ] {
        let world = World::new();
        let (contacts, sentinel, port) = world.configure_counting_llm_proxy();
        let bin = world.base.join("cursor-bin");
        std::fs::create_dir_all(&bin).expect("create the stand-in's directory");
        let program = bin.join("cursor-agent");
        let reached = world.base.join("cursor-agent-reached");
        write_version_stand_in(&program, answer, &reached);
        let (mut server, uds) =
            world.start_access_point_on_path(Path::new("cursor-agent acp"), &bin).await;

        let (_client, session) = Client::new_session(&uds).await;
        let message = session_error(&session);
        assert!(
            message.contains(&program.display().to_string()),
            "{answer}: the refusal names the program that was asked: {message}"
        );
        if answers_as_cursor_cli {
            assert!(
                message.contains("remote LLM proxy")
                    && !message.contains("does not answer as Cursor CLI"),
                "Cursor CLI gets past the question to remote mode's decision: {message}"
            );
        } else {
            assert!(
                message.contains("does not answer as Cursor CLI"),
                "the session fails with the refusal: {message}"
            );
            // The test's own connection, accepted after every earlier one.
            let mut own =
                std::net::TcpStream::connect(("127.0.0.1", port)).expect("reach the counter");
            std::io::Write::write_all(&mut own, b"S").expect("mark it");
            let started = Instant::now();
            while !sentinel.load(Ordering::SeqCst) {
                assert!(
                    started.elapsed() < STEP,
                    "the counter does not see the sentinel"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(
                contacts.load(Ordering::SeqCst),
                0,
                "the proxy is contacted neither at start-up nor for the session"
            );
            assert!(
                !reached.exists(),
                "only the version question reached the program: {}",
                std::fs::read_to_string(&reached).unwrap_or_default()
            );
        }

        server.kill().await.expect("stop the access point");
    }
}

/// A program at `path` that answers `--version` with `answer` and, run in
/// any other way, records its arguments in `reached` and exits.
fn write_version_stand_in(path: &Path, answer: &str, reached: &Path) {
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = --version ]; then printf '%s\\n' {answer:?}; exit 0; fi\n\
         printf '%s\\n' \"$*\" >> {reached:?}\nexit 1\n"
    );
    std::fs::write(path, script).expect("write the stand-in");
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in executable");
}

/// The operator's account pin (`ACP.md` § "An operator's account pin"): with
/// `--account`, every session's adapter runs on that account, whichever
/// account the per-session selection would have chosen, so all sessions share
/// one adapter. Each of the two accounts is pinned in turn, so a server that
/// ignored the pin and chose one itself fails at least one of the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pinned_account_serves_every_session() {
    for (pin, account) in [("alpha", "alpha"), ("claude:beta", "beta")] {
        let world = World::new();
        world.store_accounts(&["alpha", "beta"]).await;
        let (mut server, uds) = world.start_access_point_pinned(&world.adapter, Some(pin)).await;

        let mut clients = Vec::new();
        for _ in 0..2 {
            let (client, answer) = Client::new_session(&uds).await;
            assert_session_created(&world, &answer);
            clients.push(client);
        }
        let served = world.session_starts();
        assert_eq!(served.len(), 2, "pin {pin}: {served:?}");
        for start in &served {
            assert_projected(start, &[account]);
        }
        assert_eq!(
            world.session_adapters().len(),
            1,
            "pin {pin}: one account, one adapter; log:\n{}",
            world.log_text()
        );

        drop(clients);
        server.kill().await.expect("stop the access point");
    }
}

/// A pin never falls back (`ACP.md` § "An operator's account pin"): a pinned
/// account that is missing, another agent's, outside the session's
/// repository policy, or served by an adapter that names no agent fails the
/// session with that error, and no adapter is started for it, although
/// another stored account could have served it and the adapter has a login
/// of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_that_cannot_be_honoured_fails_the_session_and_falls_back_to_nothing() {
    enum Cwd {
        None,
        AllowsOnlyBeta,
    }
    for (pin, mystery, cwd, expected) in [
        ("missing", false, Cwd::None, "missing"),
        ("codex:alpha", false, Cwd::None, "names a codex account"),
        ("alpha", false, Cwd::AllowsOnlyBeta, "alpha"),
        ("alpha", true, Cwd::None, "cannot run on the pinned account"),
    ] {
        let world = World::new();
        world.store_accounts(&["alpha", "beta"]).await;
        let adapter = if mystery {
            world.mystery_adapter.clone()
        } else {
            world.adapter.clone()
        };
        let cwd = match cwd {
            Cwd::None => None,
            Cwd::AllowsOnlyBeta => Some(world.governed_repository("only-beta", &["beta"])),
        };
        let (mut server, uds) = world.start_access_point_pinned(&adapter, Some(pin)).await;
        let probe_starts = world.starts().len();

        let (_client, answer) = Client::new_session_in(&uds, cwd.as_deref()).await;
        let message = session_error(&answer);
        assert!(
            message.contains(expected),
            "pin {pin}: the session fails with the pin's error ({expected:?}): {message}"
        );
        assert_eq!(
            world.starts().len(),
            probe_starts,
            "pin {pin}: no adapter starts, on no other account and on no own login: {:?}",
            world.starts()
        );

        server.kill().await.expect("stop the access point");
    }
}

/// A malformed pin (here a selector of one credential, where a launch takes a
/// whole account) stops the server before it listens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_pin_stops_the_server_before_it_listens() {
    let world = World::new();
    world.store_accounts(&["alpha"]).await;
    let (mut command, uds) = world.access_point_command(&world.adapter, Some("alpha/primary"));
    command.stderr(std::process::Stdio::piped());
    let output = tokio::time::timeout(STEP, command.output())
        .await
        .expect("the access point exits")
        .expect("run the access point");
    assert!(!output.status.success(), "a malformed pin is refused");
    assert!(!uds.exists(), "the refused server never listened");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("names one credential of an account"),
        "the refusal says why: {stderr}"
    );
}

/// Only `ah agent access-point` takes the pin (`ACP.md` § "An operator's
/// account pin", scope approved 2026-11-17): a server may start many sessions
/// on different accounts, so `ah server`, `ah server start` and
/// `ah server executor-gateway` refuse `--account` before they start
/// anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_refuses_an_account_pin() {
    let world = World::new();
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    for server in [
        &["server"][..],
        &["server", "start"][..],
        &["server", "executor-gateway"][..],
    ] {
        let output = tokio::time::timeout(
            STEP,
            Command::new(&ah)
                .arg("--log-file")
                .arg(&world.log)
                .args(server)
                .args(["--account", "alpha"])
                .env("HOME", &world.home)
                .env(ah_core::AH_TEST_HOME_ENV, &world.home)
                .env("AH_HOME", &world.ah_home)
                .env("AH_SOCKET_DIR", &world.sockets)
                .stdin(std::process::Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("the refusal is immediate")
        .expect("run ah");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(2),
            "`ah {}` refuses --account as a usage error: {stderr}",
            server.join(" ")
        );
        assert!(
            stderr.contains("--account"),
            "`ah {}` names the refused flag: {stderr}",
            server.join(" ")
        );
    }
}
