// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A `drive` join from a link asks first (`specs/Intents.md` § Joining a
//! shared session to drive it, D4; M9c deliverable 4).
//!
//! Each test runs the real `ah session join <link> --intent-origin os` (the
//! command the dashboard's joiner window and `ah open` run for a link from
//! the operating system's URL handler) against a real in-process rest-server
//! with an in-memory database, in a real pseudo-terminal, and reads the
//! server's live roster to see whether the joiner joined. Nothing is mocked:
//! the grant is minted through the owner's mint endpoint, the token resolves
//! through the server's own resolver, and the joiner registers through
//! `POST /api/v1/shared/{id}/join`.
//!
//! @tag session-sharing session-join intents e2e

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::sharing::MintShareRequest;
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::handlers::sharing::mint_share;
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use assert_cmd::cargo::cargo_bin;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::{Extension, Json};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serial_test::serial;

/// The attribution name the joiner registers under (`$USER`).
const JOINER: &str = "linkjoiner";

/// The task prompt, whose first line the confirmation names.
const PROMPT: &str = "Fix the flaky migration test\nand say why it was flaky";

struct Fixture {
    base: String,
    state: AppState,
    session_id: String,
    _server: tokio::task::JoinHandle<()>,
    home: tempfile::TempDir,
    _sockets: tempfile::TempDir,
}

fn task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: PROMPT.into(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        manager: None,
        extensions: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// A real rest-server on an in-memory database, and a running session in it.
async fn fixture() -> Fixture {
    let sockets = tempfile::tempdir().expect("socket dir");
    // SAFETY: the tests in this file run serially and set the variable before
    // the server starts, so no other thread reads the environment meanwhile.
    unsafe { std::env::set_var("AH_SOCKET_DIR", sockets.path()) };
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("deps")
        .into_state();
    let server = Server::with_state(config, state.clone()).await.expect("server");
    let base = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    let client = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !client
        .get(format!("{base}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(
            Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let store = state.session_store.clone();
    let ids = store.create_session(&task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("session id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session");
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();

    Fixture {
        base,
        state,
        session_id,
        _server: handle,
        home: tempfile::tempdir().expect("home"),
        _sockets: sockets,
    }
}

impl Fixture {
    async fn mint(&self, mode: &str) -> String {
        let request: MintShareRequest =
            serde_json::from_value(serde_json::json!({ "mode": mode, "scope": "org_members" }))
                .expect("mint request");
        let (_, Json(response)) = mint_share(
            Extension(TenantContext::default()),
            State(self.state.clone()),
            Path(self.session_id.clone()),
            Query(HashMap::new()),
            Extension(RequestPrincipal(None)),
            HeaderMap::new(),
            Json(request),
        )
        .await
        .expect("mint");
        response["token"].as_str().expect("token").to_string()
    }

    /// The link the URL handler hands the joiner. `scope=` is a hint only.
    fn link(&self, token: &str, scope_hint: &str) -> String {
        format!(
            "agent-harbor://shared/{}?st={token}&host={}&scope={scope_hint}",
            self.session_id, self.base
        )
    }

    /// Whether the joiner is on the session's live roster.
    async fn joiner_on_roster(&self) -> bool {
        let client = RestClient::from_url(&self.base, AuthConfig::default()).expect("client");
        let roster = client.session_participants(&self.session_id).await.expect("roster");
        roster
            .participants
            .iter()
            .any(|entry| entry.participant.display_name.contains(JOINER))
    }

    /// `ah session join --intent-origin os <link>`, as the dashboard's joiner
    /// window and `ah open` run it.
    fn command(&self, link: &str) -> CommandBuilder {
        let mut command = CommandBuilder::new(cargo_bin("ah"));
        command.args(["session", "join", "--intent-origin", "os", link]);
        self.env(&mut command);
        command
    }

    /// `ah session join <link>` typed by the user: no origin flag.
    fn typed_command(&self, link: &str) -> CommandBuilder {
        let mut command = CommandBuilder::new(cargo_bin("ah"));
        command.args(["session", "join", link]);
        self.env(&mut command);
        command
    }

    fn env(&self, command: &mut CommandBuilder) {
        command.env("AH_HOME", self.home.path());
        command.env("HOME", self.home.path());
        command.env("USER", JOINER);
        command.env("TERM", "xterm-256color");
        command.env_remove("AH_REMOTE_SERVER");
        command.env_remove("TMUX");
    }
}

/// The joiner in a pseudo-terminal, with everything it printed so far.
struct Joiner {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Joiner {
    fn spawn(command: CommandBuilder) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 40,
                cols: 120,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");
        let child = pair.slave.spawn_command(command).expect("spawn ah session join");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("reader");
        let writer = pair.master.take_writer().expect("writer");
        let output = Arc::new(Mutex::new(Vec::new()));
        let sink = output.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        // Keep the master open for as long as the joiner runs.
        std::mem::forget(pair.master);
        Self {
            child,
            writer,
            output,
        }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    async fn wait_for(&self, needle: &str, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if self.text().contains(needle) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    fn press(&mut self, keys: &str) {
        self.writer.write_all(keys.as_bytes()).expect("write keys");
        self.writer.flush().expect("flush keys");
    }

    async fn exited(&mut self, within: Duration) -> Option<bool> {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return Some(status.success());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        None
    }
}

impl Drop for Joiner {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// Run a test body on a 16 MiB thread, with 16 MiB tokio workers: the
/// in-process rest-server's request futures overflow a debug test thread's
/// 2 MiB stack (`issues/2026-10-18-debug-build-tokio-worker-threads-run-server-tasks-near-their-2-mib-stack.org`),
/// as `complete_rest_m18_cli.rs` also works around.
fn on_big_stack<F: std::future::Future<Output = ()> + 'static>(body: fn() -> F) {
    ah_cli::on_ah_main_stack(move || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .enable_all()
            .build()
            .expect("the test's tokio runtime")
            .block_on(body())
    })
}

const PROMPT_SHOWN: &str = "steering rights";

#[test]
#[serial(drive_join_from_link)]
fn a_drive_link_asks_names_the_session_and_joins_only_when_confirmed() {
    on_big_stack(a_drive_link_asks_names_the_session_and_joins_only_when_confirmed_body);
}

async fn a_drive_link_asks_names_the_session_and_joins_only_when_confirmed_body() {
    let fx = fixture().await;
    let token = fx.mint("drive").await;
    let mut joiner = Joiner::spawn(fx.command(&fx.link(&token, "drive")));
    assert!(
        joiner.wait_for(PROMPT_SHOWN, Duration::from_secs(60)).await,
        "the joiner did not ask: {}",
        joiner.text()
    );
    let shown = joiner.text();
    assert!(
        shown.contains(&format!("Fix the flaky migration test ({})", fx.session_id)),
        "the confirmation names the session by its description and id: {shown}"
    );
    assert!(
        shown.contains("drive: your prompts will steer the agent directly"),
        "{shown}"
    );
    assert!(shown.contains(&format!("Server:  {}", fx.base)), "{shown}");
    assert!(
        !fx.joiner_on_roster().await,
        "nothing joins before the answer"
    );

    // A drive key in the first 500 ms is ignored.
    joiner.press("d");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !fx.joiner_on_roster().await,
        "an early key must not confirm"
    );

    tokio::time::sleep(Duration::from_millis(400)).await;
    joiner.press("d");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !fx.joiner_on_roster().await {
        assert!(
            Instant::now() < deadline,
            "confirmed, but the joiner never joined: {}",
            joiner.text()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[test]
#[serial(drive_join_from_link)]
fn cancelling_a_drive_link_joins_nothing() {
    on_big_stack(cancelling_a_drive_link_joins_nothing_body);
}

async fn cancelling_a_drive_link_joins_nothing_body() {
    let fx = fixture().await;
    let token = fx.mint("drive").await;
    let mut joiner = Joiner::spawn(fx.command(&fx.link(&token, "drive")));
    assert!(
        joiner.wait_for(PROMPT_SHOWN, Duration::from_secs(60)).await,
        "the joiner did not ask: {}",
        joiner.text()
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    joiner.press("q");
    assert_eq!(
        joiner.exited(Duration::from_secs(20)).await,
        Some(false),
        "a cancelled join exits with an error: {}",
        joiner.text()
    );
    assert!(joiner.text().contains("not joined"), "{}", joiner.text());
    assert!(
        !fx.joiner_on_roster().await,
        "a cancelled join leaves the roster as it was"
    );
}

#[test]
#[serial(drive_join_from_link)]
fn a_drive_link_without_a_terminal_joins_nothing() {
    on_big_stack(a_drive_link_without_a_terminal_joins_nothing_body);
}

async fn a_drive_link_without_a_terminal_joins_nothing_body() {
    let fx = fixture().await;
    let token = fx.mint("drive").await;
    let output = Command::new(cargo_bin("ah"))
        .args([
            "session",
            "join",
            "--intent-origin",
            "os",
            &fx.link(&token, "drive"),
        ])
        .env("AH_HOME", fx.home.path())
        .env("HOME", fx.home.path())
        .env("USER", JOINER)
        .env_remove("AH_REMOTE_SERVER")
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run ah session join");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("must be confirmed in a terminal"),
        "{stderr}"
    );
    assert!(!fx.joiner_on_roster().await, "nothing joined");
}

#[test]
#[serial(drive_join_from_link)]
fn a_view_link_does_not_ask_even_with_a_drive_hint() {
    on_big_stack(a_view_link_does_not_ask_even_with_a_drive_hint_body);
}

async fn a_view_link_does_not_ask_even_with_a_drive_hint_body() {
    let fx = fixture().await;
    let token = fx.mint("view").await;
    let joiner = Joiner::spawn(fx.command(&fx.link(&token, "drive")));
    // The viewer starts; give it time to have asked, had it been going to.
    assert!(
        !joiner.wait_for(PROMPT_SHOWN, Duration::from_secs(8)).await,
        "a view grant must not ask: {}",
        joiner.text()
    );
}

/// The positive control: the same `drive` link typed as `ah session join
/// <link>` is the user's own command, does not ask, and joins.
#[test]
#[serial(drive_join_from_link)]
fn a_drive_link_typed_by_the_user_does_not_ask() {
    on_big_stack(a_drive_link_typed_by_the_user_does_not_ask_body);
}

async fn a_drive_link_typed_by_the_user_does_not_ask_body() {
    let fx = fixture().await;
    let token = fx.mint("drive").await;
    let joiner = Joiner::spawn(fx.typed_command(&fx.link(&token, "drive")));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !fx.joiner_on_roster().await {
        assert!(
            Instant::now() < deadline,
            "the typed join never joined: {}",
            joiner.text()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!joiner.text().contains(PROMPT_SHOWN), "{}", joiner.text());
}
