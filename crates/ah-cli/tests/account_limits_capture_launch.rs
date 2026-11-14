// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent and the recording front are shell scripts, like the
// rest of the transparent-capture launch harnesses.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! Passive limit recording on the default launch path
//! (`specs/Account-Limits-Dashboard.md` § "Rank 1: passive recording in the
//! proxy"; milestone AL2b of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`).
//!
//! [`ah_claude_on_a_stored_account_records_its_limits_through_the_capture_wrapper`]
//! runs the real `ah claude --account <fixture> --non-interactive --no-sandbox`
//! launch, which wraps the agent in the real `llm-api-proxy
//! raw-tls-mitm-launch` (transparent request capture, on by default). The
//! agent makes one inference request and one call to Claude Code's own usage
//! endpoint through that wrapper, and the test reads the daemon database the
//! launch resolved with the real `AccountLimitStore`: the response's limit
//! headers must be recorded as `proxy_header` and the usage body as
//! `proxy_body` (`/api/oauth/usage`), both for `claude:<fixture>`.
//!
//! # What is not real, and why
//!
//! - **The provider** is `ah-cred-test-server` on loopback HTTP, reached
//!   through the wrapper's capture route (`AH_REQUEST_CAPTURE_ROUTES`, the
//!   production seam the capture e2e tests use). Tests must not call real
//!   providers: real accounts are forbidden in CI, real responses are not
//!   deterministic, and probing accounts risks the provider's anti-abuse
//!   measures. It is scripted per presented credential, so it also proves the
//!   agent presented the stored account's projected credential.
//! - **The agent** is a stand-in `claude`, pinned through the production
//!   `AH_CLAUDE_BINARY` seam: running the real Claude Code needs a real
//!   login. It reaches the wrapper the way Claude Code does: inference through
//!   the `ANTHROPIC_BASE_URL` the wrapper gives it, and the usage call to the
//!   production host `api.anthropic.com`, which the wrapper's connect
//!   redirection sends to its listener — the stand-in connects to that
//!   listener itself (its interpreter cannot load the redirect shim) and keeps
//!   the production host as TLS server name and `Host`, trusting the
//!   wrapper's CA through the `NODE_EXTRA_CA_CERTS` the wrapper sets.
//! - **The recording front** in front of `llm-api-proxy` only saves the argv
//!   the launcher built and `exec`s the real binary with it unchanged.
//!
//! Everything else is real: the `ah` launcher and its account resolution and
//! credential projection, the wrapper, its MITM and limit recorder, and the
//! daemon database migrated by the real schemas. Snapshots are disabled
//! (`--fs-snapshots disable`) so the launch touches no snapshot provider. All
//! account names, credentials and markers are invented; nothing is read from
//! the host's own credentials.
//!
//! The binaries come from the helper pre-build of `just test-rust-package
//! ah-cli` (`llm-api-proxy` and the command-trace shim next to `ah`). Each run
//! keeps its directory — logs, the wrapper argv, the database — and prints its
//! path when it fails.
//!
//! @spec specs/Account-Limits-Dashboard.md

#[cfg(target_os = "linux")]
use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_account_limits::LimitSource;
use ah_cred_test_server::inference::{
    InferenceReply, InferenceScript, UnifiedWindow, unified_headers,
};
use ah_cred_test_server::{AppState, ServerConfig};
use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, LatestWindowRow, PoolConfig};
use serde_json::{Value, json};

/// The invented stored Claude account the launch runs on.
const FIXTURE_ACCOUNT: &str = "work-fixture-al2b";

/// The invented OAuth access token of [`FIXTURE_ACCOUNT`].
const FIXTURE_ACCESS_TOKEN: &str = "invented-oauth-access-al2b-0001";

/// The invented refresh token of [`FIXTURE_ACCOUNT`].
const FIXTURE_REFRESH_TOKEN: &str = "invented-oauth-refresh-al2b-0001";

/// How long one launch may take. Generous: a cold `ah` start on a loaded
/// machine is slow, and the assertions are about whether something is
/// recorded, never how fast.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(180);

/// The stand-in `claude`: records how it was started into `<out>/launch.json`
/// (never a credential value, only where it found one), then, behind the
/// wrapper, sends one inference request and one usage call with the
/// projected credential and records each status.
const STAND_IN_CLAUDE_PY: &str = r#"
import json, os, socket, ssl, sys, urllib.error, urllib.parse, urllib.request

out, argv = sys.argv[1], sys.argv[2:]
base = os.environ.get("ANTHROPIC_BASE_URL")
record = {"argv": argv, "anthropic_base_url": base, "credential_source": None, "steps": {}}
try:
    record["pid_namespace"] = os.readlink("/proc/self/ns/pid")
except OSError:
    record["pid_namespace"] = None
record["ingest_env"] = sorted(k for k in os.environ if k.startswith("AH_ACCOUNT_LIMITS_INGEST"))

def save():
    with open(os.path.join(out, "launch.json"), "w") as f:
        json.dump(record, f)

def stored_credential():
    candidates = []
    if os.environ.get("CLAUDE_CONFIG_DIR"):
        candidates.append(os.path.join(os.environ["CLAUDE_CONFIG_DIR"], ".credentials.json"))
    if os.environ.get("HOME"):
        candidates.append(os.path.join(os.environ["HOME"], ".claude", ".credentials.json"))
    for path in candidates:
        try:
            with open(path) as f:
                return json.load(f)["claudeAiOauth"]["accessToken"], path
        except Exception:
            pass
    return None, None

token, record["credential_source"] = stored_credential()
save()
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
            record["steps"]["inference"] = response.status
    except urllib.error.HTTPError as error:
        record["steps"]["inference"] = error.code
    except Exception as error:
        record["steps"]["inference"] = type(error).__name__
    save()
    listener = urllib.parse.urlsplit(base)
    try:
        sock = socket.create_connection((listener.hostname, listener.port), timeout=60)
        with context.wrap_socket(sock, server_hostname="api.anthropic.com") as tls:
            tls.sendall((
                "GET /api/oauth/usage HTTP/1.1\r\n"
                "Host: api.anthropic.com\r\n"
                "Authorization: Bearer " + token + "\r\n"
                "anthropic-beta: oauth-2025-04-20\r\n"
                "Accept: application/json\r\n"
                "Connection: close\r\n\r\n").encode())
            received = b""
            while True:
                chunk = tls.recv(65536)
                if not chunk:
                    break
                received += chunk
        record["steps"]["usage"] = received.split(b"\r\n", 1)[0].decode("latin-1")
    except Exception as error:
        record["steps"]["usage"] = type(error).__name__
    save()
"#;

/// One run's directory, removed when the test passes and kept — with its
/// path printed — when it fails.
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

/// `ah-cred-test-server` on loopback: the fixture provider.
struct Provider {
    addr: SocketAddr,
    state: AppState,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    /// Inference with [`FIXTURE_ACCESS_TOKEN`] is answered with invented
    /// Anthropic unified limit headers; the usage endpoint serves its default
    /// invented body.
    async fn start() -> Self {
        Self::start_on(IpAddr::V4(Ipv4Addr::LOCALHOST)).await
    }

    /// [`Provider::start`], listening on `ip`.
    async fn start_on(ip: IpAddr) -> Self {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after 1970")
            .as_secs() as i64;
        let mut script = InferenceScript::default();
        script.by_credential.insert(
            FIXTURE_ACCESS_TOKEN.to_string(),
            InferenceReply::ok(unified_headers(&[
                UnifiedWindow {
                    label: "5h",
                    utilization: 0.37,
                    reset_unix_secs: now + 3_600,
                    status: "allowed",
                },
                UnifiedWindow {
                    label: "7d",
                    utilization: 0.61,
                    reset_unix_secs: now + 4 * 86_400,
                    status: "allowed",
                },
            ]))
            .for_account(FIXTURE_ACCOUNT),
        );
        let state = AppState::new(ServerConfig::default());
        state.set_inference_script(script);
        let (addr, task) = ah_cred_test_server::serve(SocketAddr::new(ip, 0), state.clone())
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

/// Store [`FIXTURE_ACCOUNT`] with its invented OAuth credential in the
/// registry under `ah_home`.
async fn store_fixture_account(ah_home: &Path) {
    let config = CredentialsConfig {
        ah_home_override: Some(ah_home.to_path_buf()),
        ..CredentialsConfig::default()
    };
    let account = Account::new(FIXTURE_ACCOUNT.to_string(), AgentSoftware::Claude);
    let mut registry = AccountRegistry::new();
    registry.add_account(account.clone());
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("write the fixture registry");
    let expires_at_ms = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_millis() as i64)
        + 6 * 3_600_000;
    ah_credentials::storage::write_account_credentials(
        &config,
        &account,
        &json!({ "claudeAiOauth": {
            "accessToken": FIXTURE_ACCESS_TOKEN,
            "refreshToken": FIXTURE_REFRESH_TOKEN,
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

/// The stand-in `claude` under `dir`, recording into `dir/agent`.
fn write_stand_in_claude(dir: &Path) -> (PathBuf, PathBuf) {
    let out = dir.join("agent");
    std::fs::create_dir_all(&out).expect("create the stand-in's record directory");
    let script = dir.join("stand-in-claude.py");
    std::fs::write(&script, STAND_IN_CLAUDE_PY).expect("write the stand-in");
    let program = dir.join("claude");
    // The `sh` half answers the launcher's version probe, and drops the
    // command-trace shim the wrapper preloads before it starts the
    // interpreter (as the monitor-bootstrap harness's stand-in does): the
    // stand-in reaches the wrapper through its address, not the shim.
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
        "no llm-api-proxy next to {}: run the test through `just test-rust-package ah-cli`, \
         whose helper pre-build provides it",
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

/// A front for `llm-api-proxy`, given to the launcher as
/// `AH_LLM_API_PROXY_BIN`: it saves the argv the launcher built to
/// `argv_file`, NUL-separated, and `exec`s the real binary with it unchanged.
fn write_recording_proxy_front(dir: &Path, proxy: &Path, argv_file: &Path) -> PathBuf {
    let front = dir.join("llm-api-proxy-front");
    ah_test_process_tree::write_executable(
        &front,
        format!(
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > {argv}\nexec {proxy} \"$@\"\n",
            argv = shell_words::quote(&argv_file.to_string_lossy()),
            proxy = shell_words::quote(&proxy.to_string_lossy()),
        ),
    )
    .expect("write the recording front");
    front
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

/// How many times `needle` occurs in the daemon database's files (the
/// database and its write-ahead log).
fn occurrences_in_database(database: &Path, needle: &str) -> usize {
    let mut found = 0;
    for suffix in ["", "-wal"] {
        let path = PathBuf::from(format!("{}{suffix}", database.display()));
        if let Ok(bytes) = std::fs::read(&path) {
            found += bytes
                .windows(needle.len())
                .filter(|window| *window == needle.as_bytes())
                .count();
        }
    }
    found
}

/// The real `ah claude --account <fixture> --non-interactive --no-sandbox`
/// launch through the default transparent-capture wrapper, against the
/// fixture provider: the wrapper is handed the limit recorder's options, and
/// the daemon database the launch resolved receives a `proxy_header` row and
/// a `/api/oauth/usage` `proxy_body` row for `claude:<fixture>`, stamped with
/// the device id the wrapper was given, with no credential stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ah_claude_on_a_stored_account_records_its_limits_through_the_capture_wrapper() {
    let dir = RunDir::new();
    let ah_home = dir.path().join("ah-home");
    let home = dir.path().join("home");
    let work = dir.path().join("work");
    let capture_dir = dir.path().join("capture");
    let sockets = dir.path().join("s");
    for directory in [&ah_home, &home, &work, &capture_dir, &sockets] {
        std::fs::create_dir_all(directory).expect("create a fixture directory");
    }
    // The session's recorder starts this run's own daemon; stop it however
    // the test ends.
    let _daemon = DaemonStop(ah_home.clone());
    std::fs::write(ah_home.join("config.toml"), "").expect("an empty Agent Harbor config");
    for git in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=al2b@example.invalid",
            "-c",
            "user.name=AL2b",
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
    // The daemon database the launch resolves (`AH_HOME/daemon.sqlite`).
    let database = ah_home.join("daemon.sqlite");
    migrated_daemon_database(&database).await;
    store_fixture_account(&ah_home).await;
    let (claude, agent_out) = write_stand_in_claude(dir.path());
    let provider = Provider::start().await;
    let (proxy, shim) = llm_api_proxy_and_shim();
    let argv_file = dir.path().join("llm-api-proxy.argv");
    let front = write_recording_proxy_front(dir.path(), &proxy, &argv_file);

    let stdout = dir.path().join("ah-claude.stdout");
    let stderr = dir.path().join("ah-claude.stderr");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    insulate(&mut command);
    command
        .arg("claude")
        .arg("Reply with OK.")
        .args(["--account", FIXTURE_ACCOUNT])
        .args(["--non-interactive", "--no-sandbox"])
        .args(["--fs-snapshots", "disable"])
        .current_dir(&work)
        .env("HOME", &home)
        .env(ah_core::AH_TEST_HOME_ENV, &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", &ah_home)
        // This run's daemon sockets, never a suite-wide or another run's.
        .env("AH_SOCKET_DIR", &sockets)
        // A daemon this launch starts holds the fixture account; its
        // scheduler's refresh must not leave loopback, whichever `ah` runs
        // (`ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV`).
        .env(ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV, "1")
        .env("AH_CLAUDE_BINARY", &claude)
        // The capture wrapper is NOT forced on (`AH_REQUEST_CAPTURE` stays
        // unset): the launch takes the default decision, as a workstation's
        // does. The route sends the production host to the fixture, and the
        // connect-redirect origins are named so that nothing resolves the
        // real provider's address.
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            format!("api.anthropic.com=http://{}", provider.addr),
        )
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &capture_dir)
        .env("AH_LLM_API_PROXY_BIN", &front)
        .env("AH_CMDTRACE_SHIM_PATH", &shim)
        .env("AH_LOG_LEVEL", "debug")
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr).expect("stderr file"))
        .kill_on_drop(true);
    let mut child = command.spawn().expect("spawn ah claude");
    let status = tokio::time::timeout(LAUNCH_DEADLINE, child.wait())
        .await
        .unwrap_or_else(|_| panic!("ah claude did not finish; stderr {}", stderr.display()))
        .expect("wait for ah claude");
    let diagnostics = || {
        format!(
            "ah claude exited {status}; stdout {} / stderr {} (…{})",
            stdout.display(),
            stderr.display(),
            tail(&stderr, 2_000)
        )
    };
    assert!(status.success(), "{}", diagnostics());

    // ---- the agent ran behind the wrapper, on the stored account ----
    let launch: Value = serde_json::from_str(
        &std::fs::read_to_string(agent_out.join("launch.json"))
            .unwrap_or_else(|_| panic!("the stand-in never ran; {}", diagnostics())),
    )
    .expect("the stand-in records JSON");
    assert!(
        launch["anthropic_base_url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://")),
        "the agent was pointed at the capture wrapper: {launch}; {}",
        diagnostics()
    );
    assert!(
        launch["credential_source"].is_string(),
        "the stored account's credential was projected for the agent: {launch}"
    );
    assert_eq!(launch["steps"]["inference"], 200, "{launch}");
    assert!(
        launch["steps"]["usage"].as_str().is_some_and(|line| line.contains(" 200 ")),
        "the usage call succeeded through the wrapper: {launch}"
    );
    assert_eq!(
        provider.state.inference_calls(),
        BTreeMap::from([(FIXTURE_ACCOUNT.to_string(), 1)]),
        "the provider answered one inference request carrying the fixture account's credential"
    );
    assert_eq!(
        provider.state.usage_calls(),
        BTreeMap::from([("anthropic".to_string(), 1)]),
        "the provider answered one usage call"
    );

    // ---- what the daemon database received ----
    // Checked before the wrapper's argv, so that a launch which does not
    // enable the recorder fails on the missing rows themselves.
    let db = Database::open(
        &format!("sqlite:{}", database.display()),
        &PoolConfig::default(),
    )
    .await
    .expect("open the daemon database");
    let account_id = format!("claude:{FIXTURE_ACCOUNT}");
    let rows: Vec<LatestWindowRow> = AccountLimitStore::new(db.pool())
        .latest_windows(DEFAULT_TENANT_ID, Some(&account_id))
        .await
        .expect("read the account's limit windows");
    drop(db);
    let header_rows: Vec<&LatestWindowRow> = rows
        .iter()
        .filter(|row| row.values.source == LimitSource::ProxyHeader)
        .collect();
    let body_rows: Vec<&LatestWindowRow> = rows
        .iter()
        .filter(|row| {
            row.values.source == LimitSource::ProxyBody
                && row.values.source_detail.as_deref() == Some("/api/oauth/usage")
        })
        .collect();
    assert!(
        !header_rows.is_empty(),
        "a proxy_header row for {account_id}: {rows:#?}; {}",
        diagnostics()
    );
    assert!(
        !body_rows.is_empty(),
        "a proxy_body row for {account_id} from /api/oauth/usage: {rows:#?}; {}",
        diagnostics()
    );
    for secret in [FIXTURE_ACCESS_TOKEN, FIXTURE_REFRESH_TOKEN] {
        let found = occurrences_in_database(&database, secret);
        assert_eq!(
            found, 0,
            "{found} credential occurrence(s) in the daemon database"
        );
    }

    // ---- the wrapper was handed the recorder ----
    let argv: Vec<String> = std::fs::read(&argv_file)
        .unwrap_or_else(|_| {
            panic!(
                "the launch never ran the capture wrapper; {}",
                diagnostics()
            )
        })
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    assert_eq!(
        argv.first().map(String::as_str),
        Some("raw-tls-mitm-launch")
    );
    let separator = argv.iter().position(|arg| arg == "--").expect("the child command");
    let option = |name: &str| {
        let prefix = format!("{name}=");
        argv[..separator]
            .iter()
            .find_map(|arg| arg.strip_prefix(&prefix).map(str::to_string))
    };
    assert_eq!(
        option("--account-limits-database").map(PathBuf::from),
        Some(database.clone()),
        "the wrapper records to the daemon database the launch resolved: {argv:?}"
    );
    assert_eq!(option("--account-limits-agent").as_deref(), Some("claude"));
    assert_eq!(
        option("--credential-account").as_deref(),
        Some(FIXTURE_ACCOUNT),
        "the wrapper attributes to the launch's stored account"
    );
    let device_id = option("--account-limits-device-id")
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| panic!("the wrapper was given this device's id: {argv:?}"));
    for row in header_rows.iter().chain(&body_rows) {
        assert_eq!(row.values.account_id, account_id);
        assert_eq!(
            row.values.device_id, device_id,
            "stamped with the device id the wrapper was given"
        );
    }
}

// ---------------------------------------------------------------------------
// AL2c: a sandboxed launch records through the daemon's ingest endpoint
// ---------------------------------------------------------------------------

/// The invented stored Claude account of the sandboxed launch. The account
/// and the credential are AL2b's: only the posture differs. Linux only, like
/// the one test that uses it.
#[cfg(target_os = "linux")]
const SANDBOXED_ACCOUNT: &str = FIXTURE_ACCOUNT;

/// Whether the Linux namespace sandbox can run here with the network the
/// test needs (`--allow-network`, which needs `slirp4netns`), probed with
/// the real tool as the repository's other sandboxed-launch tests do.
#[cfg(target_os = "linux")]
fn networked_sandbox_available() -> Result<(), String> {
    // Probed in an empty scratch directory with its own cache root: from
    // the test's working directory (inside the agent-harbor checkout) the
    // probe prepared a Git worktree of the checkout in the developer's
    // `~/.cache/ah/git-worktrees`, which a killed probe left behind.
    let scratch = tempfile::tempdir().map_err(|error| format!("scratch directory: {error}"))?;
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["sandbox", "--allow-network", "true", "--", "true"])
        .current_dir(scratch.path())
        .env("AH_CACHE_HOME", scratch.path().join("cache"))
        .env("XDG_CACHE_HOME", scratch.path().join("cache"))
        .reliable_output()
        .map_err(|error| format!("`ah sandbox` cannot be run: {error}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .lines()
            .last()
            .unwrap_or_default()
            .to_string())
    }
}

/// This host's address on its default route (the source address a UDP
/// socket "connected" to a TEST-NET address gets; no packet is sent), when
/// it has one that is not loopback. The sandboxed wrapper reaches the
/// fixture provider there, through the sandbox's slirp uplink.
#[cfg(target_os = "linux")]
fn host_route_address() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Stop the daemon a launch started under `ah_home` (its `server.pid`), so a
/// run leaves no `ah daemon serve` holding a directory about to be deleted.
fn stop_daemon(ah_home: &Path) {
    let pid = std::fs::read_to_string(ah_home.join("server.pid"))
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

/// Stops the launch's daemon however the test ends.
struct DaemonStop(PathBuf);

impl Drop for DaemonStop {
    fn drop(&mut self) {
        stop_daemon(&self.0);
    }
}

/// Milestone AL2c: the real `ah claude --account <fixture> --non-interactive`
/// launch in the **Linux namespace sandbox** (not `--no-sandbox`), through
/// the default transparent-capture wrapper, against the fixture provider.
/// The wrapper runs inside the sandbox, where `daemon.sqlite` is hidden; it
/// is handed `--account-limits-ingest` (never `--account-limits-database`),
/// and the launch's daemon — the real `ah daemon serve` the launch itself
/// started — receives the response's limit headers and the usage call's
/// body through its token-only session listener: the daemon store holds a
/// `proxy_header` row and a `/api/oauth/usage` `proxy_body` row for
/// `claude:<fixture>`, stamped with this device's id, and no credential.
///
/// # What is not real, and why
///
/// AL2b's substitutions, for AL2b's reasons: `ah-cred-test-server` for the
/// provider and a stand-in `claude` (which also records the PID namespace
/// it ran in, proving the sandbox, and the ingest variables it saw, which
/// must be none). One more: the launch passes `--allow-network true`. The
/// default posture's egress firewall admits only the agent's real provider
/// hosts, resolved through DNS (EG3), which a hermetic fixture cannot be;
/// with the network allowed, the wrapper reaches the fixture on this host's
/// own address through the same slirp uplink, and the session listener as
/// a per-port loopback exception at the slirp host address exactly as it
/// does in the default posture (`carry_limit_ingest_into_sandbox`, the same
/// rule for both).
///
/// The run's host-side directory (`AH_HOME`, the daemon's sockets) lives
/// directly in `/tmp`, and the agent-side directory (the repository, the
/// stand-in, the capture output) under `CARGO_TARGET_TMPDIR`, outside the
/// private `/tmp` the sandbox mounts, as `session_forks_itself.rs` lays out
/// its sandboxed cell.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ah_claude_sandboxed_on_a_stored_account_records_its_limits_through_the_ingest_endpoint() {
    if let Err(reason) = networked_sandbox_available() {
        let reason = format!(
            "the networked local sandbox cannot start on this host ({reason}). Runs on a Linux \
             host with unprivileged user namespaces, a delegated cgroup and slirp4netns."
        );
        ci_skip_tracker::skip_void!(reason.as_str());
    }
    let Some(host_ip) = host_route_address() else {
        ci_skip_tracker::skip_void!(
            "this host has no non-loopback address on a default route for the sandboxed \
             wrapper to reach the fixture provider at"
        );
    };
    let root = RunDir(Some(
        tempfile::Builder::new()
            .prefix("ah-al2c-")
            .tempdir_in("/tmp")
            .expect("tempdir in /tmp"),
    ));
    let agent_side = RunDir(Some(
        tempfile::Builder::new()
            .prefix("ah-al2c-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("agent-side tempdir outside /tmp"),
    ));
    let ah_home = root.path().join("ah-home");
    let sockets = root.path().join("s");
    let home = agent_side.path().join("home");
    let work = agent_side.path().join("work");
    let capture_dir = agent_side.path().join("capture");
    for directory in [&ah_home, &sockets, &home, &work, &capture_dir] {
        std::fs::create_dir_all(directory).expect("create a fixture directory");
    }
    let _daemon = DaemonStop(ah_home.clone());
    std::fs::write(ah_home.join("config.toml"), "").expect("an empty Agent Harbor config");
    for git in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=al2c@example.invalid",
            "-c",
            "user.name=AL2c",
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
    let database = ah_home.join("daemon.sqlite");
    migrated_daemon_database(&database).await;
    store_fixture_account(&ah_home).await;
    // The stand-in records into the working copy, which the sandbox mounts
    // writable.
    let (claude, agent_out) = write_stand_in_claude(&work);
    let provider = Provider::start_on(host_ip).await;
    let (proxy, shim) = llm_api_proxy_and_shim();
    let argv_file = work.join("llm-api-proxy.argv");
    let front = write_recording_proxy_front(agent_side.path(), &proxy, &argv_file);

    let stdout = root.path().join("ah-claude.stdout");
    let stderr = root.path().join("ah-claude.stderr");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    insulate(&mut command);
    command
        .arg("claude")
        .arg("Reply with OK.")
        .args(["--account", SANDBOXED_ACCOUNT])
        .arg("--non-interactive")
        .args(["--allow-network", "true"])
        .args(["--fs-snapshots", "disable"])
        .current_dir(&work)
        .env("HOME", &home)
        .env(ah_core::AH_TEST_HOME_ENV, &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", &ah_home)
        // The launch's own daemon, which it starts: its database, pid file
        // and sockets are this run's, never a suite-wide daemon's.
        .env("AH_SOCKET_DIR", &sockets)
        .env("AH_DAEMON_DB_PATH", &database)
        .env("AH_DAEMON_PID_FILE", ah_home.join("server.pid"))
        .env("AH_DAEMON_CONTROL_SOCK", ah_home.join("daemon.sock"))
        .env("AH_CLAUDE_BINARY", &claude)
        .env(
            "AH_REQUEST_CAPTURE_ROUTES",
            format!("api.anthropic.com=http://{}", provider.addr),
        )
        .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
        .env("AH_REQUEST_CAPTURE_OUT_DIR", &capture_dir)
        .env("AH_LLM_API_PROXY_BIN", &front)
        .env("AH_CMDTRACE_SHIM_PATH", &shim)
        .env("AH_LOG_LEVEL", "debug")
        // The operator's temporary directory, as on a workstation. A
        // development shell's `/tmp/nix-shell.*` is carried into the sandbox
        // read-only, where the wrapper cannot bind the recorder's
        // notification socket and exits (that socket's sandbox gap is
        // issues/2026-10-04-the-recorders-notification-socket-does-not-survive-the-sandbox.org).
        .env("TMPDIR", "/tmp")
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr).expect("stderr file"))
        .kill_on_drop(true);
    let mut child = command.spawn().expect("spawn ah claude");
    let status = tokio::time::timeout(LAUNCH_DEADLINE, child.wait())
        .await
        .unwrap_or_else(|_| panic!("ah claude did not finish; stderr {}", stderr.display()))
        .expect("wait for ah claude");
    let diagnostics = || {
        format!(
            "ah claude exited {status}; stdout {} / stderr {} (…{}); log {}",
            stdout.display(),
            stderr.display(),
            tail(&stderr, 3_000),
            home.join(".local/share/agent-harbor/agent-harbor.log").display(),
        )
    };
    assert!(status.success(), "{}", diagnostics());

    // ---- the agent ran in the sandbox, behind the wrapper, on the account ----
    let launch: Value = serde_json::from_str(
        &std::fs::read_to_string(agent_out.join("launch.json"))
            .unwrap_or_else(|_| panic!("the stand-in never ran; {}", diagnostics())),
    )
    .expect("the stand-in records JSON");
    let own_namespace = std::fs::read_link("/proc/self/ns/pid")
        .expect("this test's PID namespace")
        .to_string_lossy()
        .into_owned();
    assert!(
        launch["pid_namespace"].as_str().is_some_and(|ns| ns != own_namespace),
        "the agent ran in a PID namespace of its own (sandboxed): {launch}"
    );
    assert_eq!(
        launch["ingest_env"],
        json!([]),
        "the agent never holds the wrapper's ingest capability: {launch}"
    );
    assert!(
        launch["credential_source"].is_string(),
        "the stored account's credential was projected for the agent: {launch}"
    );
    assert_eq!(
        launch["steps"]["inference"],
        200,
        "{launch}; {}",
        diagnostics()
    );
    assert!(
        launch["steps"]["usage"].as_str().is_some_and(|line| line.contains(" 200 ")),
        "the usage call succeeded through the wrapper: {launch}"
    );
    assert_eq!(
        provider.state.inference_calls(),
        BTreeMap::from([(SANDBOXED_ACCOUNT.to_string(), 1)]),
    );

    // ---- what the daemon store received through the ingest endpoint ----
    // The wrapper flushes before it exits, and the daemon acknowledges only
    // committed batches, so the rows are there once the launch has exited.
    let db = Database::open(
        &format!("sqlite:{}", database.display()),
        &PoolConfig::default(),
    )
    .await
    .expect("open the daemon database");
    let account_id = format!("claude:{SANDBOXED_ACCOUNT}");
    let rows: Vec<LatestWindowRow> = AccountLimitStore::new(db.pool())
        .latest_windows(DEFAULT_TENANT_ID, Some(&account_id))
        .await
        .expect("read the account's limit windows");
    drop(db);
    let header_rows: Vec<&LatestWindowRow> = rows
        .iter()
        .filter(|row| row.values.source == LimitSource::ProxyHeader)
        .collect();
    let body_rows: Vec<&LatestWindowRow> = rows
        .iter()
        .filter(|row| {
            row.values.source == LimitSource::ProxyBody
                && row.values.source_detail.as_deref() == Some("/api/oauth/usage")
        })
        .collect();
    assert!(
        !header_rows.is_empty(),
        "a proxy_header row for {account_id}: {rows:#?}; {}",
        diagnostics()
    );
    assert!(
        !body_rows.is_empty(),
        "a proxy_body row for {account_id} from /api/oauth/usage: {rows:#?}; {}",
        diagnostics()
    );
    for secret in [FIXTURE_ACCESS_TOKEN, FIXTURE_REFRESH_TOKEN] {
        assert_eq!(occurrences_in_database(&database, secret), 0);
    }

    // ---- the wrapper was handed the ingest sink, never the database ----
    let argv: Vec<String> = std::fs::read(&argv_file)
        .unwrap_or_else(|_| {
            panic!(
                "the launch never ran the capture wrapper; {}",
                diagnostics()
            )
        })
        .split(|byte| *byte == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    assert_eq!(
        argv.first().map(String::as_str),
        Some("raw-tls-mitm-launch")
    );
    let separator = argv.iter().position(|arg| arg == "--").expect("the child command");
    let options = &argv[..separator];
    assert!(
        options.iter().all(|arg| !arg.starts_with("--account-limits-database")),
        "a sandboxed wrapper is never handed the daemon database: {argv:?}"
    );
    assert!(
        options.iter().any(|arg| arg == "--account-limits-ingest"),
        "it records through the ingest endpoint: {argv:?}"
    );
    assert!(
        argv.iter().all(|arg| !arg.contains("eyJ") && !arg.contains("AhSessionToken")),
        "no token is an argument: {argv:?}"
    );
    let option = |name: &str| {
        let prefix = format!("{name}=");
        options.iter().find_map(|arg| arg.strip_prefix(&prefix).map(str::to_string))
    };
    assert_eq!(option("--account-limits-agent").as_deref(), Some("claude"));
    assert_eq!(
        option("--credential-account").as_deref(),
        Some(SANDBOXED_ACCOUNT)
    );
    let device_id = option("--account-limits-device-id")
        .filter(|id| !id.trim().is_empty())
        .unwrap_or_else(|| panic!("the wrapper was given this device's id: {argv:?}"));
    for row in header_rows.iter().chain(&body_rows) {
        assert_eq!(row.values.account_id, account_id);
        assert_eq!(
            row.values.device_id, device_id,
            "stamped by the daemon with this device's id"
        );
    }
}
