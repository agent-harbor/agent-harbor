// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A host with stored Claude accounts, on which `ah claude` is launched the
//! way the dotfiles `ai --ah-lite -p … claude` wrapper launches it
//! (`ah claude --no-sandbox --working-copy in-place --fs-snapshots disable
//! --home-isolation host -- -p …`, without `--account`).
//!
//! # What is not real, and why
//!
//! As in `account_limits_capture_launch.rs` (AL2b), whose harness this
//! follows: the provider is `ah-cred-test-server` on loopback HTTP, reached
//! through the capture wrapper's route, scripted per presented credential
//! (tests must not call real providers or use real accounts), and the agent
//! is a stand-in `claude` pinned through `AH_CLAUDE_BINARY`. Everything else
//! is real: the `ah` launcher, its account resolution and host-home
//! projection, the `llm-api-proxy raw-tls-mitm-launch` capture wrapper and its
//! recorders writing to the device's stores. Every account name and
//! credential is invented.
//!
//! The binaries come from the helper pre-build of `just test-rust-package
//! ah-cli` (`llm-api-proxy` and the command-trace shim next to `ah`). A host
//! keeps its directory (logs, the stand-in's record, the stores) and prints
//! its path when its test fails.

#![allow(dead_code)] // each test binary uses part of it

use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_cred_test_server::inference::{InferenceReply, InferenceScript};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{Database, PoolConfig};
use serde_json::{Value, json};

/// How long one launch may take, a re-made attempt included.
pub const LAUNCH_DEADLINE: Duration = Duration::from_secs(240);

/// The message Claude Code shows for the organization refusal, which the
/// stand-in prints for it.
pub const ORGANIZATION_REFUSAL_SHOWN: &str =
    "Your organization has disabled Claude subscription access for Claude Code";

/// The stand-in `claude`: sends one inference request through the capture
/// wrapper with the credential the launch projected, appends what happened
/// to `<out>/runs.jsonl`, and then behaves as Claude Code does in `-p` mode:
/// prints the answer and exits 0; prints the weekly-limit message and exits
/// 1 on a `429`; prints the organization-refusal message and exits 1 on a
/// `401` or `403` whose body carries the provider's refusal.
const STAND_IN_CLAUDE_PY: &str = r#"
import json, os, ssl, sys, urllib.error, urllib.request

out, argv = sys.argv[1], sys.argv[2:]
base = os.environ.get("ANTHROPIC_BASE_URL")

def credential():
    for name in ("ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"):
        if os.environ.get(name):
            return os.environ[name], name
    path = os.environ.get("AH_CLAUDE_CREDENTIALS_JSON_FILE")
    if path:
        try:
            with open(path) as f:
                return json.load(f)["claudeAiOauth"]["accessToken"], "AH_CLAUDE_CREDENTIALS_JSON_FILE"
        except Exception:
            pass
    return None, None

token, source = credential()
record = {"argv": argv, "anthropic_base_url": base, "credential_source": source, "status": None}
body = b""
if base and token:
    context = ssl.create_default_context(cafile=os.environ.get("NODE_EXTRA_CA_CERTS"))
    request = urllib.request.Request(
        base.rstrip("/") + "/v1/messages?beta=true",
        data=json.dumps({"model": "claude-fixture", "max_tokens": 16,
                         "messages": [{"role": "user", "content": "Reply with OK."}]}).encode(),
        headers={"content-type": "application/json", "anthropic-version": "2023-06-01",
                 "anthropic-beta": "oauth-2025-04-20", "authorization": "Bearer " + token},
        method="POST")
    try:
        with urllib.request.urlopen(request, context=context, timeout=60) as response:
            body = response.read()
            record["status"] = response.status
    except urllib.error.HTTPError as error:
        body = error.read()
        record["status"] = error.code
    except Exception as error:
        record["status"] = type(error).__name__
with open(os.path.join(out, "runs.jsonl"), "a") as f:
    f.write(json.dumps(record) + "\n")
if record["status"] == 200:
    print("OK")
    sys.exit(0)
if record["status"] == 429:
    print("You've hit your weekly limit")
    sys.exit(1)
if record["status"] in (401, 403) and b"not allowed for this organization" in body.lower():
    print("Your organization has disabled Claude subscription access for Claude Code")
    sys.exit(1)
print("stand-in claude: no answer: %r" % (record,), file=sys.stderr)
sys.exit(2)
"#;

/// One stored fixture account: its name, its invented OAuth access token,
/// how long ago it was last used (selection with no limit data prefers the
/// most recently used), and what the provider answers its token.
pub struct FixtureAccount {
    pub name: &'static str,
    pub token: &'static str,
    pub used_ago: chrono::Duration,
    pub reply: InferenceReply,
}

/// A directory removed when the test passes and kept, with its path printed,
/// when it fails.
struct RunDir(Option<tempfile::TempDir>);

impl RunDir {
    fn new() -> Self {
        Self(Some(tempfile::tempdir().expect("tempdir")))
    }

    fn path(&self) -> &Path {
        self.0.as_ref().expect("the run directory").path()
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Some(dir) = self.0.take() {
                let kept = dir.keep();
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "kept the failed launch's directory: {}",
                    kept.display()
                );
            }
        }
    }
}

/// `ah-cred-test-server` on loopback, answering each fixture account's token
/// as scripted.
pub struct Provider {
    addr: SocketAddr,
    pub state: AppState,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    async fn start(accounts: &[FixtureAccount]) -> Self {
        let mut script = InferenceScript::default();
        for account in accounts {
            script.by_credential.insert(
                account.token.to_string(),
                account.reply.clone().for_account(account.name),
            );
        }
        let state = AppState::new(ServerConfig::default());
        state.set_inference_script(script);
        let (addr, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        Self { addr, state, task }
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Stops the daemon a launch started under the given `AH_HOME` (its
/// `server.pid`) however the test ends, so no `ah daemon serve` holds a
/// directory about to be deleted. Only that daemon: the test started it.
struct DaemonStop(PathBuf);

impl Drop for DaemonStop {
    fn drop(&mut self) {
        let pid = std::fs::read_to_string(self.0.join("server.pid"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.get("pid").and_then(Value::as_i64));
        if let Some(pid) = pid {
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// A host with the fixture accounts stored, its provider and its stand-in
/// agent; launches on it share its stores, as launches on one device do.
pub struct Host {
    // Declared first so it is dropped first: the daemon stops before the
    // run directory goes.
    _daemon: DaemonStop,
    pub provider: Provider,
    ah_home: PathBuf,
    home: PathBuf,
    work: PathBuf,
    capture_dir: PathBuf,
    sockets: PathBuf,
    claude: PathBuf,
    agent_out: PathBuf,
    launches: usize,
    dir: RunDir,
}

/// One finished `ah claude` launch of [`Host::launch`].
pub struct Launch {
    pub status: std::process::ExitStatus,
    /// The stand-in agent's runs during this launch, in order.
    pub runs: Vec<Value>,
    /// What the launch showed: its stdout, then its stderr. A launch runs
    /// under the session recorder's terminal, which carries the launcher's
    /// stderr to the caller together with the agent's output.
    pub shown: String,
    pub stderr: PathBuf,
}

impl Launch {
    /// The statuses the stand-in agent's requests got, in order.
    pub fn statuses(&self) -> Vec<Value> {
        self.runs.iter().map(|run| run["status"].clone()).collect()
    }
}

impl Host {
    /// A host with `accounts` stored in its registry, each with its invented
    /// credential, and a provider answering them as scripted.
    pub async fn new(accounts: Vec<FixtureAccount>) -> Self {
        Self::new_with(accounts, true).await
    }

    /// [`Self::new`] on a host whose daemon database does not exist before
    /// the launch, so the launch's capture wrapper records no limits
    /// (`AccountLimitsRecording::for_launch` needs the database file).
    pub async fn new_without_daemon_database(accounts: Vec<FixtureAccount>) -> Self {
        Self::new_with(accounts, false).await
    }

    async fn new_with(accounts: Vec<FixtureAccount>, daemon_database: bool) -> Self {
        let dir = RunDir::new();
        let ah_home = dir.path().join("ah-home");
        let home = dir.path().join("home");
        let work = dir.path().join("work");
        let capture_dir = dir.path().join("capture");
        let sockets = dir.path().join("s");
        for directory in [&ah_home, &home, &work, &capture_dir, &sockets] {
            std::fs::create_dir_all(directory).expect("create a fixture directory");
        }
        let runtime_dir = home.join(".run");
        std::fs::create_dir_all(&runtime_dir).expect("create the fixture runtime directory");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))
                .expect("make the fixture runtime directory private");
        }
        let daemon = DaemonStop(ah_home.clone());
        std::fs::write(ah_home.join("config.toml"), "").expect("an empty Agent Harbor config");
        for git in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=launch-fixture",
                "-c",
                "user.name=Fixture",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let status = std::process::Command::new("git")
                .args(git)
                .current_dir(&work)
                .status()
                .expect("git");
            assert!(status.success(), "git {git:?} failed");
        }
        if daemon_database {
            migrated_daemon_database(&ah_home.join("daemon.sqlite")).await;
        }
        store_fixture_accounts(&ah_home, &accounts).await;
        let (claude, agent_out) = write_stand_in_claude(dir.path());
        let provider = Provider::start(&accounts).await;
        Self {
            _daemon: daemon,
            provider,
            ah_home,
            home,
            work,
            capture_dir,
            sockets,
            claude,
            agent_out,
            launches: 0,
            dir,
        }
    }

    /// The credentials configuration of this host's store.
    pub fn credentials_config(&self) -> CredentialsConfig {
        CredentialsConfig {
            ah_home_override: Some(self.ah_home.clone()),
            ..CredentialsConfig::default()
        }
    }

    /// The directory of this host's credential store.
    pub fn credentials_dir(&self) -> PathBuf {
        self.credentials_config().storage_dir().expect("the fixture's credential store")
    }

    /// What a failed assertion shows about `launch`.
    pub fn diagnostics(&self, launch: &Launch) -> String {
        format!(
            "ah claude exited {}; agent runs {:?}; provider calls {:?}; stderr {} (…{}); \
             host directory {}",
            launch.status,
            launch.runs,
            self.provider.state.inference_calls(),
            launch.stderr.display(),
            tail(&launch.stderr, 3_000),
            self.dir.path().display(),
        )
    }

    /// Launch `ah claude` as `ai --ah-lite -p … claude` does, without
    /// `--account` (`account` passes one), with `/dev/null` as its stdin, and
    /// wait for it.
    pub async fn launch(&mut self, account: Option<&str>) -> Launch {
        self.launches += 1;
        let stdout = self.dir.path().join(format!("ah-claude-{}.stdout", self.launches));
        let stderr = self.dir.path().join(format!("ah-claude-{}.stderr", self.launches));
        let runs_before = read_runs(&self.agent_out).len();
        let (proxy, shim) = llm_api_proxy_and_shim();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        insulate(&mut command);
        command
            .arg("claude")
            .args(["--no-sandbox", "--working-copy", "in-place"])
            .args(["--fs-snapshots", "disable"])
            .args(["--home-isolation", "host"]);
        if let Some(account) = account {
            command.args(["--account", account]);
        }
        command
            .args([
                "--",
                "--dangerously-skip-permissions",
                "-p",
                "Reply with OK.",
            ])
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env(ah_core::AH_TEST_HOME_ENV, &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("XDG_RUNTIME_DIR", self.home.join(".run"))
            // Their defaults under the fixture HOME, spelled out: no agent
            // configuration directory can come from the test's own environment.
            .env("CLAUDE_CONFIG_DIR", self.home.join(".claude"))
            .env("CODEX_HOME", self.home.join(".codex"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_SOCKET_DIR", &self.sockets)
            .env("AH_CLAUDE_BINARY", &self.claude)
            .env(
                "AH_REQUEST_CAPTURE_ROUTES",
                format!("api.anthropic.com=http://{}", self.provider.addr),
            )
            .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
            .env("AH_REQUEST_CAPTURE_OUT_DIR", &self.capture_dir)
            .env("AH_LLM_API_PROXY_BIN", &proxy)
            .env("AH_CMDTRACE_SHIM_PATH", &shim)
            .env("AH_LOG_LEVEL", "debug")
            .env_remove("TMUX")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&stdout).expect("stdout file"))
            .stderr(std::fs::File::create(&stderr).expect("stderr file"))
            .kill_on_drop(true);
        // `--home-isolation host` runs the agent against the caller's home,
        // which `ah` resolves through `_AH_TEST_HOME` before the passwd entry
        // (`ah_core::resolve_real_user_home`), and everything else through
        // `HOME` and the XDG variables. Every one of them, and every agent
        // configuration directory, must name this host's directory before
        // anything is launched, so that nothing the launch writes can reach
        // the developer's own home.
        let isolated = |name: &str| {
            command
                .as_std()
                .get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value)
                .map(Path::new)
                .is_some_and(|path| path.starts_with(self.dir.path()))
        };
        for name in [
            "HOME",
            ah_core::AH_TEST_HOME_ENV,
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "XDG_RUNTIME_DIR",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "AH_HOME",
            "AH_SOCKET_DIR",
        ] {
            assert!(
                isolated(name),
                "{name} must name the host directory {} before the launch",
                self.dir.path().display()
            );
        }
        let mut child = command.spawn().expect("spawn ah claude");
        let status = tokio::time::timeout(LAUNCH_DEADLINE, child.wait())
            .await
            .unwrap_or_else(|_| panic!("ah claude did not finish; stderr {}", stderr.display()))
            .expect("wait for ah claude");
        let runs = read_runs(&self.agent_out).split_off(runs_before);
        let shown = format!(
            "{}{}",
            std::fs::read_to_string(&stdout).unwrap_or_default(),
            std::fs::read_to_string(&stderr).unwrap_or_default()
        );
        Launch {
            status,
            runs,
            shown,
            stderr,
        }
    }
}

/// The stand-in's runs so far.
fn read_runs(agent_out: &Path) -> Vec<Value> {
    std::fs::read_to_string(agent_out.join("runs.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Create and migrate the daemon database at `path`, as the daemon does
/// before any launch.
async fn migrated_daemon_database(path: &Path) {
    drop(
        Database::open(
            &format!("sqlite:{}", path.display()),
            &PoolConfig::default(),
        )
        .await
        .expect("migrate the daemon database"),
    );
}

/// Store `accounts` with their invented OAuth credentials in the registry
/// under `ah_home`.
async fn store_fixture_accounts(ah_home: &Path, accounts: &[FixtureAccount]) {
    let config = CredentialsConfig {
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let now = chrono::Utc::now();
    let mut registry = AccountRegistry::new();
    let mut stored = Vec::new();
    for fixture in accounts {
        let mut account = Account::new(fixture.name.to_string(), AgentSoftware::Claude);
        account.last_used = now - fixture.used_ago;
        account.created = account.last_used - chrono::Duration::hours(1);
        registry.add_account(account.clone());
        stored.push((account, fixture.token));
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    let expires_at_ms = now.timestamp_millis() + 6 * 3_600_000;
    for (account, token) in stored {
        ah_credentials::storage::write_account_credentials(
            &config,
            &account,
            &json!({ "claudeAiOauth": {
                "accessToken": token,
                "refreshToken": format!("{token}-refresh"),
                "expiresAt": expires_at_ms,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max"
            }}),
            None,
            None,
        )
        .await
        .expect("write the fixture credential");
    }
}

/// The stand-in `claude` under `dir`, recording into `dir/agent`.
fn write_stand_in_claude(dir: &Path) -> (PathBuf, PathBuf) {
    let out = dir.join("agent");
    std::fs::create_dir_all(&out).expect("create the stand-in's record directory");
    let script = dir.join("stand-in-claude.py");
    std::fs::write(&script, STAND_IN_CLAUDE_PY).expect("write the stand-in");
    let program = dir.join("claude");
    // The `sh` half answers the launcher's version probe and drops the
    // command-trace shim the wrapper preloads before the interpreter starts:
    // the stand-in reaches the wrapper through its address, not the shim.
    ah_test_process_tree::write_executable(
        &program,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '2.1.272 (Claude Code)'; exit 0 ;; esac\n\
             unset DYLD_INSERT_LIBRARIES LD_PRELOAD\n\
             exec python3 {script} {out} \"$@\"\n",
            script = shell_words::quote(&script.to_string_lossy()),
            out = shell_words::quote(&out.to_string_lossy()),
        ),
    )
    .expect("write the stand-in");
    (program, out)
}

/// The workspace's `llm-api-proxy` next to `ah`, and the command-trace shim
/// beside it. A missing one is a broken build, not a reason to skip.
fn llm_api_proxy_and_shim() -> (PathBuf, PathBuf) {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy = ah.with_file_name("llm-api-proxy");
    assert!(
        proxy.is_file(),
        "no llm-api-proxy next to {}: run the test through `just test-rust-package \
         ah-cli`, whose helper pre-build provides it",
        ah.display()
    );
    let dir = proxy.parent().expect("the proxy's directory");
    let shim = [dir.to_path_buf(), dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .unwrap_or_else(|| {
            panic!(
                "no command-trace shim in {}: run the test through `just test-rust-package \
                 ah-cli`, whose helper pre-build provides it",
                dir.display()
            )
        });
    (proxy, shim)
}

/// Remove the ambient Agent Harbor, provider and agent configuration of the
/// test's own environment from `command`, so the launch sees only the
/// fixture's.
fn insulate(command: &mut tokio::process::Command) {
    const KEPT: &[&str] = &["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"];
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY";
        if ambient && !KEPT.contains(&name) {
            command.env_remove(name);
        }
    }
}

/// The last `max` bytes of the file at `path`.
fn tail(path: &Path, max: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let start = text.len().saturating_sub(max);
    text.get(start..).unwrap_or(&text).to_string()
}
