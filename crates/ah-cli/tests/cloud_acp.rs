// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah acp agent claude-web`: Claude Code for web sessions as an ACP agent
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: cloud sessions as
//! an ACP agent (CLD-M13)", CLD-AREQ20; milestone CLD-M13 of
//! `milestones/2026-11-19-Cloud-Sessions.milestones.org`).
//!
//! Real ACP on one side, the fixture API server on the other: the real `ah`
//! binary is the adapter, and the ACP client is the SDK's
//! `ClientSideConnection` over the adapter's stdin and stdout (or, for the
//! bridge test, the real `ah acp client`).
//!
//! # Mocks
//!
//! * **The cloud-session API** is a stateful fixture on 127.0.0.1 (reached
//!   through `AH_CLAUDE_CLOUD_BASE_URL`, as the client's own tests reach
//!   theirs). It stores each session's events and answers the events walk,
//!   the session read and `POST …/events` in the shapes of the verified
//!   surface; a posted event is stored like the real service stores a
//!   client's event, and each test scripts what the "worker" appends in
//!   answer (assistant text, tool calls, a `can_use_tool` request, a
//!   `result`). A real session would spend a real account's usage, and the
//!   adapter's mapping is what is under test, not Anthropic's worker. The
//!   payload shapes are those of the scrubbed captures in
//!   `crates/ah-claude-cloud/tests/fixtures/` (`real_events_*`).
//! * **`claude`** is the launcher tests' fake (`cloud_launch.rs`): it needs
//!   a terminal, logs its prompt, and prints the three lines of a created
//!   session (`session_01Acp<n>`).
//! * **GitHub** is a local bare repository behind `https://github.com/…`
//!   (`url.<dir>.insteadOf`), so the launcher's real clone runs.
//! * **The preflight** is a passing record written to the registry, as a
//!   preflight writes it; the preflight itself is CLD-M3's and tested there.
//!
//! Everything else is real: the binary, its configuration, the registry
//! (SQLite under a temporary `AH_HOME`), the launcher's slots and clone, the
//! pty, the approval policy and the watcher's event log.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // The failure log prints its path.

#[path = "../../ah-claude-cloud/tests/common/mod.rs"]
mod common;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::{self as acp, Agent as _};
use ah_cli::cloud::registry::Registry;
use ah_domain_types::cloud_account::{CloudAccountRecord, CloudPreflightRecord};
use ah_process_output::ReliableOutput;
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use common::{FAR_FUTURE_MS, TOKEN, config_dir_with_credentials};
use serde_json::{Value, json};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

const ORG: &str = "org-11111111-2222";
const ACCOUNT: &str = "acct-a";
const DEMO: &str = "https://github.com/example-org/demo-repo";
const DEMO_ID: &str = "github.com/example-org/demo-repo";
/// The cloud session the fake `claude`'s first launch creates.
const LAUNCHED: &str = "session_01Acp1";

// ---------------------------------------------------------------------------
// Logs

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: Mutex<std::fs::File>,
}

impl TestLog {
    fn new(name: &str) -> Arc<Self> {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-acp-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Arc::new(Self {
            path,
            file: Mutex::new(file),
        })
    }

    fn line(&self, text: impl AsRef<str>) {
        let mut file = self.file.lock().expect("log");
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

// ---------------------------------------------------------------------------
// The stateful fixture of the cloud-session API

/// Event payloads in the shapes of the captures.
mod payload {
    use serde_json::{Value, json};

    pub fn user_text(uuid: &str, text: &str) -> Value {
        json!({"type": "user", "uuid": uuid, "parent_tool_use_id": null,
               "message": {"role": "user", "content": text}})
    }

    pub fn assistant_text(text: &str) -> Value {
        json!({"type": "assistant", "message": {"role": "assistant", "type": "message",
               "content": [{"type": "text", "text": text}]}})
    }

    pub fn tool_use(id: &str, name: &str, input: Value) -> Value {
        json!({"type": "assistant", "message": {"role": "assistant", "type": "message",
               "content": [{"type": "tool_use", "id": id, "name": name, "input": input,
                            "caller": {"type": "direct"}}]}})
    }

    pub fn tool_result(id: &str, text: &str) -> Value {
        json!({"type": "user", "message": {"role": "user",
               "content": [{"type": "tool_result", "tool_use_id": id, "content": text}]}})
    }

    pub fn can_use_tool(request_id: &str, tool_use_id: &str, command: &str) -> Value {
        json!({"type": "control_request", "request_id": request_id,
               "request": {"subtype": "can_use_tool", "tool_name": "Bash",
                           "tool_use_id": tool_use_id,
                           "input": {"command": command, "description": "run it"}}})
    }

    pub fn rate_limit(status: &str) -> Value {
        json!({"type": "rate_limit_event", "rate_limit_info": {
        "status": status, "rateLimitType": "five_hour", "resetsAt": 4_102_444_800i64,
        "unifiedWindows": {
            "five_hour": {"utilization": 1.0, "resetsAt": 4_102_444_800i64, "status": status},
            "seven_day": {"utilization": 0.4, "resetsAt": 4_102_444_800i64, "status": "allowed"}
        }}})
    }

    pub fn result() -> Value {
        json!({"type": "result", "subtype": "success", "is_error": false})
    }
}

/// One session as the fixture holds it.
struct Sim {
    id: String,
    worker: String,
    status: String,
    events: Vec<Value>,
}

impl Sim {
    fn new(id: &str, worker: &str) -> Self {
        Self {
            id: id.to_owned(),
            worker: worker.to_owned(),
            status: "active".to_owned(),
            events: Vec::new(),
        }
    }

    /// Appends one event with the next sequence number (a digit string, as
    /// live), and answers that number.
    fn push(&mut self, payload: Value) -> u64 {
        let seq = self.events.len() as u64 + 1;
        let kind = payload["type"].as_str().unwrap_or("system").to_owned();
        self.events.push(json!({
            "sequence_num": seq.to_string(),
            "event_type": kind,
            "payload": payload,
            "created_at": chrono::Utc::now().to_rfc3339(),
            "source": "worker",
            "event_id": format!("00000000-0000-4000-8000-{seq:012}"),
        }));
        seq
    }

    fn session_json(&self) -> Value {
        json!({
            "id": self.id,
            "title": format!("Task {}", self.id),
            "status": self.status,
            "worker_status": self.worker,
            "status_bucket": if self.worker == "idle" { "blocked" } else { "working" },
            "session_url": format!("https://claude.ai/code/{}", self.id),
            "environment_kind": "anthropic_cloud",
            "config": {"sources": [{"type": "git_repository", "url": DEMO}]},
            "external_metadata": {"current_branches": {}},
            "last_event_at": chrono::Utc::now().to_rfc3339(),
        })
    }
}

/// What the "worker" does when the adapter posts an event to a session.
type React = Arc<dyn Fn(&mut Sim, &Value) + Send + Sync>;

#[derive(Default)]
struct World {
    sessions: HashMap<String, Sim>,
    reactions: HashMap<String, React>,
    /// Every `POST …/events` body, by session.
    posted: Vec<(String, Value)>,
}

#[derive(Clone, Default)]
struct Cloud(Arc<Mutex<World>>);

impl Cloud {
    fn add(&self, sim: Sim, react: React) {
        let mut world = self.0.lock().expect("world");
        world.reactions.insert(sim.id.clone(), react);
        world.sessions.insert(sim.id.clone(), sim);
    }

    fn posted(&self, session: &str) -> Vec<Value> {
        let world = self.0.lock().expect("world");
        world
            .posted
            .iter()
            .filter(|(s, _)| s == session)
            .map(|(_, b)| b.clone())
            .collect()
    }

    async fn serve(&self) -> (url::Url, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let app = Router::new().fallback(handle).with_state(self.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });
        (
            url::Url::parse(&format!("http://{addr}")).expect("url"),
            task,
        )
    }
}

fn json_response(status: StatusCode, body: Value) -> Response {
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

async fn handle(State(cloud): State<Cloud>, method: Method, uri: Uri, body: Bytes) -> Response {
    let query: HashMap<String, String> = uri
        .query()
        .map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect())
        .unwrap_or_default();
    let parts: Vec<&str> = uri.path().trim_start_matches('/').split('/').collect();
    let mut world = cloud.0.lock().expect("world");
    let not_found = || {
        json_response(
            StatusCode::NOT_FOUND,
            json!({"error": {"type": "not_found_error", "message": "no such session"}}),
        )
    };
    match (method.clone(), parts.as_slice()) {
        (Method::GET, ["v1", "code", "sessions", id]) => match world.sessions.get(*id) {
            Some(sim) => json_response(StatusCode::OK, sim.session_json()),
            None => not_found(),
        },
        (Method::GET, ["v1", "code", "sessions", id, "events"]) => {
            let Some(sim) = world.sessions.get(*id) else {
                return not_found();
            };
            let after: usize = query.get("cursor").and_then(|c| c.parse().ok()).unwrap_or(0);
            let desc = query.get("sort_order").map(String::as_str) == Some("desc");
            let mut data: Vec<Value> = sim.events.iter().skip(after).take(50).cloned().collect();
            if desc {
                data = sim.events.iter().rev().take(50).cloned().collect();
            }
            let next = data.last().and_then(|e| e["sequence_num"].as_str()).map(str::to_owned);
            json_response(StatusCode::OK, json!({"data": data, "next_cursor": next}))
        }
        (Method::POST, ["v1", "code", "sessions", id, "events"]) => {
            let id = (*id).to_owned();
            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            world.posted.push((id.clone(), parsed.clone()));
            let react = world.reactions.get(&id).cloned();
            let Some(sim) = world.sessions.get_mut(&id) else {
                return not_found();
            };
            let event = parsed["events"][0]["payload"].clone();
            let seq = sim.push(event.clone());
            if let Some(react) = react {
                react(sim, &event);
            }
            json_response(
                StatusCode::CREATED,
                json!({"results": [{"sequence_num": seq.to_string()}]}),
            )
        }
        (Method::POST, ["v1", "code", "sessions", id, "archive"]) => {
            let Some(sim) = world.sessions.get_mut(*id) else {
                return not_found();
            };
            sim.status = "archived".to_owned();
            sim.worker = "idle".to_owned();
            json_response(StatusCode::OK, json!({}))
        }
        _ => json_response(
            StatusCode::IM_A_TEAPOT,
            json!({"error": {"code": "no_fixture", "message": format!("{method} {uri}")}}),
        ),
    }
}

/// A worker that answers nothing.
fn inert() -> React {
    Arc::new(|_, _| {})
}

// ---------------------------------------------------------------------------
// The environment: home, configuration, GitHub, the fake `claude`

/// The fake `claude` of `cloud_launch.rs`, printing `session_01Acp<n>`.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
if [ ! -t 1 ]; then echo "Error: --cloud requires an interactive terminal." >&2; exit 1; fi
count_file="$FAKE_CLAUDE_HOME/claude-count"
n=$(( $(cat "$count_file" 2>/dev/null || echo 0) + 1 ))
echo "$n" > "$count_file"
{ echo "call=$n"; echo "prompt=$2"; echo "--end--"; } >> "$FAKE_CLAUDE_HOME/claude-calls.log"
id="session_01Acp$n"
printf 'Created cloud session: Task %s\r\n' "$n"
printf 'View: https://claude.ai/code/%s?from=cli&m=0\r\n' "$id"
printf 'Resume with: claude --teleport %s\r\n' "$id"
"#;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .reliable_output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

struct Env {
    home: tempfile::TempDir,
    _credentials: tempfile::TempDir,
}

impl Env {
    /// The home, the "GitHub" repository, the account's config dir, and the
    /// configuration; `rules` is the `[[cloud.approval.rules]]` text.
    fn new(rules: &str) -> Self {
        let home = tempfile::tempdir().expect("home");
        let root = home.path();
        for dir in ["ah", "bin", "github/example-org", "work"] {
            std::fs::create_dir_all(root.join(dir)).expect("dirs");
        }
        let work = root.join("work");
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("README"), "demo").expect("write");
        git(&work, &["add", "README"]);
        git(&work, &["commit", "-q", "-m", "demo"]);
        let bare = root.join("github/example-org/demo-repo");
        git(
            root,
            &[
                "clone",
                "-q",
                "--bare",
                work.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        std::fs::write(
            root.join("gitconfig"),
            format!(
                "[url \"{}/\"]\n\tinsteadOf = https://github.com/\n[protocol \"file\"]\n\tallow = always\n",
                root.join("github").display()
            ),
        )
        .expect("gitconfig");
        let claude = root.join("bin/claude");
        std::fs::write(&claude, FAKE_CLAUDE).expect("fake claude");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
        let (credentials, file) = config_dir_with_credentials(FAR_FUTURE_MS);
        let account_dir = root.join("accounts").join(ACCOUNT);
        std::fs::create_dir_all(&account_dir).expect("account dir");
        std::fs::copy(&file, account_dir.join(".credentials.json")).expect("credentials");
        std::fs::write(
            account_dir.join(".claude.json"),
            json!({"oauthAccount": {"organizationUuid": ORG, "emailAddress": "a@example.com"}})
                .to_string(),
        )
        .expect(".claude.json");
        let toml = format!(
            "[cloud.launch]\nlaunch-timeout = \"20s\"\nmin-spacing = \"1s\"\nmax-load = 100000.0\n\
             [cloud.accounts.{ACCOUNT}]\nclaude-config-dir = \"{}\"\n\
             [cloud.accounts.acct-b]\nclaude-config-dir = \"{}\"\n{rules}",
            account_dir.display(),
            root.join("accounts/acct-b").display(),
        );
        // The configuration is read from `$AH_HOME/config.toml` and, for an
        // adapter started under another HOME-derived root, from the XDG one.
        std::fs::write(root.join("ah/config.toml"), &toml).expect("config.toml");
        Self {
            home,
            _credentials: credentials,
        }
    }

    fn root(&self) -> &Path {
        self.home.path()
    }

    async fn registry(&self) -> Registry {
        Registry::open(&self.root().join("ah/state.db"), None).await.expect("registry")
    }

    /// A passing preflight of `ACCOUNT` for the demo repository, now.
    async fn seed_preflight(&self) {
        let record = CloudPreflightRecord {
            account: ACCOUNT.to_owned(),
            host: "test-host".to_owned(),
            checked_at_ms: chrono::Utc::now().timestamp_millis(),
            passed: true,
            repos: vec![DEMO_ID.to_owned()],
            batch_size: 1,
            session_share: 0.003,
            session_share_source: "configured".to_owned(),
            ..CloudPreflightRecord::default()
        };
        self.registry()
            .await
            .record_account(&[CloudAccountRecord::Preflight(record)])
            .await
            .expect("seed the preflight");
    }

    fn claude_prompts(&self) -> Vec<String> {
        std::fs::read_to_string(self.root().join("claude-calls.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix("prompt=").map(str::to_owned))
            .collect()
    }

    /// The environment every `ah` of the test runs with.
    fn apply(&self, command: &mut tokio::process::Command, base: &url::Url) {
        let root = self.root();
        let mut dirs = vec![root.join("bin")];
        if let Some(path) = std::env::var_os("PATH") {
            dirs.extend(std::env::split_paths(&path));
        }
        let path = std::env::join_paths(dirs).expect("PATH");
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            if ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE"].iter().any(|p| name.starts_with(p))
                || name == "TMUX"
                || name == "TMUX_PANE"
            {
                command.env_remove(name);
            }
        }
        command
            .env("HOME", root)
            .env("AH_HOME", root.join("ah"))
            .env("AH_LOG_FILE", root.join("ah.log"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env(
                "AH_CLAUDE_CLOUD_BASE_URL",
                base.as_str().trim_end_matches('/'),
            )
            .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("FAKE_CLAUDE_HOME", root)
            .env("USER", "tester")
            .env("PATH", path)
            // An ambient token the adapter must never use: each account
            // reads its own config dir.
            .env(
                "CLAUDE_CODE_OAUTH_TOKEN",
                "sk-ant-oat01-AMBIENT-must-not-be-used",
            );
    }
}

// ---------------------------------------------------------------------------
// The ACP client

/// What the client saw, and how it answers permission requests.
#[derive(Default)]
struct Seen {
    updates: Vec<acp::SessionNotification>,
    permissions: Vec<acp::RequestPermissionRequest>,
}

struct RecordingClient {
    seen: Rc<RefCell<Seen>>,
    log: Arc<TestLog>,
    /// The option id to choose; the first offered one when absent.
    choose: Option<String>,
}

#[async_trait::async_trait(?Send)]
impl acp::Client for RecordingClient {
    async fn request_permission(
        &self,
        args: acp::RequestPermissionRequest,
    ) -> Result<acp::RequestPermissionResponse, acp::Error> {
        self.log.line(format!("permission: {}", json!(&args)));
        let option = self
            .choose
            .clone()
            .filter(|want| args.options.iter().any(|o| o.id.0.as_ref() == want))
            .or_else(|| args.options.first().map(|o| o.id.0.to_string()))
            .unwrap_or_default();
        self.seen.borrow_mut().permissions.push(args);
        Ok(acp::RequestPermissionResponse {
            outcome: acp::RequestPermissionOutcome::Selected {
                option_id: acp::PermissionOptionId(option.into()),
            },
            meta: None,
        })
    }

    async fn session_notification(&self, args: acp::SessionNotification) -> Result<(), acp::Error> {
        self.log.line(format!("update: {}", json!(&args)));
        self.seen.borrow_mut().updates.push(args);
        Ok(())
    }
}

/// The adapter process and the client connection to it.
struct Adapter {
    conn: acp::ClientSideConnection,
    seen: Rc<RefCell<Seen>>,
    child: tokio::process::Child,
}

impl Adapter {
    /// Starts `ah acp agent claude-web <args>` and initializes ACP.
    async fn start(
        env: &Env,
        base: &url::Url,
        args: &[&str],
        choose: Option<&str>,
        log: &Arc<TestLog>,
    ) -> Self {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(["acp", "agent", "claude-web", "--poll-interval-ms", "100"])
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::fs::File::create(env.root().join("adapter.stderr")).expect("stderr"))
            .kill_on_drop(true);
        env.apply(&mut command, base);
        let mut child = command.spawn().expect("start the adapter");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let seen = Rc::new(RefCell::new(Seen::default()));
        let client = RecordingClient {
            seen: seen.clone(),
            log: log.clone(),
            choose: choose.map(str::to_owned),
        };
        let (conn, io) =
            acp::ClientSideConnection::new(client, stdin.compat_write(), stdout.compat(), |f| {
                tokio::task::spawn_local(f);
            });
        tokio::task::spawn_local(async move {
            let _ = io.await;
        });
        let init = conn
            .initialize(acp::InitializeRequest {
                protocol_version: acp::VERSION,
                client_capabilities: acp::ClientCapabilities::default(),
                meta: None,
            })
            .await
            .expect("initialize");
        assert!(init.agent_capabilities.load_session, "{init:?}");
        assert_eq!(
            init.agent_capabilities.meta.as_ref().expect("meta")["agent.harbor"]["providerSession"]
                ["provider"],
            "claude-web"
        );
        Self { conn, seen, child }
    }

    async fn new_session(
        &self,
        meta: Option<Value>,
    ) -> Result<acp::NewSessionResponse, acp::Error> {
        self.conn
            .new_session(acp::NewSessionRequest {
                cwd: std::env::temp_dir(),
                mcp_servers: Vec::new(),
                meta,
            })
            .await
    }

    async fn prompt(&self, session: &acp::SessionId, text: &str) -> acp::PromptResponse {
        tokio::time::timeout(
            Duration::from_secs(60),
            self.conn.prompt(acp::PromptRequest {
                session_id: session.clone(),
                prompt: vec![acp::ContentBlock::from(text)],
                meta: None,
            }),
        )
        .await
        .expect("the turn ends in time")
        .expect("prompt")
    }

    /// The texts of the agent message chunks seen so far.
    fn agent_texts(&self) -> Vec<String> {
        self.chunks(|u| match u {
            acp::SessionUpdate::AgentMessageChunk { content } => Some(content),
            _ => None,
        })
    }

    fn user_texts(&self) -> Vec<String> {
        self.chunks(|u| match u {
            acp::SessionUpdate::UserMessageChunk { content } => Some(content),
            _ => None,
        })
    }

    fn chunks(
        &self,
        pick: impl Fn(&acp::SessionUpdate) -> Option<&acp::ContentBlock>,
    ) -> Vec<String> {
        self.seen
            .borrow()
            .updates
            .iter()
            .filter_map(|n| pick(&n.update))
            .filter_map(|c| match c {
                acp::ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .collect()
    }

    /// The `_meta["agent.harbor"].cloud` of every session info update.
    fn cloud_infos(&self) -> Vec<Value> {
        self.seen
            .borrow()
            .updates
            .iter()
            .filter_map(|n| match &n.update {
                acp::SessionUpdate::SessionInfoUpdate(info) => {
                    info.meta.as_ref().map(|m| m["agent.harbor"]["cloud"].clone())
                }
                _ => None,
            })
            .collect()
    }

    async fn stop(mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

fn error_code(error: &acp::Error) -> String {
    error
        .data
        .as_ref()
        .and_then(|d| d["code"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// Runs `body` on a `LocalSet` (the SDK spawns its tasks locally).
async fn local<F: std::future::Future<Output = ()>>(body: F) {
    tokio::task::LocalSet::new().run_until(body).await;
}

/// A launched session whose first turn reads a file and finishes.
fn launched_reading_session() -> Sim {
    let mut sim = Sim::new(LAUNCHED, "idle");
    sim.push(payload::user_text("u-launch", "Fix it"));
    sim.push(json!({"type": "system", "subtype": "init", "session_id": "x"}));
    sim.push(payload::assistant_text("Looking at it."));
    sim.push(payload::tool_use(
        "toolu_1",
        "Read",
        json!({"file_path": "README"}),
    ));
    sim.push(payload::tool_result("toolu_1", "demo"));
    sim.push(payload::assistant_text("Done."));
    sim.push(payload::result());
    sim
}

/// A worker that answers a user message with one reply and a result.
fn replying() -> React {
    Arc::new(|sim: &mut Sim, event: &Value| {
        if event["type"] == "user" {
            let text = event["message"]["content"].as_str().unwrap_or_default().to_owned();
            sim.push(payload::assistant_text(&format!("Reply to: {text}")));
            sim.push(payload::result());
            sim.worker = "idle".to_owned();
        }
    })
}

// ---------------------------------------------------------------------------
// The tests

/// `session/new` chooses the account through the preflight gate (an account
/// without a preflight is refused before anything is launched); the first
/// prompt launches through the launcher with that prompt, and the turn's
/// text, tool call, tool result and state arrive as `session/update`.
///
/// Falsifying mutation: make `ClaudeWeb::prompt` skip
/// `self.follow(..)` and answer `TurnEnd::end_turn(None)` right after the
/// launch — no update of the turn arrives and the text assertions fail;
/// or drop `self.gate(..)` from `Launcher::select_account` — `acct-b` is no
/// longer refused with `no_preflight`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_session_new_launches_a_cloud_session_and_streams_updates() {
    let log = TestLog::new("new-launches");
    let env = Env::new("");
    env.seed_preflight().await;
    let cloud = Cloud::default();
    cloud.add(launched_reading_session(), inert());
    let (base, _server) = cloud.serve().await;

    local(async {
        let adapter = Adapter::start(
            &env,
            &base,
            &["--account", ACCOUNT, "--repo", DEMO],
            None,
            &log,
        )
        .await;

        // An account without a passing preflight is refused at session/new.
        let refused = adapter
            .new_session(Some(
                json!({"agent.harbor": {"cloud": {"account": "acct-b"}}}),
            ))
            .await
            .expect_err("acct-b has no preflight");
        assert_eq!(error_code(&refused), "no_preflight", "{refused:?}");
        assert!(env.claude_prompts().is_empty(), "nothing launched");

        let created = adapter.new_session(None).await.expect("session/new");
        let meta = created.meta.clone().expect("meta");
        assert_eq!(meta["agent.harbor"]["cloud"]["account"], ACCOUNT);
        assert_eq!(meta["agent.harbor"]["cloud"]["state"], "not-launched");
        assert!(
            env.claude_prompts().is_empty(),
            "session/new launches nothing"
        );

        let end = adapter.prompt(&created.session_id, "Fix it").await;
        assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
        assert_eq!(
            env.claude_prompts(),
            vec!["Fix it".to_owned()],
            "launched once"
        );

        assert_eq!(adapter.agent_texts(), vec!["Looking at it.", "Done."]);
        assert!(
            adapter.user_texts().is_empty(),
            "the launch prompt is not echoed"
        );
        {
            let seen = adapter.seen.borrow();
            let call = seen
                .updates
                .iter()
                .find_map(|n| match &n.update {
                    acp::SessionUpdate::ToolCall(c) => Some(c.clone()),
                    _ => None,
                })
                .expect("a tool call");
            assert_eq!(call.id.0.as_ref(), "toolu_1");
            assert_eq!(call.title, "Read: README");
            assert_eq!(call.kind, acp::ToolKind::Read);
            assert!(seen.updates.iter().any(|n| matches!(&n.update,
                acp::SessionUpdate::ToolCallUpdate(u)
                    if u.id.0.as_ref() == "toolu_1"
                        && u.fields.status == Some(acp::ToolCallStatus::Completed))));
        }
        let infos = adapter.cloud_infos();
        assert!(
            infos.iter().any(|i| i["sessionId"] == LAUNCHED),
            "{infos:?}"
        );
        assert!(
            infos.iter().any(|i| i["state"] == "idle" && i["account"] == ACCOUNT),
            "{infos:?}"
        );
        let ended = end.meta.expect("end meta");
        assert_eq!(ended["agent.harbor"]["cloud"]["result"], "success");

        // The launch is recorded with its launch facts.
        let record =
            env.registry().await.get_local(LAUNCHED).await.expect("read").expect("recorded");
        assert_eq!(record.account, ACCOUNT);
        assert_eq!(record.task_key, created.session_id.0.as_ref());
        assert!(record.batch_id.starts_with("acp-"), "{record:?}");
        adapter.stop().await;
    })
    .await;
    assert!(
        !std::fs::read_to_string(env.root().join("adapter.stderr"))
            .unwrap_or_default()
            .contains(TOKEN),
        "token printed"
    );
}

/// A later prompt posts exactly one user event, with its text, to the
/// launched session; the reply arrives and the adapter's own message is not
/// echoed back as a user chunk.
///
/// Falsifying mutation: post the message twice in `ClaudeWeb::prompt`, or
/// drop `st.mapper.own_message(..)` — the posted count or the echo
/// assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_prompt_posts_one_user_event() {
    let log = TestLog::new("prompt-posts-one");
    let env = Env::new("");
    env.seed_preflight().await;
    let cloud = Cloud::default();
    cloud.add(launched_reading_session(), replying());
    let (base, _server) = cloud.serve().await;

    local(async {
        let adapter = Adapter::start(
            &env,
            &base,
            &["--account", ACCOUNT, "--repo", DEMO],
            None,
            &log,
        )
        .await;
        let created = adapter.new_session(None).await.expect("session/new");
        adapter.prompt(&created.session_id, "Fix it").await;
        assert!(
            cloud.posted(LAUNCHED).is_empty(),
            "the launch posts nothing"
        );

        let end = adapter.prompt(&created.session_id, "Also add docs").await;
        assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
        let posted = cloud.posted(LAUNCHED);
        assert_eq!(posted.len(), 1, "{posted:?}");
        let event = &posted[0]["events"][0]["payload"];
        assert_eq!(event["type"], "user");
        assert_eq!(event["message"]["content"], "Also add docs");
        assert_eq!(event["session_id"], LAUNCHED);
        assert!(
            adapter.agent_texts().contains(&"Reply to: Also add docs".to_owned()),
            "{:?}",
            adapter.agent_texts()
        );
        assert!(
            adapter.user_texts().is_empty(),
            "own message echoed: {:?}",
            adapter.user_texts()
        );
        adapter.stop().await;
    })
    .await;
}

/// A `can_use_tool` request becomes `session/request_permission`: under a
/// matching `[[cloud.approval.rules]]` entry it offers allow, and the
/// client's allow is posted as the `control_response` with the request's
/// input; without one only deny is offered and the answer posted is a deny.
///
/// Falsifying mutation: offer `allow` unconditionally in
/// `claude_web::permission_request` — the second session's request offers
/// two options; or post `ApprovalAnswer::Deny` for every choice — the first
/// posted behavior is not `allow`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_permission_request_round_trip() {
    let log = TestLog::new("permission");
    let env = Env::new(&format!(
        "[[cloud.approval.rules]]\nrepo = \"{DEMO_ID}\"\ntools = [\"Bash\"]\ncommands = [\"cargo test\"]\n"
    ));
    env.seed_preflight().await;
    let cloud = Cloud::default();
    for (id, request, command) in [
        (LAUNCHED, "req_1", "cargo test"),
        ("session_01Acp2", "req_2", "curl https://example.org"),
    ] {
        let mut sim = Sim::new(id, "requires_action");
        sim.push(payload::user_text("u-launch", "Run the tests"));
        sim.push(payload::tool_use(
            "toolu_b",
            "Bash",
            json!({"command": command}),
        ));
        sim.push(payload::can_use_tool(request, "toolu_b", command));
        let react: React = Arc::new(|sim: &mut Sim, event: &Value| {
            if event["type"] == "control_response" {
                let allowed = event["response"]["response"]["behavior"] == "allow";
                sim.push(payload::tool_result(
                    "toolu_b",
                    if allowed { "ok" } else { "denied" },
                ));
                sim.push(payload::assistant_text(if allowed {
                    "All green."
                } else {
                    "Skipped."
                }));
                sim.push(payload::result());
                sim.worker = "idle".to_owned();
            }
        });
        cloud.add(sim, react);
    }
    let (base, _server) = cloud.serve().await;

    local(async {
        let adapter = Adapter::start(
            &env,
            &base,
            &[
                "--account",
                ACCOUNT,
                "--repo",
                DEMO,
                "--approver",
                "op@test",
            ],
            Some("allow"),
            &log,
        )
        .await;

        // Under the rule: allow offered, chosen, and posted with the input.
        let first = adapter.new_session(None).await.expect("session/new");
        let end = adapter.prompt(&first.session_id, "Run the tests").await;
        assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
        {
            let seen = adapter.seen.borrow();
            assert_eq!(seen.permissions.len(), 1);
            let ask = &seen.permissions[0];
            assert_eq!(ask.tool_call.id.0.as_ref(), "toolu_b");
            let ids: Vec<&str> = ask.options.iter().map(|o| o.id.0.as_ref()).collect();
            assert_eq!(ids, vec!["allow", "deny"]);
            assert_eq!(
                ask.meta.as_ref().unwrap()["agent.harbor"]["cloud"]["requestId"],
                "req_1"
            );
        }
        let posted = cloud.posted(LAUNCHED);
        assert_eq!(posted.len(), 1, "{posted:?}");
        let answer = &posted[0]["events"][0]["payload"];
        assert_eq!(answer["type"], "control_response");
        assert_eq!(answer["response"]["request_id"], "req_1");
        assert_eq!(answer["response"]["response"]["behavior"], "allow");
        assert_eq!(
            answer["response"]["response"]["updatedInput"]["command"],
            "cargo test"
        );
        assert!(adapter.agent_texts().contains(&"All green.".to_owned()));

        // No rule: only deny is offered, so even a client asking for allow
        // gets a deny posted.
        let second = adapter.new_session(None).await.expect("session/new");
        adapter.prompt(&second.session_id, "Fetch it").await;
        {
            let seen = adapter.seen.borrow();
            let ask = seen.permissions.last().expect("asked");
            let ids: Vec<&str> = ask.options.iter().map(|o| o.id.0.as_ref()).collect();
            assert_eq!(ids, vec!["deny"]);
        }
        let posted = cloud.posted("session_01Acp2");
        assert_eq!(
            posted[0]["events"][0]["payload"]["response"]["response"]["behavior"],
            "deny"
        );

        // Each answer is recorded with who gave it, as `ah cloud approve`'s.
        let registry = env.registry().await;
        let answers: Vec<String> = ah_local_db::CloudWatchStore::new(registry.database().pool())
            .events_after(registry.org_id(), 0, 100)
            .await
            .expect("the event log")
            .into_iter()
            .filter(|e| e.kind == "cloud.approval-answered")
            .map(|e| e.body)
            .collect();
        assert_eq!(answers.len(), 2, "{answers:?}");
        assert!(answers[0].contains("allow by op@test"), "{answers:?}");
        assert!(answers[1].contains("deny by op@test"), "{answers:?}");
        adapter.stop().await;
    })
    .await;
}

/// `session/load` attaches to an existing cloud session by its id: the
/// history is replayed (the user's messages included), and a later prompt
/// posts to that session and follows its events.
///
/// Falsifying mutation: start `load_session`'s mapper with
/// `EventMapper::live()` — the old user message is not replayed; or skip
/// `read_events` in `load_session` — nothing is replayed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_session_load_attaches_to_an_existing_cloud_session() {
    let log = TestLog::new("load");
    let env = Env::new("");
    let cloud = Cloud::default();
    let mut sim = Sim::new("cse_01Existing", "idle");
    sim.push(payload::user_text("u-old", "Old task"));
    sim.push(payload::assistant_text("Old answer."));
    sim.push(payload::result());
    cloud.add(sim, replying());
    let (base, _server) = cloud.serve().await;

    local(async {
        let adapter = Adapter::start(&env, &base, &[], None, &log).await;
        // No account is known for a session the registry never saw.
        let unknown = adapter
            .conn
            .load_session(acp::LoadSessionRequest {
                session_id: acp::SessionId("cse_01Existing".into()),
                cwd: std::env::temp_dir(),
                mcp_servers: Vec::new(),
                meta: None,
            })
            .await
            .expect_err("no account");
        assert_eq!(error_code(&unknown), "account_unknown");

        adapter
            .conn
            .load_session(acp::LoadSessionRequest {
                session_id: acp::SessionId("cse_01Existing".into()),
                cwd: std::env::temp_dir(),
                mcp_servers: Vec::new(),
                meta: Some(json!({"agent.harbor": {"cloud": {"account": ACCOUNT}}})),
            })
            .await
            .expect("load");
        assert_eq!(adapter.user_texts(), vec!["Old task"]);
        assert_eq!(adapter.agent_texts(), vec!["Old answer."]);

        let id = acp::SessionId("cse_01Existing".into());
        let end = adapter.prompt(&id, "Continue").await;
        assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
        assert_eq!(cloud.posted("cse_01Existing").len(), 1);
        assert_eq!(
            adapter.agent_texts(),
            vec!["Old answer.", "Reply to: Continue"],
            "only the new events follow the replay"
        );
        assert!(env.claude_prompts().is_empty(), "a load launches nothing");
        adapter.stop().await;
    })
    .await;
}

/// A rejected `rate_limit_event` arrives as a `session_info_update` carrying
/// the reading, and the turn ends with the session `waiting-limit`.
///
/// Falsifying mutation: drop the `rate_limit_event` arm of
/// `ClaudeWeb::read_events` — the reading never reaches the facts, the
/// state stays `idle` and no update carries `rateLimit`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_limit_event_surfaces_as_an_update() {
    let log = TestLog::new("limit");
    let env = Env::new("");
    env.seed_preflight().await;
    let cloud = Cloud::default();
    let mut sim = Sim::new(LAUNCHED, "idle");
    sim.push(payload::user_text("u-launch", "Big task"));
    sim.push(payload::assistant_text("Working."));
    sim.push(payload::rate_limit("rejected"));
    cloud.add(sim, inert());
    let (base, _server) = cloud.serve().await;

    local(async {
        let adapter = Adapter::start(
            &env,
            &base,
            &["--account", ACCOUNT, "--repo", DEMO],
            None,
            &log,
        )
        .await;
        let created = adapter.new_session(None).await.expect("session/new");
        let end = adapter.prompt(&created.session_id, "Big task").await;
        assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
        let meta = end.meta.expect("meta");
        assert_eq!(meta["agent.harbor"]["cloud"]["state"], "waiting-limit");
        let infos = adapter.cloud_infos();
        assert!(
            infos.iter().any(|i| i["rateLimit"]["status"] == "rejected"
                && i["rateLimit"]["windows"]["five_hour"]["status"] == "rejected"),
            "{infos:?}"
        );
        adapter.stop().await;
    })
    .await;
}

/// `ah acp client --non-interactive` drives the adapter through a whole
/// session: it launches, the tool call and the permission request come
/// through, the client's (headless) allow is posted, and the turn ends.
///
/// The launch prompt is the adapter's `--preamble-file` and the client's
/// text, without Agent Harbor's base prompt (cloud-mgr's decision of
/// 2026-12-10).
///
/// Falsifying mutations: make `ClaudeWeb::answer_open_asks` return
/// `Ok(true)` without asking — no `control_response` is posted and the
/// session never finishes, so the client times out; drop the
/// `provider_session_adapter()` return in `resolve_prompt_snapshot_uncached`
/// — the launch prompt starts with the base prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_client_bridge_drives_the_cloud_agent_end_to_end() {
    let log = TestLog::new("bridge");
    let env = Env::new(&format!(
        "[[cloud.approval.rules]]\nrepo = \"{DEMO_ID}\"\ntools = [\"Bash\"]\ncommands = [\"cargo test\"]\n"
    ));
    env.seed_preflight().await;
    let cloud = Cloud::default();
    let mut sim = Sim::new(LAUNCHED, "requires_action");
    sim.push(payload::user_text("u-launch", "Run the tests"));
    sim.push(payload::assistant_text("Running the tests."));
    sim.push(payload::tool_use(
        "toolu_c",
        "Bash",
        json!({"command": "cargo test"}),
    ));
    sim.push(payload::can_use_tool("req_9", "toolu_c", "cargo test"));
    let react: React = Arc::new(|sim: &mut Sim, event: &Value| {
        if event["type"] == "control_response" {
            sim.push(payload::tool_result("toolu_c", "test result: ok"));
            sim.push(payload::assistant_text("All green."));
            sim.push(payload::result());
            sim.worker = "idle".to_owned();
        }
    });
    cloud.add(sim, react);
    let (base, _server) = cloud.serve().await;

    // `ah agent start` (under `ah acp client`) removes `AH_HOME` and other
    // coordinates from the agent's environment (`specs/ACP.md` § "Which
    // daemon a recorded launch reports to"), so an adapter for a state root
    // other than the HOME-derived default is given it in its own command,
    // as an operator with a custom `AH_HOME` gives it (spec § Shape).
    let root = env.root();
    let preamble = root.join("campaign-rules.md");
    std::fs::write(
        &preamble,
        "Campaign rules: push only your claude/* branch.\n",
    )
    .expect("preamble");
    let mut path = vec![root.join("bin")];
    if let Some(p) = std::env::var_os("PATH") {
        path.extend(std::env::split_paths(&p));
    }
    let adapter_cmd = format!(
        "env AH_HOME={} AH_CLAUDE_CLOUD_BASE_URL={} GIT_CONFIG_GLOBAL={} FAKE_CLAUDE_HOME={} PATH={} \
         {} acp agent claude-web --account {ACCOUNT} --repo {DEMO} --poll-interval-ms 100 \
         --preamble-file {}",
        root.join("ah").display(),
        base.as_str().trim_end_matches('/'),
        root.join("gitconfig").display(),
        root.display(),
        std::env::join_paths(path).expect("PATH").to_string_lossy(),
        env!("CARGO_BIN_EXE_ah"),
        preamble.display(),
    );
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        // The adapter reaches the cloud API and Agent Harbor's own state,
        // which the default local sandbox denies, and runs nothing the model
        // generates on this host (spec § Shape).
        .args([
            "acp",
            "client",
            "--no-sandbox",
            "--non-interactive",
            "--prompt",
            "Run the tests",
        ])
        .arg("--acp-agent-cmd")
        .arg(&adapter_cmd)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    env.apply(&mut command, &base);
    let output = tokio::time::timeout(Duration::from_secs(120), command.output())
        .await
        .expect("ah acp client ends in time")
        .expect("run ah acp client");
    log.line(format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(output.status.success(), "ah acp client failed; see the log");
    // One launch, whose prompt is exactly the adapter's preamble and the
    // client's text: `ah agent start` gives a provider-session adapter no
    // base prompt (ANC-AREQ4's exemption, spec § "Prompts and the sandbox").
    let calls = std::fs::read_to_string(env.root().join("claude-calls.log")).unwrap_or_default();
    assert_eq!(calls.matches("call=").count(), 1, "{calls}");
    assert!(
        calls.contains(
            "prompt=Campaign rules: push only your claude/* branch.\n\nRun the tests\n--end--"
        ),
        "{calls}"
    );
    assert!(!calls.contains("Agent Harbor Environment"), "{calls}");
    let posted = cloud.posted(LAUNCHED);
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert_eq!(
        posted[0]["events"][0]["payload"]["response"]["request_id"],
        "req_9"
    );
    assert_eq!(
        posted[0]["events"][0]["payload"]["response"]["response"]["behavior"],
        "allow"
    );
}

/// A pending approval wins over a new prompt: a session waiting on the
/// repository-attach approval (`mcp__claude-code-remote__add_repo`, as
/// captured live) is `waiting-github`; a prompt to it first asks the client
/// (allow offered under a rule naming the tool), posts the answer, and only
/// then posts the message, so the message never supersedes the request.
///
/// Falsifying mutation: in `ClaudeWeb::prompt`, drop the
/// `answer_open_asks` call before `post_user_message` — the user message is
/// posted first (or alone) and the order assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_prompt_answers_a_pending_approval_before_posting() {
    let log = TestLog::new("approval-before-prompt");
    let env = Env::new(
        "[[cloud.approval.rules]]\nrepo = \"github.com/example-org/demo-repo\"\n\
         tools = [\"mcp__claude-code-remote__add_repo\"]\n",
    );
    let cloud = Cloud::default();
    let mut sim = Sim::new("cse_01AddRepo", "requires_action");
    sim.push(payload::user_text("u-old", "Change both repositories"));
    sim.push(payload::assistant_text("I need the second repository."));
    sim.push(json!({"type": "control_request", "request_id": "req_add",
        "request": {"subtype": "can_use_tool", "tool_name": "mcp__claude-code-remote__add_repo",
                    "tool_use_id": "toolu_add",
                    "input": {"repo": "example-org/other-repo"}}}));
    let react: React = Arc::new(
        |sim: &mut Sim, event: &Value| match event["type"].as_str() {
            Some("control_response") => {
                sim.push(payload::tool_result("toolu_add", "attached"));
                sim.worker = "running".to_owned();
            }
            Some("user") => {
                let text = event["message"]["content"].as_str().unwrap_or_default().to_owned();
                sim.push(payload::assistant_text(&format!("Reply to: {text}")));
                sim.push(payload::result());
                sim.worker = "idle".to_owned();
            }
            _ => {}
        },
    );
    cloud.add(sim, react);
    let (base, _server) = cloud.serve().await;

    local(async {
        let adapter = Adapter::start(&env, &base, &[], Some("allow"), &log).await;
        let id = acp::SessionId("cse_01AddRepo".into());
        adapter
            .conn
            .load_session(acp::LoadSessionRequest {
                session_id: id.clone(),
                cwd: std::env::temp_dir(),
                mcp_servers: Vec::new(),
                meta: Some(json!({"agent.harbor": {"cloud": {"account": ACCOUNT}}})),
            })
            .await
            .expect("load");
        assert!(
            adapter.cloud_infos().iter().any(|i| i["state"] == "waiting-github"),
            "{:?}",
            adapter.cloud_infos()
        );

        let end = adapter.prompt(&id, "Go on").await;
        assert_eq!(end.stop_reason, acp::StopReason::EndTurn);
        {
            let seen = adapter.seen.borrow();
            assert_eq!(seen.permissions.len(), 1);
            let ids: Vec<&str> =
                seen.permissions[0].options.iter().map(|o| o.id.0.as_ref()).collect();
            assert_eq!(ids, vec!["allow", "deny"]);
        }
        let kinds: Vec<String> = cloud
            .posted("cse_01AddRepo")
            .iter()
            .map(|p| p["events"][0]["payload"]["type"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(
            kinds,
            vec!["control_response", "user"],
            "the approval is answered first"
        );
        let posted = cloud.posted("cse_01AddRepo");
        assert_eq!(
            posted[0]["events"][0]["payload"]["response"]["request_id"],
            "req_add"
        );
        assert_eq!(
            posted[0]["events"][0]["payload"]["response"]["response"]["behavior"],
            "allow"
        );
        assert!(adapter.agent_texts().contains(&"Reply to: Go on".to_owned()));
        adapter.stop().await;
    })
    .await;
}
