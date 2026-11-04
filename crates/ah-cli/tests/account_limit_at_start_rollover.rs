// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent and the recording front are shell scripts, like the
// rest of the transparent-capture launch harnesses.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! Fleet bug FC10, requirement 2: a usage limit met at start moves a local
//! launch to the next account (`specs/Credentials-Management.md`
//! § Multi-Account Selection Policy, "A limit met at start").
//!
//! [`a_weekly_limit_met_at_start_moves_a_host_home_launch_to_the_next_account`]
//! runs the launch the dotfiles `ai --ah-lite -p … claude` wrapper makes
//! (`ah claude --no-sandbox --working-copy in-place --fs-snapshots disable
//! --home-isolation host -- -p …`, without `--account`) on a host with two
//! stored Claude accounts and no limit data. Selection chooses the most
//! recently used one, whose provider answers the first request with a `429`
//! carrying Claude's unified limit headers for a spent weekly window; the
//! stand-in agent then does what Claude Code does (prints the limit and
//! exits 1). The launch must be made again on the other account, whose
//! provider answers, and end successfully, with a line on stderr saying why.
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
//! limit recorder writing to the daemon database, and the re-made launch.
//! Every account name and credential is invented.
//!
//! The binaries come from the helper pre-build of `just test-rust-package
//! ah-cli` (`llm-api-proxy` and the command-trace shim next to `ah`). Each run
//! keeps its directory (logs, the stand-in's record, the database) and prints
//! its path when it fails.
//!
//! @spec specs/Credentials-Management.md

use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_cred_test_server::inference::{
    InferenceReply, InferenceScript, UnifiedWindow, unified_headers,
};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{Database, PoolConfig};
use serde_json::{Value, json};

/// The account selection chooses first (the most recently used); its
/// provider refuses with a spent weekly window.
const SPENT_ACCOUNT: &str = "fc10-spent-fixture";
const SPENT_TOKEN: &str = "invented-oauth-access-fc10-spent";

/// The other account; its provider answers.
const FREE_ACCOUNT: &str = "fc10-free-fixture";
const FREE_TOKEN: &str = "invented-oauth-access-fc10-free";

/// How long the launch may take, both attempts together.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(240);

/// The stand-in `claude`: sends one inference request through the capture
/// wrapper with the credential the launch projected, appends what happened
/// to `<out>/runs.jsonl`, and then behaves as Claude Code does in `-p` mode:
/// prints the answer and exits 0, or prints the weekly-limit message and
/// exits 1 on a `429`.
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
            response.read()
            record["status"] = response.status
    except urllib.error.HTTPError as error:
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
print("stand-in claude: no answer: %r" % (record,), file=sys.stderr)
sys.exit(2)
"#;

/// One run's directory, removed when the test passes and kept, with its path
/// printed, when it fails.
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

/// `ah-cred-test-server` on loopback: [`SPENT_TOKEN`] is refused with a
/// spent weekly window (Claude's unified headers: `7d` `rejected` at 100 %,
/// the reset 2 days 22 hours ahead), [`FREE_TOKEN`] is answered.
struct Provider {
    addr: SocketAddr,
    state: AppState,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    async fn start() -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs() as i64;
        let mut script = InferenceScript::default();
        script.by_credential.insert(
            SPENT_TOKEN.to_string(),
            InferenceReply::rate_limited(unified_headers(&[
                UnifiedWindow {
                    label: "5h",
                    utilization: 0.0,
                    reset_unix_secs: now + 3_600,
                    status: "allowed",
                },
                UnifiedWindow {
                    label: "7d",
                    utilization: 1.0,
                    reset_unix_secs: now + 2 * 86_400 + 22 * 3_600,
                    status: "rejected",
                },
            ]))
            .for_account(SPENT_ACCOUNT),
        );
        script.by_credential.insert(
            FREE_TOKEN.to_string(),
            InferenceReply::ok(unified_headers(&[
                UnifiedWindow {
                    label: "5h",
                    utilization: 0.05,
                    reset_unix_secs: now + 3_600,
                    status: "allowed",
                },
                UnifiedWindow {
                    label: "7d",
                    utilization: 0.2,
                    reset_unix_secs: now + 5 * 86_400,
                    status: "allowed",
                },
            ]))
            .for_account(FREE_ACCOUNT),
        );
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

/// Store both fixture accounts with their invented OAuth credentials in the
/// registry under `ah_home`, [`SPENT_ACCOUNT`] the most recently used, so
/// that selection with no limit data chooses it first.
async fn store_fixture_accounts(ah_home: &Path) {
    let config = CredentialsConfig {
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let now = chrono::Utc::now();
    let mut registry = AccountRegistry::new();
    let mut accounts = Vec::new();
    for (name, token, used_ago) in [
        (SPENT_ACCOUNT, SPENT_TOKEN, chrono::Duration::minutes(1)),
        (FREE_ACCOUNT, FREE_TOKEN, chrono::Duration::hours(3)),
    ] {
        let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
        account.last_used = now - used_ago;
        account.created = account.last_used - chrono::Duration::hours(1);
        registry.add_account(account.clone());
        accounts.push((account, token));
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    let expires_at_ms = now.timestamp_millis() + 6 * 3_600_000;
    for (account, token) in accounts {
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

/// Stops the daemon a launch started under the given `AH_HOME` (its
/// `server.pid`) however the test ends, so no `ah daemon serve` holds a
/// directory about to be deleted.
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

/// One finished `ah claude` launch of [`launch`].
struct Launch {
    // Declared first so it is dropped first: the daemon stops before the
    // run directory goes.
    _daemon: DaemonStop,
    status: std::process::ExitStatus,
    runs: Vec<Value>,
    provider: Provider,
    stdout: PathBuf,
    stderr: PathBuf,
    _dir: RunDir,
}

impl Launch {
    /// What a failed assertion shows: the exit status, the stand-in's runs,
    /// the provider's calls and where the launch's output is.
    fn diagnostics(&self) -> String {
        format!(
            "ah claude exited {}; agent runs {:?}; provider calls {:?}; \
             stdout {} / stderr {} (…{})",
            self.status,
            self.runs,
            self.provider.state.inference_calls(),
            self.stdout.display(),
            self.stderr.display(),
            tail(&self.stderr, 3_000)
        )
    }

    /// The statuses the stand-in agent's requests got, in order.
    fn statuses(&self) -> Vec<Value> {
        self.runs.iter().map(|run| run["status"].clone()).collect()
    }
}

/// The `ai --ah-lite -p … claude` launch, without `--account`, on a host with
/// the two fixture accounts, the spent one the most recently used, with
/// `/dev/null` as its stdin.
async fn launch() -> Launch {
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
            "user.email=fc10-fixture",
            "-c",
            "user.name=FC10",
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
    migrated_daemon_database(&ah_home.join("daemon.sqlite")).await;
    store_fixture_accounts(&ah_home).await;
    let (claude, agent_out) = write_stand_in_claude(dir.path());
    let provider = Provider::start().await;
    let (proxy, shim) = llm_api_proxy_and_shim();

    let stdout = dir.path().join("ah-claude.stdout");
    let stderr = dir.path().join("ah-claude.stderr");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    insulate(&mut command);
    command
        .arg("claude")
        .args(["--no-sandbox", "--working-copy", "in-place"])
        .args(["--fs-snapshots", "disable"])
        .args(["--home-isolation", "host"])
        .args([
            "--",
            "--dangerously-skip-permissions",
            "-p",
            "Reply with OK.",
        ])
        .current_dir(&work)
        .env("HOME", &home)
        .env(ah_core::AH_TEST_HOME_ENV, &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_RUNTIME_DIR", home.join(".run"))
        // Their defaults under the fixture HOME, spelled out: no agent
        // configuration directory can come from the test's own environment.
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("CODEX_HOME", home.join(".codex"))
        .env("AH_HOME", &ah_home)
        .env("AH_SOCKET_DIR", &sockets)
        .env("AH_CLAUDE_BINARY", &claude)
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            format!("api.anthropic.com=http://{}", provider.addr),
        )
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &capture_dir)
        .env("AH_LLM_API_PROXY_BIN", &proxy)
        .env("AH_CMDTRACE_SHIM_PATH", &shim)
        .env("AH_LOG_LEVEL", "debug")
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr).expect("stderr file"))
        .kill_on_drop(true);
    // `--home-isolation host` runs the agent against the caller's home, which
    // `ah` resolves through `_AH_TEST_HOME` before the passwd entry
    // (`ah_core::resolve_real_user_home`), and everything else through `HOME`
    // and the XDG variables. Every one of them, and every agent configuration
    // directory, must name this run's directory before anything is launched,
    // so that nothing the launch writes can reach the developer's own home.
    let isolated = |name: &str| {
        command
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value)
            .map(Path::new)
            .is_some_and(|path| path.starts_with(dir.path()))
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
            "{name} must name the run directory {} before the launch",
            dir.path().display()
        );
    }
    let mut child = command.spawn().expect("spawn ah claude");
    let status = tokio::time::timeout(LAUNCH_DEADLINE, child.wait())
        .await
        .unwrap_or_else(|_| panic!("ah claude did not finish; stderr {}", stderr.display()))
        .expect("wait for ah claude");
    let runs: Vec<Value> = std::fs::read_to_string(agent_out.join("runs.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    Launch {
        _daemon: daemon,
        status,
        runs,
        provider,
        stdout,
        stderr,
        _dir: dir,
    }
}

/// The launch above with no stdin, on a host whose most recently used Claude
/// account is at its weekly limit (nobody knows it yet): the agent meets the
/// limit on its first request and exits 1, the launch is made again,
/// selection now skips the spent account, and the other account answers.
/// The launch succeeds; the provider saw one request from each account, the
/// spent one first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_weekly_limit_met_at_start_moves_a_host_home_launch_to_the_next_account() {
    let launch = launch().await;
    let diagnostics = || launch.diagnostics();
    let (status, runs, provider) = (&launch.status, &launch.runs, &launch.provider);
    let (stdout, stderr) = (&launch.stdout, &launch.stderr);

    assert!(status.success(), "{}", diagnostics());
    assert_eq!(
        launch.statuses(),
        vec![json!(429), json!(200)],
        "the agent met the limit on the chosen account, then was answered on the next: {}",
        diagnostics()
    );
    assert!(
        runs.iter().all(|run| run["credential_source"].is_string()),
        "each run had a projected credential: {}",
        diagnostics()
    );
    assert_eq!(
        provider.state.inference_calls(),
        BTreeMap::from([
            (FREE_ACCOUNT.to_string(), 1),
            (SPENT_ACCOUNT.to_string(), 1),
        ]),
        "{}",
        diagnostics()
    );
    // The launch runs under the session recorder's terminal, which carries
    // the launcher's stderr to the caller together with the agent's output:
    // the refused attempt's message, the launcher's notice, then the answer.
    let shown = format!(
        "{}{}",
        std::fs::read_to_string(stdout).unwrap_or_default(),
        std::fs::read_to_string(stderr).unwrap_or_default()
    );
    let position = |needle: &str| {
        shown
            .find(needle)
            .unwrap_or_else(|| panic!("{needle:?} was not shown: {}", diagnostics()))
    };
    let refused = position("You've hit your weekly limit");
    let notice = position(&format!(
        "account '{SPENT_ACCOUNT}' is at its weekly usage limit"
    ));
    assert!(
        refused < notice && shown[notice..].lines().any(|line| line.trim() == "OK"),
        "the refusal, the notice, then the answer: {}",
        diagnostics()
    );
    assert!(shown.contains("starting again on the next account"));
}
