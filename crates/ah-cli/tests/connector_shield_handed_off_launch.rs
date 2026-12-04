// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent and the recording front are scripts, like the rest of
// the transparent-capture launch harnesses.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

//! Department SaaS Connectors **M7f**, slice S1: a task the REST server
//! launches itself shields its connectors' data in the session's LLM proxy
//! (`specs/Department-SaaS-Connectors.md` § Outbound Secret Shielding for
//! Department Data, "Every launch path hands the patterns to the session's
//! proxy"; operator decision E).
//!
//! The REST server materializes a task's Extensions itself and hands the
//! connectors of the task's set that declare `shield_patterns` to the
//! launcher it spawns, as their Extension directories in
//! `AH_BROKERED_CONNECTOR_EXTENSIONS`
//! (`ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV`; the server's
//! half is `a_rest_task_hands_its_shield_pattern_connector_to_the_launcher` in
//! `crates/ah-rest-server/tests/task_create_extensions_consume.rs`). These tests
//! run the launcher's half for real: the real `ah claude --account <fixture>
//! --non-interactive --no-sandbox` started exactly as the server starts it,
//! with that variable naming a connector declaring `iban` and
//! `routing_number`.
//!
//! - [`a_handed_off_connectors_patterns_shield_the_rest_launched_session`][]: the
//!   launch wraps the agent in the real `llm-api-proxy raw-tls-mitm-launch`
//!   with one `--shield-department-pattern` per pattern, and a Messages
//!   request whose `tool_result` carries an IBAN and a routing number reaches
//!   the recording provider with `[AH_TKN_<hex>]` tokens only (leak oracle
//!   over raw, base64, hex and URL encodings).
//! - [`a_handed_off_connector_with_patterns_is_refused_without_the_shielding_proxy`][]:
//!   the same launch with request capture off (`--no-monitoring`) is refused,
//!   naming the patterns, and the agent never starts.
//!
//! # What is not real, and why
//!
//! - **The provider** is a plain-HTTP loopback server recording every request
//!   body, reached through the wrapper's capture route
//!   (`AH_REQUEST_CAPTURE_ROUTES`, the production seam the capture e2e tests
//!   use). The claim is what crossed the proxy toward the provider, which only
//!   a recording upstream can show; tests must not call real providers.
//! - **The agent** is a stand-in `claude`, pinned through the production
//!   `AH_CLAUDE_BINARY` seam (running the real Claude Code needs a real login).
//!   It sends one Messages request to the wrapper's listener as Claude Code
//!   does (`ANTHROPIC_BASE_URL`, the wrapper's CA from `NODE_EXTRA_CA_CERTS`).
//! - **The recording front** in front of `llm-api-proxy` only saves the argv
//!   the launcher built and `exec`s the real binary with it unchanged.
//! - **The stored account** is invented (`--account`, as in the AL2b capture
//!   test): a one-shot Claude launch needs a credential to start.
//!
//! Everything else is real: the `ah` launcher and its hand-over loading, the
//! shared pattern resolution, the wrapper, its MITM and the request shield.
//! The binaries come from the helper pre-build of `just test-rust-package
//! ah-cli` (`llm-api-proxy` and the command-trace shim next to `ah`). Each run
//! keeps its directory when it fails and prints its path.
//!
//! @spec specs/Department-SaaS-Connectors.md
//! @spec specs/Outbound-Secret-Shielding.md

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_credentials::{Account, AgentSoftware, CredentialsConfig, types::AccountRegistry};
use base64::Engine as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The invented stored Claude account the launch runs on.
const FIXTURE_ACCOUNT: &str = "m7f-handed-off-fixture";

/// The invented OAuth access token of [`FIXTURE_ACCOUNT`].
const FIXTURE_ACCESS_TOKEN: &str = "invented-oauth-access-m7f-0001";

/// The connector the REST server hands over.
const CONNECTOR: &str = "ledger-rest";

/// Invented department data, one value per declared pattern. The IBAN and the
/// routing number pass their checksums.
const IBAN: &str = "DE89370400440532013000";
const ROUTING: &str = "021000021";

/// How long one launch may take: a cold `ah` start on a loaded machine is
/// slow, and the assertions are about what crossed the proxy, not speed.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(180);

/// One run's directory, kept (with its path printed) when the test fails.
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

// ---------------------------------------------------------------------------
// The recording provider
// ---------------------------------------------------------------------------

/// Every `[AH_TKN_<12 hex>]` token in `text`, in order of first appearance.
fn tokens_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let bytes = text.as_bytes();
    let mut search = 0;
    while let Some(at) = text[search..].find("[AH_TKN_") {
        let start = search + at;
        let end = start + "[AH_TKN_".len() + 12 + 1;
        let shaped = end <= bytes.len()
            && bytes[end - 1] == b']'
            && bytes[start + 8..end - 1].iter().all(u8::is_ascii_hexdigit);
        if shaped {
            let token = text[start..end].to_string();
            if !found.contains(&token) {
                found.push(token);
            }
            search = end;
        } else {
            search = start + 8;
        }
    }
    found
}

/// A loopback HTTP/1.1 provider recording every request body and answering
/// with one assistant text block.
struct Provider {
    addr: SocketAddr,
    bodies: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind provider");
        let addr = listener.local_addr().expect("provider address");
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&bodies);
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let Some(body) = read_request_body(&mut stream).await else {
                        return;
                    };
                    recorded.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
                    let answer = json!({
                        "id": "msg_m7f_handed_off",
                        "type": "message",
                        "role": "assistant",
                        "model": "claude-fixture",
                        "content": [{ "type": "text", "text": "OK" }],
                        "stop_reason": "end_turn",
                        "usage": { "input_tokens": 10, "output_tokens": 1 }
                    })
                    .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                         connection: close\r\n\r\n{answer}",
                        answer.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { addr, bodies, task }
    }

    fn bodies(&self) -> Vec<String> {
        self.bodies.lock().unwrap().clone()
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Read one HTTP/1.1 request (content-length or chunked) and return its body.
async fn read_request_body(stream: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 16384];
    let header_end = loop {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(pos) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_ascii_lowercase();
    let mut rest = buffer[header_end + 4..].to_vec();
    if head.contains("transfer-encoding: chunked") {
        while !rest.windows(5).any(|window| window == b"0\r\n\r\n") {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 {
                break;
            }
            rest.extend_from_slice(&chunk[..read]);
        }
        let mut body = Vec::new();
        let mut cursor = 0;
        loop {
            let line_end = cursor + rest[cursor..].windows(2).position(|w| w == b"\r\n")?;
            let size = usize::from_str_radix(
                std::str::from_utf8(&rest[cursor..line_end]).ok()?.trim(),
                16,
            )
            .ok()?;
            if size == 0 {
                return Some(body);
            }
            let start = line_end + 2;
            body.extend_from_slice(rest.get(start..start + size)?);
            cursor = start + size + 2;
        }
    }
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while rest.len() < length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        rest.extend_from_slice(&chunk[..read]);
    }
    rest.truncate(length);
    Some(rest)
}

/// The leak oracle: the encodings of `value` found in `haystack` (raw,
/// standard and URL-safe base64, hex in both cases, URL encoding).
fn leaked_encodings(haystack: &str, value: &str) -> Vec<&'static str> {
    let url: String = value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect();
    [
        ("raw", value.to_string()),
        (
            "base64",
            base64::engine::general_purpose::STANDARD.encode(value),
        ),
        (
            "base64url",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value),
        ),
        ("hex", hex::encode(value)),
        ("HEX", hex::encode_upper(value)),
        ("url", url),
    ]
    .into_iter()
    .filter(|(_, encoded)| haystack.contains(encoded.as_str()))
    .map(|(name, _)| name)
    .collect()
}

// ---------------------------------------------------------------------------
// The launch
// ---------------------------------------------------------------------------

/// The stand-in `claude`: records that it ran into `<out>/launch.json`, then,
/// behind the wrapper, sends one Messages request whose `tool_result` carries
/// the connector's data, and records the answer's status.
const STAND_IN_CLAUDE_PY: &str = r#"
import json, os, ssl, sys, urllib.error, urllib.request

out = sys.argv[1]
base = os.environ.get("ANTHROPIC_BASE_URL")
record = {"anthropic_base_url": base, "status": None}

def save():
    with open(os.path.join(out, "launch.json"), "w") as f:
        json.dump(record, f)

def stored_token():
    for path in [os.path.join(os.environ.get("CLAUDE_CONFIG_DIR", ""), ".credentials.json"),
                 os.path.join(os.environ.get("HOME", ""), ".claude", ".credentials.json")]:
        try:
            with open(path) as f:
                return json.load(f)["claudeAiOauth"]["accessToken"]
        except Exception:
            pass
    return None

save()
token = stored_token()
if base:
    body = json.load(open(os.environ["M7F_REQUEST_BODY"]))
    context = ssl.create_default_context(cafile=os.environ.get("NODE_EXTRA_CA_CERTS"))
    request = urllib.request.Request(
        base.rstrip("/") + "/v1/messages?beta=true",
        data=json.dumps(body).encode(),
        headers={"content-type": "application/json", "anthropic-version": "2023-06-01",
                 "anthropic-beta": "oauth-2025-04-20",
                 "authorization": "Bearer " + (token or "none")},
        method="POST")
    try:
        with urllib.request.urlopen(request, context=context, timeout=60) as response:
            response.read()
            record["status"] = response.status
    except urllib.error.HTTPError as error:
        record["status"] = error.code
    except Exception as error:
        record["status"] = type(error).__name__ + ": " + str(error)
    save()
"#;

/// The Messages request the stand-in sends: the connector's tool result,
/// carrying an IBAN and a routing number, as a connector's read would put it
/// into the agent's context.
fn request_body() -> Value {
    json!({
        "model": "claude-fixture",
        "max_tokens": 16,
        "messages": [
            { "role": "user", "content": "Reconcile the ledger." },
            { "role": "assistant", "content": [{
                "type": "tool_use", "id": "toolu_m7f", "name": "ledger_rest.records.list",
                "input": {}
            }]},
            { "role": "user", "content": [{
                "type": "tool_result", "tool_use_id": "toolu_m7f",
                "content": format!(
                    "payee account {IBAN}, routing number {ROUTING}, amount 1200.00"
                )
            }]}
        ]
    })
}

/// The connector the REST server hands over: a read-only connector declaring
/// `iban` and `routing_number` and no MCP server or credential (so neither
/// the gateway nor the egress broker is involved), as the server's store holds
/// it.
fn install_connector(store: &Path) -> PathBuf {
    let dir = store.join(CONNECTOR);
    std::fs::create_dir_all(&dir).expect("create the connector directory");
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{CONNECTOR}\"\nversion = \"1.0.0\"\ndescription = \"{CONNECTOR} connector\"\n\
             categories = [\"saas-connector\"]\n\n[[skills]]\npath = \"SKILL.md\"\n\n\
             [connector_policy]\ndepartment = \"finance\"\n\
             allowed_egress_hosts = [\"api.{CONNECTOR}.example\"]\n\
             read_only_tools = [{{ tool = \"{tool}.records.list\", capability = \"ledger.read\" }}]\n\
             forbidden_tools = [\"*\"]\n\
             shield_patterns = [\"iban\", \"routing_number\"]\n",
            // A connector tool's segments name a capability, so they must be
            // lowercase ASCII letters, digits and '_' (the registry's naming
            // rule); the connector's own name may carry '-'.
            tool = CONNECTOR.replace('-', "_"),
        ),
    )
    .expect("write the connector manifest");
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {CONNECTOR}\n---\n# {CONNECTOR}\n"),
    )
    .expect("write the connector skill");
    dir
}

/// Store [`FIXTURE_ACCOUNT`] with its invented OAuth credential under
/// `ah_home`.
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
            "refreshToken": "invented-oauth-refresh-m7f-0001",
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
    // The `sh` half answers the launcher's version probe and drops the
    // command-trace shim the wrapper preloads (the stand-in reaches the
    // wrapper through its address, not the shim).
    ah_test_process_tree::write_executable(
        &program,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '2.1.272 (Claude Code)'; exit 0 ;; esac\n\
             unset DYLD_INSERT_LIBRARIES LD_PRELOAD\n\
             exec python3 {script} {out}\n",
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

/// A front for `llm-api-proxy` (`AH_LLM_API_PROXY_BIN`): it saves the argv the
/// launcher built to `argv_file`, NUL-separated, and `exec`s the real binary
/// with it unchanged.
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

/// Stop the daemon a launch started under `ah_home` (its `server.pid`).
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

/// The last `max` bytes of the file at `path`.
fn tail(path: &Path, max: usize) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let start = text.len().saturating_sub(max);
    text.get(start..).unwrap_or(&text).to_string()
}

/// What one launch left behind.
struct Launched {
    status: std::process::ExitStatus,
    stdout: PathBuf,
    stderr: PathBuf,
    agent_out: PathBuf,
    argv_file: PathBuf,
}

impl Launched {
    fn diagnostics(&self) -> String {
        format!(
            "ah claude exited {}; stdout {} (…{}); stderr {} (…{})",
            self.status,
            self.stdout.display(),
            tail(&self.stdout, 1_500),
            self.stderr.display(),
            tail(&self.stderr, 3_000)
        )
    }

    /// The argv the launcher built for `llm-api-proxy`, if it started one.
    fn wrapper_argv(&self) -> Option<Vec<String>> {
        std::fs::read(&self.argv_file).ok().map(|bytes| {
            bytes
                .split(|byte| *byte == 0)
                .filter(|arg| !arg.is_empty())
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect()
        })
    }

    /// What the stand-in agent recorded, if it ran.
    fn agent_record(&self) -> Option<Value> {
        std::fs::read_to_string(self.agent_out.join("launch.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
    }
}

/// The real `ah claude --account <fixture> --non-interactive --no-sandbox`,
/// started as the REST server starts its launcher for a task whose set holds
/// [`CONNECTOR`]: with its Extension directory in
/// `HANDED_OFF_CONNECTORS_ENV`. `extra_args` are added to the launch.
async fn launch_handed_off(dir: &Path, provider: &Provider, extra_args: &[&str]) -> Launched {
    let ah_home = dir.join("ah-home");
    let home = dir.join("home");
    let work = dir.join("work");
    let capture_dir = dir.join("capture");
    let sockets = dir.join("s");
    for directory in [&ah_home, &home, &work, &capture_dir, &sockets] {
        std::fs::create_dir_all(directory).expect("create a fixture directory");
    }
    std::fs::write(ah_home.join("config.toml"), "").expect("an empty Agent Harbor config");
    for git in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.email=m7f@example.invalid",
            "-c",
            "user.name=M7f",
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
    store_fixture_account(&ah_home).await;
    // The server's store, outside the launch's own `AH_HOME`: the launcher
    // resolves nothing of its own, and knows the connector only from the
    // hand-over.
    let connector = install_connector(&dir.join("server-store"));
    let (claude, agent_out) = write_stand_in_claude(dir);
    let (proxy, shim) = llm_api_proxy_and_shim();
    let argv_file = dir.join("llm-api-proxy.argv");
    let front = write_recording_proxy_front(dir, &proxy, &argv_file);
    let body_file = dir.join("request.json");
    std::fs::write(&body_file, request_body().to_string()).expect("write the request body");

    let stdout = dir.join("ah-claude.stdout");
    let stderr = dir.join("ah-claude.stderr");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    insulate(&mut command);
    command
        .arg("claude")
        .arg("Reconcile the ledger.")
        .args(["--account", FIXTURE_ACCOUNT])
        .args(["--non-interactive", "--no-sandbox"])
        .args(["--fs-snapshots", "disable"])
        .args(extra_args)
        .current_dir(&work)
        .env("HOME", &home)
        .env(ah_core::AH_TEST_HOME_ENV, &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", &ah_home)
        .env("AH_SOCKET_DIR", &sockets)
        .env(ah_account_limits::api_collectors::LOOPBACK_ONLY_ENV, "1")
        .env("AH_CLAUDE_BINARY", &claude)
        .env(
            ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV,
            std::env::join_paths([&connector]).expect("a path list"),
        )
        .env("M7F_REQUEST_BODY", &body_file)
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
    let _daemon = DaemonStop(ah_home.clone());
    let mut child = command.spawn().expect("spawn ah claude");
    let status = tokio::time::timeout(LAUNCH_DEADLINE, child.wait())
        .await
        .unwrap_or_else(|_| panic!("ah claude did not finish; stderr {}", stderr.display()))
        .expect("wait for ah claude");
    Launched {
        status,
        stdout,
        stderr,
        agent_out,
        argv_file,
    }
}

/// M7f S1: the launcher a REST server spawns for a task whose connector
/// declares `iban` and `routing_number` hands both to the session's real
/// `llm-api-proxy` (one `--shield-department-pattern` each, before the child
/// command), and the connector data in a `tool_result` reaches the provider
/// as distinct `[AH_TKN_<hex>]` tokens only. Before S1 the server refused the
/// task, and a launcher handed the connector put no pattern on the proxy's
/// command line, so the IBAN reached the provider raw.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handed_off_connectors_patterns_shield_the_rest_launched_session() {
    let dir = RunDir::new();
    let provider = Provider::start().await;
    let launched = launch_handed_off(dir.path(), &provider, &[]).await;
    assert!(launched.status.success(), "{}", launched.diagnostics());

    let record = launched
        .agent_record()
        .unwrap_or_else(|| panic!("the stand-in never ran; {}", launched.diagnostics()));
    assert!(
        record["anthropic_base_url"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://")),
        "the agent was pointed at the capture wrapper: {record}; {}",
        launched.diagnostics()
    );
    assert_eq!(
        record["status"],
        200,
        "{record}; {}",
        launched.diagnostics()
    );

    // What reached the provider first: the leak oracle is the claim, and it
    // must not depend on how the launcher built the wrapper's command line.
    let bodies = provider.bodies();
    assert_eq!(
        bodies.len(),
        1,
        "one request reached the provider: {bodies:?}"
    );
    let body = &bodies[0];
    for (name, value) in [("IBAN", IBAN), ("routing number", ROUTING)] {
        let leaks = leaked_encodings(body, value);
        assert!(
            leaks.is_empty(),
            "the {name} reached the provider ({leaks:?}): {body}"
        );
    }
    let tokens = tokens_in(body);
    assert!(
        tokens.len() >= 2,
        "the provider received a distinct token for each value: {tokens:?} in {body}"
    );
    assert!(
        body.contains("amount 1200.00"),
        "the tool result itself reached the provider: {body}"
    );

    let argv = launched.wrapper_argv().unwrap_or_else(|| {
        panic!(
            "the launch never ran the capture wrapper; {}",
            launched.diagnostics()
        )
    });
    assert_eq!(
        argv.first().map(String::as_str),
        Some("raw-tls-mitm-launch")
    );
    let separator = argv.iter().position(|arg| arg == "--").expect("the child command");
    let carried: Vec<&str> = argv[..separator]
        .windows(2)
        .filter(|pair| pair[0] == "--shield-department-pattern")
        .map(|pair| pair[1].as_str())
        .collect();
    assert_eq!(
        carried,
        ["iban", "routing_number"],
        "the session's proxy is given the handed-over connector's patterns: {argv:?}"
    );
}

/// M7f S1: the same hand-over with request capture off (`--no-monitoring`, so
/// no `llm-api-proxy` wraps the agent) is refused before the agent starts,
/// naming the patterns: a connector that declares patterns never runs
/// unshielded on this path. Before S1 the launcher was handed no pattern and
/// started the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handed_off_connector_with_patterns_is_refused_without_the_shielding_proxy() {
    let dir = RunDir::new();
    let provider = Provider::start().await;
    let launched = launch_handed_off(dir.path(), &provider, &["--no-monitoring"]).await;
    assert!(
        !launched.status.success(),
        "the unshielded launch is refused; {}",
        launched.diagnostics()
    );
    // The launch runs inside the recorder's terminal, so its refusal reaches
    // the recorder's stdout; either stream counts.
    let output = format!(
        "{}{}",
        std::fs::read_to_string(&launched.stdout).unwrap_or_default(),
        std::fs::read_to_string(&launched.stderr).unwrap_or_default()
    );
    assert!(
        output.contains("declare shield_patterns [\"iban\", \"routing_number\"]")
            && output.contains("transparent request capture is off"),
        "the refusal names the patterns and the reason; {}",
        launched.diagnostics()
    );
    assert!(
        launched.agent_record().is_none(),
        "the agent never started; {}",
        launched.diagnostics()
    );
    assert!(provider.bodies().is_empty(), "nothing reached the provider");
}
