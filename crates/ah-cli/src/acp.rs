// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal `ah acp` bridge for Milestone 5.
//!
//! The command autodetects the preferred ACP endpoint (UDS by default),
//! forwards stdin→ACP and ACP→stdout with zero translation, and exposes
//! WebSocket/UDS selection flags aligned with the public CLI specification.

use agent_client_protocol::SessionNotification;
use ah_acp_bridge::{
    default_uds_path, notification_envelope, session_event_to_notification,
    session_snapshot_to_notification,
};
use ah_domain_types::{AgentChoice, AgentSoftware};
use ah_rest_api_contract::{
    CreateTaskRequest, FilterQuery, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, Session,
    SessionEvent, SessionListResponse, SessionPromptRequest, SessionPromptResponse,
};
use ah_rest_client::{
    RestClient,
    auth::{AuthConfig, AuthMethod},
};
use ah_rest_server::{
    ServerConfig,
    acp::AcpGateway,
    config::{AcpAuthPolicy, AcpTransportMode},
    dependencies::DefaultServerDependencies,
};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use clap::{Subcommand, ValueEnum};
use futures_util::{SinkExt, StreamExt, stream::BoxStream};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio::io::{self, AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;
use tokio_tungstenite::{connect_async, tungstenite::Message};
#[cfg(unix)]
use tracing::warn;
use url::Url;

use crate::common_agent_flags::CommonAgentFlags;

#[derive(Debug, Clone, Copy, ValueEnum, Eq, PartialEq, Default)]
pub enum DaemonizeMode {
    #[default]
    Auto,
    Never,
    Disabled,
}

#[derive(Debug, Default, Clone)]
pub struct AcpConfigDefaults {
    pub remote_server: Option<String>,
    pub endpoint: Option<String>,
    pub daemonize: Option<DaemonizeMode>,
}

impl AcpConfigDefaults {
    pub fn from_sources(remote_server: Option<String>, resolved_json: &Value) -> Self {
        let acp_cfg = resolved_json.get("acp");

        let daemonize = acp_cfg
            .and_then(|cfg| first_str(cfg, &["daemonize"]))
            .and_then(|mode| DaemonizeMode::from_str(&mode, true).ok());

        // Prefer explicit socket path; fall back to ws-url when present.
        let endpoint = acp_cfg.and_then(|cfg| {
            first_str(cfg, &["socket-path", "uds_path"]).or_else(|| first_str(cfg, &["ws-url"]))
        });

        Self {
            remote_server,
            endpoint,
            daemonize,
        }
    }

    pub fn from_config(config: &crate::config::Config, resolved_json: &Value) -> Self {
        Self::from_sources(config.startup().remote_server.clone(), resolved_json)
    }
}

#[derive(Subcommand, Clone, Debug)]
pub enum AcpSubcommands {
    /// Run the ACP access point server
    Server(AcpServerArgs),
    /// Bridge to an external ACP-compliant agent binary
    ///
    /// Launches an external ACP agent and bridges its protocol to Agent Harbor.
    /// This replaces `ah agent start --agent acp --acp-agent-cmd "..."`.
    Client(Box<AcpClientArgs>),
    /// Run a provider's cloud or web session as an ACP agent on stdio
    ///
    /// The adapter speaks the agent side of ACP on stdin/stdout and drives
    /// the provider underneath, so any ACP client drives a cloud session
    /// the way it drives a local agent, e.g.
    /// `ah acp client --acp-agent-cmd "ah acp agent claude-web --account auto"`.
    /// Stdout carries JSON-RPC only; logs go to the log file.
    Agent(Box<AcpAgentArgs>),
}

/// `ah acp agent <provider>`.
#[derive(Debug, clap::Args, Clone)]
pub struct AcpAgentArgs {
    #[command(subcommand)]
    pub provider: AcpAgentProvider,
}

/// The providers `ah acp agent` wraps (`specs/3rd-Party-Agents/Claude-Code-Web.md`
/// § "Design: cloud sessions as an ACP agent (CLD-M13)").
#[derive(Subcommand, Clone, Debug)]
pub enum AcpAgentProvider {
    /// Claude Code for web: `session/new` chooses the account and checks
    /// its preflight, the first prompt launches the cloud session, later
    /// prompts post user messages, and approvals become permission requests
    /// answered under `[cloud.approval]`
    ClaudeWeb(crate::cloud::acp_agent::ClaudeWebArgs),
    /// A WebUI chat provider of `ah ask` (ChatGPT, Claude.ai, Gemini, Grok)
    /// through the browser automation host: each prompt is one turn of the
    /// session's conversation, streamed back as updates
    Chat(crate::chat_acp_agent::ChatArgs),
}

/// Whether an `--acp-agent-cmd` runs one of Agent Harbor's provider-session
/// adapters (`ah acp agent <provider>`), after any `env` prefix (`env
/// [-i] [-u NAME] [NAME=VALUE]…`): a program whose name starts with `ah`
/// (`ah`, a renamed copy such as `ah-acp`) followed by `acp agent`.
///
/// Such an adapter's agent runs in the provider's cloud, not in an Agent
/// Harbor environment, so `ah agent start` gives it neither the base
/// prompt nor the notification section (`specs/3rd-Party-Agents/Claude-Code-Web.md`
/// § "Design: cloud sessions as an ACP agent (CLD-M13)", "Prompts and the
/// sandbox"; cloud-mgr's decision of 2026-12-10).
pub fn is_provider_session_adapter(acp_agent_cmd: &str) -> bool {
    let Ok(words) = shell_words::split(acp_agent_cmd) else {
        return false;
    };
    let mut rest = words.iter().map(String::as_str).peekable();
    let is_env = |w: &str| Path::new(w).file_name().and_then(|n| n.to_str()) == Some("env");
    if rest.peek().is_some_and(|w| is_env(w)) {
        rest.next();
        while let Some(word) = rest.peek() {
            if *word == "-u" {
                rest.next();
                rest.next();
            } else if word.starts_with('-') || word.contains('=') {
                rest.next();
            } else {
                break;
            }
        }
    }
    let Some(program) = rest.next() else {
        return false;
    };
    let name = Path::new(program).file_name().and_then(|n| n.to_str()).unwrap_or_default();
    name.starts_with("ah") && rest.next() == Some("acp") && rest.next() == Some("agent")
}

impl AcpAgentArgs {
    pub async fn run(self, config: &crate::config::Config) -> Result<()> {
        match self.provider {
            AcpAgentProvider::ClaudeWeb(args) => {
                crate::cloud::acp_agent::run_with_config(args, config).await
            }
            AcpAgentProvider::Chat(args) => crate::chat_acp_agent::run(args).await,
        }
    }
}

/// Arguments for `ah acp client` — bridge to an external ACP agent.
#[derive(Debug, clap::Args, Clone)]
pub struct AcpClientArgs {
    /// Command to launch the external ACP agent.
    ///
    /// Examples: `mock-agent --scenario path.yaml`, `opencode-local acp`
    #[arg(long = "acp-agent-cmd", value_name = "CMD", required = true)]
    pub acp_agent_cmd: String,

    /// Task prompt (optional in interactive mode, required with --non-interactive)
    #[arg(long = "prompt")]
    pub prompt: Option<String>,

    #[command(flatten)]
    pub common: CommonAgentFlags,

    /// Additional arguments passed directly to the agent CLI (after --)
    #[arg(last = true)]
    pub extra_args: Vec<String>,
}

impl AcpClientArgs {
    pub async fn run(self) -> Result<()> {
        let mut common = self.common;
        // Resolve a `--llm-api <alias>` against the user's [[llm-provider]] presets.
        let presets = crate::config::load_config(None, None, None)
            .map(|r| r.config.llm_provider().to_vec())
            .unwrap_or_default();
        common.resolve_llm_api_alias(&presets)?;
        let mut args = common.into_agent_start_args(AgentSoftware::Acp)?;
        args.acp_agent_cmd = Some(self.acp_agent_cmd);
        if let Some(p) = self.prompt {
            args.prompt = Some(p);
        }
        if !self.extra_args.is_empty() {
            let extra = self.extra_args.join(" ");
            args.agent_flags = Some(match args.agent_flags {
                Some(existing) => format!("{existing} {extra}"),
                None => extra,
            });
        }
        args.run().await
    }
}

#[derive(Debug, clap::Args, Clone)]
pub struct AcpArgs {
    #[command(subcommand)]
    pub command: AcpSubcommands,
}

#[derive(Debug, clap::Args, Clone)]
pub struct AcpServerArgs {
    /// Access point WS URL or UDS path (defaults to platform ACP socket path)
    #[arg(long)]
    pub endpoint: Option<String>,

    /// Force WebSocket transport
    #[arg(long)]
    pub ws: bool,

    /// Force Unix socket transport
    #[arg(long)]
    pub uds: bool,

    /// Target Harbor REST server (resolves to `<url>/acp/v1/connect`)
    #[arg(long = "remote-server")]
    pub remote_server: Option<String>,

    /// Load and attach to an existing ACP session
    #[arg(long)]
    pub session: Option<String>,

    /// Behavior when no access point is running
    #[arg(long, default_value = "auto", value_enum)]
    pub daemonize: DaemonizeMode,

    /// Idle shutdown timer when daemonized (seconds). When given, it is
    /// forwarded to the daemon this command spawns and overrides
    /// `daemon.idle-timeout-secs` there; otherwise the daemon takes the key
    /// (default 86400).
    #[arg(long)]
    pub idle_timeout: Option<u64>,

    /// Internal: run as daemon child (spawned by `--daemonize=auto`)
    #[arg(long, hide = true)]
    pub daemon_child: bool,
}

enum ResolvedTransport {
    WebSocket(String),
    Unix(PathBuf),
    RestBridge(String),
}

// `DaemonUpstream`, `parse_upstream`, `handle_daemon_connection`, and
// `run_inline_acp_for_stream` are consumed by the ACP bridging inside
// `daemon::runtime::run_unified_server`, which runs on every platform (the
// accepted stream is an `ah_ipc::IpcStream`: a Unix socket on POSIX, a named
// pipe on Windows), so they are cross-platform too.
#[derive(Clone, Debug)]
pub(crate) enum DaemonUpstream {
    WebSocket(String),
    Rest(String),
}

pub(crate) fn parse_upstream(remote: &str) -> DaemonUpstream {
    if remote.starts_with("http://") || remote.starts_with("https://") {
        DaemonUpstream::Rest(remote.to_string())
    } else {
        DaemonUpstream::WebSocket(remote.to_string())
    }
}

impl AcpArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            AcpSubcommands::Server(args) => args.run().await,
            AcpSubcommands::Client(args) => args.run().await,
            AcpSubcommands::Agent(_) => {
                bail!("`ah acp agent` needs the loaded configuration; run it through the ah binary")
            }
        }
    }
}

impl AcpServerArgs {
    pub fn apply_config_defaults(mut self, defaults: AcpConfigDefaults) -> Self {
        if self.remote_server.is_none() {
            self.remote_server = defaults.remote_server;
        }

        if self.endpoint.is_none() {
            self.endpoint = defaults.endpoint;
        }

        if matches!(self.daemonize, DaemonizeMode::Auto) {
            if let Some(mode) = defaults.daemonize {
                self.daemonize = mode;
            }
        }

        self
    }

    pub async fn run(self) -> Result<()> {
        #[cfg(unix)]
        if self.daemon_child {
            // M6 thin shim: the legacy `--daemon-child` path delegates to
            // the unified daemon. We exec `ah daemon serve --daemon-child`
            // in this same process so old call sites keep working.
            let serve = crate::daemon::ServeArgs {
                idle_timeout: self.idle_timeout,
                daemon_child: true,
                pid_file: None,
                control_sock: None,
                rest_host: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                rest_port: None,
                no_rest: false,
                webui_pid_file: None,
                acp_sock: self.endpoint.clone().map(PathBuf::from),
                no_acp: false,
                task_manager_sock: None,
                no_recording: false,
                recordings_dir: None,
                remote_server: self.remote_server.clone(),
                target_tokens_per_sec: None,
                upgrade_from: None,
            };
            return serve.run().await;
        }

        // Inline paths use the flag or the default; only a spawned daemon reads
        // `daemon.idle-timeout-secs`, so only it is handed the bare flag.
        let idle_timeout =
            self.idle_timeout.unwrap_or(crate::daemon::idle::DEFAULT_IDLE_TIMEOUT_SECS);
        let transport = self.resolve_transport()?;
        // The sessions of this connection run where it ends.
        let upstream = match &transport {
            ResolvedTransport::WebSocket(url) | ResolvedTransport::RestBridge(url) => {
                Some(url.as_str())
            }
            ResolvedTransport::Unix(_) => self.remote_server.as_deref(),
        };
        if let Some(url) = upstream {
            crate::shield_refusal::check_a_launch_on_a_server(url, false, None, None)?;
        }
        match transport {
            ResolvedTransport::WebSocket(url) => forward_websocket(&url).await,
            #[cfg(unix)]
            ResolvedTransport::Unix(path) => {
                run_acp_thin_client(
                    path,
                    self.daemonize,
                    self.idle_timeout,
                    self.remote_server.clone(),
                    self.session.as_deref(),
                )
                .await
            }
            #[cfg(not(unix))]
            ResolvedTransport::Unix(path) => {
                forward_uds(
                    &path,
                    self.daemonize,
                    idle_timeout,
                    self.remote_server.clone(),
                    self.session.as_deref(),
                )
                .await
            }
            ResolvedTransport::RestBridge(base) => {
                run_rest_bridge(&base, self.session.as_deref(), self.daemonize, idle_timeout).await
            }
        }
    }

    fn resolve_transport(&self) -> Result<ResolvedTransport> {
        // Explicit remote server takes precedence and maps to websocket.
        if let Some(remote) = &self.remote_server {
            let base = remote.trim_end_matches('/').to_string();
            if base.starts_with("http://") || base.starts_with("https://") {
                return Ok(ResolvedTransport::RestBridge(base));
            }
            let endpoint = format!("{}/acp/v1/connect", base);
            return Ok(ResolvedTransport::WebSocket(endpoint));
        }

        // User-supplied endpoint
        if let Some(endpoint) = &self.endpoint {
            if self.ws || endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
                return Ok(ResolvedTransport::WebSocket(endpoint.clone()));
            }
            if self.uds || Path::new(endpoint).is_absolute() {
                return Ok(ResolvedTransport::Unix(PathBuf::from(endpoint)));
            }
            if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
                return Ok(ResolvedTransport::RestBridge(endpoint.clone()));
            }
        }

        // Default: platform-specific UDS path.
        Ok(ResolvedTransport::Unix(default_uds_path()))
    }
}

fn first_str(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| value.get(*k).and_then(|v| v.as_str()).map(|s| s.to_string()))
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
    #[cfg(unix)]
    use tokio::net::UnixStream;
    use tokio_tungstenite::tungstenite::Message;

    #[test]
    #[serial_test::parallel(env)]
    fn provider_session_adapters_are_recognised_through_an_env_prefix() {
        assert!(super::is_provider_session_adapter(
            "ah acp agent claude-web --account auto"
        ));
        assert!(super::is_provider_session_adapter(
            "env AH_HOME=/x PATH=/bin /nix/store/abc-ah/bin/ah acp agent chat --service chatgpt"
        ));
        assert!(super::is_provider_session_adapter(
            "/opt/bin/ah-acp acp agent claude-web"
        ));
        assert!(super::is_provider_session_adapter(
            "env -u FOO -i ah acp agent claude-web"
        ));
        assert!(!super::is_provider_session_adapter("claude-agent-acp"));
        assert!(!super::is_provider_session_adapter(
            "ah acp client --acp-agent-cmd x"
        ));
        assert!(!super::is_provider_session_adapter("mock-agent acp agent"));
        assert!(!super::is_provider_session_adapter("ah acp"));
    }

    #[test]
    fn acp_client_accepts_named_prompt_before_agent_command() {
        #[derive(clap::Parser, Debug)]
        struct Wrapper {
            #[command(subcommand)]
            command: AcpSubcommands,
        }

        let parsed = <Wrapper as clap::Parser>::try_parse_from([
            "ah-acp-test",
            "client",
            "--no-sandbox",
            "--prompt",
            "implement the task",
            "--acp-agent-cmd",
            "mock-agent --scenario scenario.yaml",
        ])
        .expect("parse ah acp client");

        let AcpSubcommands::Client(args) = parsed.command else {
            panic!("expected client subcommand");
        };
        assert_eq!(args.prompt.as_deref(), Some("implement the task"));
        assert_eq!(
            args.acp_agent_cmd, "mock-agent --scenario scenario.yaml",
            "ACP bridge command should parse independently from the task prompt"
        );
    }

    /// Verifies default ACP transport auto-discovers Unix domain socket.
    /// `ah acp` forwards `--idle-timeout` to the daemon it spawns only when the
    /// user gave one; otherwise the daemon reads `daemon.idle-timeout-secs`.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_idle_timeout_is_forwarded_only_when_given() {
        let argv = |idle| {
            unified_daemon_spawn_args(
                Path::new("/bin/ah"),
                Path::new("/tmp/daemon.log"),
                idle,
                None,
            )
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
        };
        assert!(!argv(None).iter().any(|arg| arg == "--idle-timeout"));
        let given = argv(Some(42));
        let at = given.iter().position(|arg| arg == "--idle-timeout").expect("forwarded");
        assert_eq!(given[at + 1], "42");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn default_autodiscovers_uds() {
        let args = AcpServerArgs {
            endpoint: None,
            ws: false,
            uds: false,
            remote_server: None,
            session: None,
            daemonize: DaemonizeMode::Auto,
            idle_timeout: Some(10),
            daemon_child: false,
        };

        let transport = args.resolve_transport().expect("transport");
        assert!(
            matches!(transport, ResolvedTransport::Unix(ref p) if p.file_name().and_then(|s| s.to_str()) == Some("acp.sock"))
        );
    }

    /// Verifies --ws flag takes precedence over other transport options.
    #[test]
    #[serial_test::parallel(env)]
    fn ws_flag_wins() {
        let args = AcpServerArgs {
            endpoint: Some("wss://example.test/acp".into()),
            ws: true,
            uds: false,
            remote_server: None,
            session: None,
            daemonize: DaemonizeMode::Auto,
            idle_timeout: Some(10),
            daemon_child: false,
        };

        let transport = args.resolve_transport().expect("transport");
        assert!(
            matches!(transport, ResolvedTransport::WebSocket(url) if url.starts_with("wss://example.test"))
        );
    }

    /// Verifies absolute path endpoint resolves to Unix domain socket.
    #[test]
    #[serial_test::parallel(env)]
    fn uds_path_for_absolute_endpoint() {
        let args = AcpServerArgs {
            endpoint: Some("/tmp/custom-acp.sock".into()),
            ws: false,
            uds: true,
            remote_server: None,
            session: None,
            daemonize: DaemonizeMode::Auto,
            idle_timeout: Some(10),
            daemon_child: false,
        };

        let transport = args.resolve_transport().expect("transport");
        assert!(matches!(
            transport,
            ResolvedTransport::Unix(path) if path.as_path() == std::path::Path::new("/tmp/custom-acp.sock")
        ));
    }

    /// Verifies HTTP/HTTPS endpoints route to REST bridge transport.
    #[test]
    #[serial_test::parallel(env)]
    fn http_endpoint_routes_to_rest_bridge() {
        let args = AcpServerArgs {
            endpoint: Some("https://harbor.example".into()),
            ws: false,
            uds: false,
            remote_server: None,
            session: None,
            daemonize: DaemonizeMode::Auto,
            idle_timeout: Some(10),
            daemon_child: false,
        };

        let transport = args.resolve_transport().expect("transport");
        assert!(
            matches!(transport, ResolvedTransport::RestBridge(url) if url == "https://harbor.example")
        );
    }

    fn sample_args() -> AcpServerArgs {
        AcpServerArgs {
            endpoint: None,
            ws: false,
            uds: false,
            remote_server: None,
            session: None,
            daemonize: DaemonizeMode::Auto,
            idle_timeout: Some(10),
            daemon_child: false,
        }
    }

    /// Verifies config defaults apply when remote_server CLI arg is missing.
    #[test]
    #[serial_test::parallel(env)]
    fn applies_remote_server_default_when_missing() {
        let defaults = AcpConfigDefaults {
            remote_server: Some("https://cfg.example".into()),
            ..Default::default()
        };

        let args = sample_args().apply_config_defaults(defaults);
        assert_eq!(args.remote_server.as_deref(), Some("https://cfg.example"));
    }

    /// Verifies CLI remote_server argument overrides config default.
    #[test]
    #[serial_test::parallel(env)]
    fn cli_remote_server_wins_over_default() {
        let defaults = AcpConfigDefaults {
            remote_server: Some("https://cfg.example".into()),
            ..Default::default()
        };

        let args = AcpServerArgs {
            remote_server: Some("https://cli.example".into()),
            ..sample_args()
        }
        .apply_config_defaults(defaults);

        assert_eq!(args.remote_server.as_deref(), Some("https://cli.example"));
    }

    /// Verifies config daemonize mode overrides Auto default.
    #[test]
    #[serial_test::parallel(env)]
    fn config_daemonize_overrides_auto_default() {
        let defaults = AcpConfigDefaults {
            daemonize: Some(DaemonizeMode::Never),
            ..Default::default()
        };

        let args = sample_args().apply_config_defaults(defaults);
        assert_eq!(args.daemonize, DaemonizeMode::Never);
    }

    /// Tests WebSocket forwarding sends and receives messages correctly.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn websocket_forwarding_round_trip() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let ws = tokio_tungstenite::accept_async(stream).await.expect("ws accept");
            let (mut sink, mut stream) = ws.split();
            while let Some(msg) = stream.next().await {
                let msg = msg.expect("message");
                if let Ok(text) = msg.to_text() {
                    sink.send(Message::Text(text.to_string())).await.expect("send");
                }
            }
        });

        let (client_side, bridge_side) = tokio::io::duplex(1024);
        let (bridge_reader, bridge_writer) = tokio::io::split(bridge_side);

        let forward = tokio::spawn(async move {
            forward_websocket_with_io(
                &format!("ws://{}/", addr),
                BufReader::new(bridge_reader),
                bridge_writer,
            )
            .await
            .unwrap();
        });

        let (client_reader, mut client_writer) = tokio::io::split(client_side);
        client_writer.write_all(b"hello\n").await.expect("write to bridge");

        let mut buf_reader = BufReader::new(client_reader);
        let mut line = String::new();
        buf_reader.read_line(&mut line).await.expect("read echoed line");
        assert_eq!(line.trim(), "hello");

        drop(client_writer);
        drop(buf_reader);
        forward.abort();
        server.abort();
    }

    /// The inline access point (`ah acp server --daemonize=never` with no
    /// daemon) binds the token-only session listener the daemon binds, and its
    /// executor is built to hand sessions its address: a session it launches
    /// names no sandbox, so it runs under `local`, and a sandboxed session
    /// holding a capability token reaches the daemon only through that
    /// listener. The listener is the gated one: a request with no session or
    /// SDK token is refused with `401`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn the_inline_access_point_serves_a_session_listener() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let config = ServerConfig {
            database_path: dir.path().join("rest.sqlite").to_string_lossy().into_owned(),
            recordings_dir: Some(dir.path().join("recordings")),
            ..ServerConfig::default()
        };
        let access_point = start_inline_access_point(config).await.expect("inline access point");
        assert_eq!(
            access_point.state.config.session_listener_addr,
            Some(access_point.session_listener),
            "the executor's session capabilities are built from this address"
        );
        assert!(access_point.session_listener.ip().is_loopback());

        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client")
            .get(format!(
                "http://{}/api/v1/healthz",
                access_point.session_listener
            ))
            .send()
            .await
            .expect("the session listener answers");
        assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("AhSessionToken, AhSdkToken"),
            "the token-only gate answers, not the open REST application"
        );
    }

    /// Tests Unix domain socket forwarding sends and receives messages correctly.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn uds_forwarding_round_trip() {
        use tokio::net::UnixListener;

        let dir = tempfile::tempdir().expect("tmpdir");
        let sock = dir.path().join("acp-echo.sock");
        let listener = UnixListener::bind(&sock).expect("bind uds");
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept uds");
            let (mut r, mut w) = stream.into_split();
            io::copy(&mut r, &mut w).await.expect("copy uds");
        });

        let (client_side, bridge_side) = tokio::io::duplex(1024);
        let (bridge_reader, bridge_writer) = tokio::io::split(bridge_side);
        let forward = tokio::spawn(async move {
            forward_uds_with_io(
                &sock,
                DaemonizeMode::Never,
                1,
                bridge_reader,
                bridge_writer,
                None,
            )
            .await
            .unwrap();
        });

        let (client_reader, mut client_writer) = tokio::io::split(client_side);
        client_writer.write_all(b"ping\n").await.expect("write uds");
        let mut buf_reader = BufReader::new(client_reader);
        let mut echoed = String::new();
        buf_reader.read_line(&mut echoed).await.expect("read uds echo");
        assert_eq!(echoed, "ping\n");

        drop(client_writer);
        drop(buf_reader);
        forward.abort();
        server.abort();
    }

    /// Verifies that an ACP UDS bound by `handle_daemon_connection` (the
    /// per-connection helper now used by both the unified daemon's
    /// accept handler and the M5-vintage standalone access-point) faithfully
    /// bridges stdio to the upstream WebSocket. Replaces the M5
    /// `auto_daemonizes_when_socket_missing` test, whose auto-spawn
    /// behavior moved to `daemon::run_serve` in M6.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn handle_daemon_connection_bridges_to_upstream_websocket() {
        use tokio::net::UnixListener;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let ws = tokio_tungstenite::accept_async(stream).await.expect("ws accept");
            let (mut sink, mut stream) = ws.split();
            while let Some(msg) = stream.next().await {
                let msg = msg.expect("message");
                if let Ok(text) = msg.to_text() {
                    sink.send(Message::Text(text.to_string())).await.expect("send");
                }
            }
        });

        let dir = tempfile::tempdir().expect("tmpdir");
        let sock = dir.path().join("acp-daemon.sock");

        let upstream = DaemonUpstream::WebSocket(format!("ws://{}/", addr));
        let uds_listener = UnixListener::bind(&sock).expect("bind uds");
        let upstream_clone = upstream.clone();
        let daemon_accept = tokio::spawn(async move {
            let (uds_stream, _) = uds_listener.accept().await.expect("accept uds");
            handle_daemon_connection(uds_stream, upstream_clone, AuthConfig::default(), 3)
                .await
                .expect("handle_daemon_connection");
        });

        let (client_side, bridge_side) = tokio::io::duplex(1024);
        let (bridge_reader, bridge_writer) = tokio::io::split(bridge_side);
        let forward = tokio::spawn(async move {
            forward_uds_with_io(
                &sock,
                DaemonizeMode::Never,
                1,
                bridge_reader,
                bridge_writer,
                None,
            )
            .await
            .unwrap();
        });

        let (client_reader, mut client_writer) = tokio::io::split(client_side);
        client_writer.write_all(b"ping\n").await.expect("write uds");
        let mut buf_reader = BufReader::new(client_reader);
        let mut echoed = String::new();
        buf_reader.read_line(&mut echoed).await.expect("read uds echo");
        assert_eq!(echoed.trim(), "ping");

        forward.abort();
        daemon_accept.abort();
        server.abort();
    }

    /// Tests SSH-style port forwarding: a TCP forwarder bridges client TCP
    /// to an ACP UDS handled by `handle_daemon_connection`, which itself
    /// proxies to a WebSocket echo server. This is the same scenario as
    /// the M5 `ssh_style_port_forward_simulation` but no longer relies on
    /// the removed `run_access_point_daemon`; instead it exercises the
    /// daemon's per-connection helper directly.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn ssh_style_port_forward_simulation() {
        use tokio::net::{TcpListener, TcpStream, UnixListener};

        // Upstream websocket echo server.
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_server = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.expect("accept ws");
            let ws = tokio_tungstenite::accept_async(stream).await.expect("ws accept");
            let (mut sink, mut stream) = ws.split();
            while let Some(msg) = stream.next().await {
                let msg = msg.expect("message");
                if let Ok(text) = msg.to_text() {
                    sink.send(Message::Text(text.to_string())).await.expect("send");
                }
            }
        });

        let dir = tempfile::tempdir().expect("tmpdir");
        let uds_path = dir.path().join("bridge.sock");
        let uds_listener = UnixListener::bind(&uds_path).expect("bind uds");
        let upstream = DaemonUpstream::WebSocket(format!("ws://{}/", ws_addr));
        let daemon = tokio::spawn(async move {
            loop {
                let (uds_stream, _) = match uds_listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let upstream = upstream.clone();
                tokio::spawn(async move {
                    let _ =
                        handle_daemon_connection(uds_stream, upstream, AuthConfig::default(), 10)
                            .await;
                });
            }
        });

        // Simulate ssh -L style TCP forwarder to the UDS.
        let fwd_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind fwd");
        let fwd_addr = fwd_listener.local_addr().unwrap();
        let uds_clone = uds_path.clone();
        let forwarder = tokio::spawn(async move {
            loop {
                let (mut tcp_stream, _) = match fwd_listener.accept().await {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let uds_clone = uds_clone.clone();
                tokio::spawn(async move {
                    if let Ok(uds_stream) = UnixStream::connect(&uds_clone).await {
                        let (mut uds_r, mut uds_w) = uds_stream.into_split();
                        let (mut tcp_r, mut tcp_w) = tcp_stream.split();
                        let _ = tokio::join!(
                            io::copy(&mut tcp_r, &mut uds_w),
                            io::copy(&mut uds_r, &mut tcp_w)
                        );
                    }
                });
            }
        });

        let mut client = TcpStream::connect(fwd_addr).await.expect("connect forward");
        client.write_all(b"hello\n").await.expect("write");
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read");
        assert_eq!(line.trim(), "hello");

        forwarder.abort();
        daemon.abort();
        ws_server.abort();
    }

    #[derive(Clone)]
    struct FakeBridgeClient {
        sessions: Arc<Mutex<HashMap<String, Session>>>,
        streams: StreamSenders,
    }

    type StreamSenders = Arc<
        Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<Result<SessionEvent, String>>>>,
    >;

    impl FakeBridgeClient {
        fn new() -> Self {
            Self {
                sessions: Arc::new(Mutex::new(HashMap::new())),
                streams: Arc::new(Mutex::new(HashMap::new())),
            }
        }

        fn seed_session(&self, id: &str) -> Session {
            let session = sample_session(id);
            self.sessions.lock().unwrap().insert(id.to_string(), session.clone());
            session
        }
    }

    fn sample_session(id: &str) -> Session {
        Session {
            cost: None,
            id: id.to_string(),
            org_id: None,
            project_id: None,
            task: ah_rest_api_contract::TaskInfo {
                prompt: "hello".into(),
                attachments: HashMap::new(),
                labels: HashMap::new(),
            },
            agent: AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: ah_domain_types::AgentSoftware::Claude,
                    version: "latest".into(),
                },
                model: "sonnet".into(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: ah_rest_api_contract::WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: None,
                transport: None,
                snapshot_provider: "mock".into(),
                snapshot_preference: Vec::new(),
                mount_path: "/workspace".into(),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: ah_rest_api_contract::VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            status: ah_rest_api_contract::SessionStatus::Running,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            started_at: None,
            ended_at: None,
            parent_session_ids: Vec::new(),
            continues_from: None,
            forked_from: None,
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            activity: Default::default(),
            description: None,
            handle: None,
            withheld: Vec::new(),
            manager: None,
            links: ah_rest_api_contract::SessionLinks {
                self_link: "self".into(),
                events: "events".into(),
                logs: "logs".into(),
            },
            priority: Default::default(),
            origin_front_end: Default::default(),
            allowed_tools: None,
        }
    }

    #[async_trait]
    impl BridgeClient for FakeBridgeClient {
        async fn list_sessions(
            &self,
            _filters: Option<&FilterQuery>,
        ) -> Result<ah_rest_api_contract::SessionListResponse, String> {
            let items = self.sessions.lock().unwrap().values().cloned().collect();
            Ok(ah_rest_api_contract::SessionListResponse {
                items,
                next_page: None,
                total: Some(2),
                offset: None,
            })
        }

        async fn get_session(&self, session_id: &str) -> Result<Session, String> {
            self.sessions
                .lock()
                .unwrap()
                .get(session_id)
                .cloned()
                .ok_or_else(|| "missing session".into())
        }

        async fn create_task(
            &self,
            _request: &CreateTaskRequest,
        ) -> Result<ah_rest_api_contract::CreateTaskResponse, String> {
            let id = format!("sess-{}", self.sessions.lock().unwrap().len() + 1);
            let session = sample_session(&id);
            self.sessions.lock().unwrap().insert(id.clone(), session);
            Ok(ah_rest_api_contract::CreateTaskResponse {
                task_id: uuid::Uuid::new_v4().to_string(),
                session_ids: vec![id],
                status: ah_rest_api_contract::SessionStatus::Running,
                links: ah_rest_api_contract::TaskLinks {
                    self_link: "self".into(),
                    events: "events".into(),
                    logs: "logs".into(),
                },
                fleet: None,
                phase: None,
                executive_summary: None,
                elapsed_ms: None,
                origins: Vec::new(),
            })
        }

        async fn cancel_session(&self, session_id: &str) -> Result<(), String> {
            self.sessions.lock().unwrap().remove(session_id);
            Ok(())
        }

        async fn pause_session(&self, _session_id: &str) -> Result<(), String> {
            Ok(())
        }

        async fn resume_session(&self, _session_id: &str) -> Result<(), String> {
            Ok(())
        }

        async fn prompt_session(
            &self,
            session_id: &str,
            request: &SessionPromptRequest,
        ) -> Result<SessionPromptResponse, String> {
            if request.prompt.contains("fail") {
                return Err("prompt rejected".into());
            }
            Ok(SessionPromptResponse {
                session_id: session_id.to_string(),
                accepted: true,
                relayed: false,
                operation_id: request.operation_id.clone(),
                delivery_state: Some("delivered".to_string()),
                prompt_status: None,
                stop_reason: None,
                stop_detail: None,
                limit_chars: None,
                used_chars: None,
                current_chars: Some(request.prompt.len()),
                over_limit_by: None,
                remaining_chars: None,
                origin_queued: false,
            })
        }

        async fn stream_session_events(
            &self,
            session_id: &str,
            _after: Option<usize>,
        ) -> Result<BoxStream<'static, Result<SessionEvent, String>>, String> {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            self.streams.lock().unwrap().insert(session_id.to_string(), tx);
            Ok(Box::pin(
                tokio_stream::wrappers::UnboundedReceiverStream::new(rx),
            ))
        }
    }

    /// Tests REST bridge handles session listing, prompts, and cancellation.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn rest_bridge_handles_basic_flows() {
        use tokio::io::AsyncWriteExt;

        let client = FakeBridgeClient::new();
        client.seed_session("s-1");
        client.seed_session("s-2");

        let (front, back) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(back);
        let bridge = tokio::spawn(async move {
            run_rest_bridge_with_client(
                client.clone(),
                Some("s-1"),
                BufReader::new(reader),
                writer,
                DaemonizeMode::Auto,
                10,
            )
            .await
            .unwrap();
        });

        let (front_reader, mut front_writer) = tokio::io::split(front);
        let mut reader_front = BufReader::new(front_reader);

        async fn read_until_contains<R: AsyncBufRead + Unpin>(
            reader: &mut R,
            needle: &str,
        ) -> String {
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                if line.contains(needle) {
                    return line;
                }
            }
        }

        // initialize
        front_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n")
            .await
            .unwrap();
        let init_line = read_until_contains(&mut reader_front, "\"id\":1").await;
        assert!(init_line.contains("\"transports\":[\"stdio\"]"));

        // session/list
        front_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/list\"}\n")
            .await
            .unwrap();
        let list_line = read_until_contains(&mut reader_front, "\"id\":2").await;
        assert!(list_line.contains("\"items\""));

        // pause/resume
        front_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"session/pause\",\"params\":{\"sessionId\":\"s-1\"}}\n")
            .await
            .unwrap();
        let pause_line = read_until_contains(&mut reader_front, "\"id\":4").await;
        assert!(pause_line.contains("\"result\":{}"));

        front_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"session/resume\",\"params\":{\"sessionId\":\"s-1\"}}\n")
            .await
            .unwrap();
        let resume_line = read_until_contains(&mut reader_front, "\"id\":5").await;
        assert!(resume_line.contains("\"result\":{}"));

        front_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"session/cancel\",\"params\":{\"sessionId\":\"s-2\"}}\n")
            .await
            .unwrap();
        let cancel_line = read_until_contains(&mut reader_front, "\"id\":6").await;
        assert!(cancel_line.contains("\"result\":{}"));

        // prompt error
        front_writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"s-1\",\"prompt\":\"fail please\"}}\n")
            .await
            .unwrap();
        let err_line = read_until_contains(&mut reader_front, "\"id\":3").await;
        assert!(err_line.contains("prompt rejected"));

        bridge.abort();
    }

    /// The bridge creates a server's session without the sandbox of a
    /// `session/new`, so a profile the server does not support is refused,
    /// naming it and saying that nothing was started. Controls: the two
    /// supported names, and none.
    #[test]
    #[serial_test::parallel(env)]
    fn a_bridged_session_new_under_an_unsupported_sandbox_profile_is_refused() {
        let request = |sandbox: Value| {
            build_create_task(json!({ "prompt": "hi", "_meta": { "sandbox": sandbox } }))
        };
        let why = match request(json!({ "profile": "default-tight" })) {
            Err(why) => why,
            Ok(made) => panic!("the bridge under the profile default-tight: {made:?}"),
        };
        for needle in ["sandbox.profile \"default-tight\"", "nothing was started"] {
            assert!(why.contains(needle), "{needle:?} is missing: {why}");
        }
        for sandbox in [
            json!({ "profile": "local" }),
            json!({ "profile": "disabled" }),
            json!({}),
        ] {
            let made = request(sandbox.clone());
            assert!(made.is_ok(), "{sandbox} was refused: {made:?}");
        }
    }

    /// The bridge's request carries no sandbox, so a `session/new` that sets
    /// anything in `_meta.sandbox` beside the profile is refused, naming each
    /// setting and saying that nothing was started. Controls: settings that ask
    /// for nothing, a supported profile, and no sandbox.
    #[test]
    #[serial_test::parallel(env)]
    fn a_bridged_session_new_whose_sandbox_would_be_dropped_is_refused() {
        let request = |sandbox: Value| {
            build_create_task(json!({ "prompt": "hi", "_meta": { "sandbox": sandbox } }))
        };
        for (sandbox, names) in [
            (
                json!({ "blacklist-paths": ["/srv/a"] }),
                vec!["sandbox.blacklist-paths"],
            ),
            (
                json!({ "overlay-paths": ["/srv/a"] }),
                vec!["sandbox.overlay-paths"],
            ),
            (
                json!({ "profile": "local", "allow-network": false, "mode": "static" }),
                vec!["sandbox.allow-network", "sandbox.mode"],
            ),
            (json!("static"), vec!["sandbox"]),
        ] {
            let why = match request(sandbox.clone()) {
                Err(why) => why,
                Ok(made) => panic!("the bridge drops {sandbox}: {made:?}"),
            };
            for needle in names.into_iter().chain(["nothing was started"]) {
                assert!(why.contains(needle), "{needle:?} is missing: {why}");
            }
        }
        for sandbox in [
            json!({ "profile": "local", "blacklist-paths": [], "mode": null, "limits": {} }),
            json!({}),
            Value::Null,
        ] {
            let made = request(sandbox.clone());
            assert!(made.is_ok(), "{sandbox} was refused: {made:?}");
        }
    }
}

async fn forward_websocket(url: &str) -> Result<()> {
    let stdin = BufReader::new(io::stdin());
    let stdout = io::stdout();
    forward_websocket_with_io(url, stdin, stdout).await
}

async fn forward_websocket_with_io<R, W>(url: &str, reader: R, writer: W) -> Result<()>
where
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (ws_stream, _) = connect_async(url)
        .await
        .with_context(|| format!("failed to connect to {url}"))?;
    let (mut sink, mut stream) = ws_stream.split();

    // Socket → writer
    let mut writer = writer;
    let stdout_task = tokio::spawn(async move {
        while let Some(msg) = stream.next().await {
            let msg = msg?;
            match msg {
                Message::Text(text) => {
                    writer.write_all(text.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                    writer.flush().await?;
                }
                Message::Binary(bin) => {
                    writer.write_all(&bin).await?;
                    writer.flush().await?;
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok::<(), tokio_tungstenite::tungstenite::Error>(())
    });

    // reader → socket
    let stdin_task = tokio::spawn(async move {
        let mut lines = reader.lines();
        while let Some(line) = lines.next_line().await? {
            sink.send(Message::Text(line)).await?;
        }
        Ok::<(), tokio_tungstenite::tungstenite::Error>(())
    });

    let (_, _) = tokio::try_join!(stdout_task, stdin_task)?;
    Ok(())
}

/// Auto-spawn the unified daemon (if needed) and bridge stdin/stdout to
/// its `acp_sock`. This is the M6 entry for `ah acp server` running
/// against the unified daemon.
#[cfg(unix)]
async fn run_acp_thin_client(
    user_endpoint: PathBuf,
    mode: DaemonizeMode,
    idle_timeout_flag: Option<u64>,
    remote_server: Option<String>,
    preload_session: Option<&str>,
) -> Result<()> {
    let idle_timeout = idle_timeout_flag.unwrap_or(crate::daemon::idle::DEFAULT_IDLE_TIMEOUT_SECS);
    let default_acp = default_uds_path();
    let acp_sock_path = if user_endpoint == default_acp {
        // Default endpoint: route through the unified daemon.
        match ensure_unified_daemon(idle_timeout_flag, remote_server.as_deref(), mode).await {
            Ok(p) => p,
            Err(err) if matches!(mode, DaemonizeMode::Never) => {
                // Fall back to inline mode below.
                warn!(
                    ?err,
                    "unified daemon unreachable; falling back to inline mode"
                );
                return run_inline_fallback(remote_server, preload_session, idle_timeout).await;
            }
            Err(err) => return Err(err),
        }
    } else {
        // Caller supplied an explicit UDS path; honor it as-is.
        user_endpoint
    };

    forward_uds(
        &acp_sock_path,
        mode,
        idle_timeout,
        remote_server,
        preload_session,
    )
    .await
}

#[cfg(unix)]
async fn run_inline_fallback(
    remote_server: Option<String>,
    preload_session: Option<&str>,
    idle_timeout: u64,
) -> Result<()> {
    if let Some(base) = remote_server {
        run_rest_bridge(&base, preload_session, DaemonizeMode::Never, idle_timeout).await
    } else {
        run_inline_access_point(idle_timeout).await
    }
}

/// Discover or spawn the unified daemon and return its `acp_sock` path.
///
/// When `mode` is `Auto`, this calls `ah_server::ensure_daemon_running`
/// (which fork+execs the unified daemon as needed). When `mode` is
/// `Never` or `Disabled`, this connects only if the daemon is already
/// up; otherwise it returns an error so the inline fallback path can
/// run.
/// The argv `ah acp` spawns the unified daemon with.
///
/// Only an explicit `--idle-timeout` is forwarded: without one the daemon
/// reads `daemon.idle-timeout-secs` itself, which a forwarded default would
/// override (Auto-Daemonization.md §_Activity and idle shutdown_).
#[cfg(unix)]
fn unified_daemon_spawn_args(
    exe: &Path,
    log_file: &Path,
    idle_timeout: Option<u64>,
    remote_server: Option<&str>,
) -> Vec<std::ffi::OsString> {
    let mut spawn_args: Vec<std::ffi::OsString> = vec![
        exe.into(),
        "--log-file".into(),
        log_file.into(),
        // The on-demand spawn's argv (`specs/Auto-Daemonization.md` AD-AREQ7):
        // the hidden `ah daemon serve`, whose `--daemon-child` keeps the
        // deprecation banner meant for a person out of the daemon's log.
        "daemon".into(),
        "serve".into(),
        "--daemon-child".into(),
    ];
    if let Some(secs) = idle_timeout {
        spawn_args.push("--idle-timeout".into());
        spawn_args.push(secs.to_string().into());
    }
    if let Some(url) = remote_server {
        spawn_args.push("--remote-server".into());
        spawn_args.push(url.into());
    }
    spawn_args
}

#[cfg(unix)]
async fn ensure_unified_daemon(
    idle_timeout: Option<u64>,
    remote_server: Option<&str>,
    mode: DaemonizeMode,
) -> Result<PathBuf> {
    // SC2 (B): prefer the new `server.pid` location; fall back to the
    // legacy `daemon.pid` while migration is in flight.
    let pid_file_path = if std::env::var_os("AH_DAEMON_PID_FILE").is_some() {
        ah_server::paths::pid_file_path_from_env_or_default()
    } else {
        let new_path = ah_server::paths::default_pid_file_path();
        if new_path.exists() {
            new_path
        } else {
            let legacy = ah_server::paths::legacy_default_pid_file_path();
            if legacy.exists() { legacy } else { new_path }
        }
    };
    let control_sock_path = ah_server::paths::control_socket_path_from_env_or_default();

    if matches!(mode, DaemonizeMode::Disabled) {
        bail!("daemonize=disabled and no daemon running");
    }

    let exe = std::env::current_exe().context("locating current executable")?;
    let log_file = ah_logging::daemon_log_path();
    if let Some(parent) = log_file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    // The on-demand spawn's argv, the hidden `ah daemon serve --daemon-child`
    // (`unified_daemon_spawn_args`, `specs/Auto-Daemonization.md` AD-AREQ7).
    let spawn_args = unified_daemon_spawn_args(&exe, &log_file, idle_timeout, remote_server);

    let payload_version = crate::daemon::payload_version_for_executable(&exe);
    let mut spawn_env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
        std::env::vars_os().collect();
    spawn_env.retain(|(key, _)| key != std::ffi::OsStr::new("AH_DAEMON_PAYLOAD_VERSION"));
    spawn_env.push((
        std::ffi::OsString::from("AH_DAEMON_PAYLOAD_VERSION"),
        std::ffi::OsString::from(&payload_version),
    ));

    let opts = ah_server::client::EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path,
        spawn_args,
        spawn_env,
        expected_version: Some(payload_version),
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        // Generous, and decoupled from idle_timeout: discovery must wait for a
        // cold daemon start (migrations + socket bind) which under load takes
        // tens of seconds while making progress. The previous `idle_timeout.min(10)`
        // capped this at 10s and failed to reach a healthy-but-slow daemon under
        // load.
        overall_timeout: ah_server::client::daemon_discovery_timeout(),
        launchd_registration: None,
    };

    if matches!(mode, DaemonizeMode::Never) {
        // In Never mode we MUST NOT spawn. Try a direct connect path.
        match ah_server::pidfile::read_pid_file_opt(&pid_file_path)? {
            Some(pf) if ah_server::pidfile::is_pid_alive(pf.pid) => {
                return Ok(pf.acp_sock.unwrap_or_else(default_uds_path));
            }
            _ => bail!("daemonize=never and no live daemon found"),
        }
    }

    let stream = crate::daemon::launchd_start::ensure_daemon_running(opts.clone())
        .await
        .context("ensuring unified daemon is running")?;
    drop(stream);

    let pid = ah_server::pidfile::read_pid_file(&opts.pid_file_path)
        .with_context(|| format!("reading PID file {}", opts.pid_file_path.display()))?;
    Ok(pid.acp_sock.unwrap_or_else(default_uds_path))
}

pub(crate) async fn forward_uds(
    path: &Path,
    mode: DaemonizeMode,
    wait_secs: u64,
    remote_server: Option<String>,
    preload_session: Option<&str>,
) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    match forward_uds_with_io(path, mode, wait_secs, stdin, stdout, remote_server.clone()).await {
        Ok(()) => Ok(()),
        Err(_err) if matches!(mode, DaemonizeMode::Never) => {
            if let Some(base) = remote_server {
                run_rest_bridge(&base, preload_session, DaemonizeMode::Never, wait_secs).await
            } else {
                run_inline_access_point(wait_secs).await
            }
        }
        Err(err) => Err(err),
    }
}

pub(crate) async fn forward_uds_with_io<R, W>(
    path: &Path,
    mode: DaemonizeMode,
    _wait_secs: u64,
    mut reader: R,
    mut writer: W,
    _remote_server: Option<String>,
) -> Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    // M6: this function is now a pure connect-and-bridge helper. The
    // unified daemon's discovery+spawn lives in the `AcpServerArgs::run`
    // orchestrator; any failure to connect surfaces here as an error.
    let endpoint_missing = cfg!(unix) && !path.exists();

    if endpoint_missing {
        match mode {
            DaemonizeMode::Disabled => {
                bail!(
                    "no ACP access point found at {} and daemonize=disabled",
                    path.display()
                );
            }
            DaemonizeMode::Never => {
                bail!(
                    "no ACP access point found at {} and daemonize=never; start one or use --remote-server",
                    path.display()
                );
            }
            DaemonizeMode::Auto => {
                bail!(
                    "no ACP access point found at {}; the unified daemon should be auto-spawned upstream of forward_uds_with_io",
                    path.display()
                );
            }
        }
    }

    let stream = match ah_ipc::connect(path).await {
        Ok(stream) => stream,
        Err(err) => {
            return Err(err).with_context(|| format!("failed to connect to {}", path.display()));
        }
    };
    let (mut uds_reader, mut uds_writer) = tokio::io::split(stream);

    let stdout_task = tokio::spawn(async move {
        io::copy(&mut uds_reader, &mut writer).await?;
        writer.flush().await?;
        Ok::<_, io::Error>(())
    });

    let stdin_task = tokio::spawn(async move {
        io::copy(&mut reader, &mut uds_writer).await?;
        Ok::<_, io::Error>(())
    });

    let (_, _) = tokio::try_join!(stdout_task, stdin_task)?;
    Ok(())
}

pub(crate) async fn handle_daemon_connection<S>(
    stream: S,
    upstream: DaemonUpstream,
    auth: AuthConfig,
    idle_timeout: u64,
) -> Result<()>
where
    S: ah_ipc::IpcStream + 'static,
{
    let (reader_half, writer_half) = tokio::io::split(stream);
    match upstream {
        DaemonUpstream::WebSocket(url) => {
            forward_websocket_with_io(&url, BufReader::new(reader_half), writer_half).await
        }
        DaemonUpstream::Rest(base) => {
            let client = RestClient::from_url(&base, auth)
                .with_context(|| format!("invalid REST base URL {base}"))?;
            run_rest_bridge_with_client(
                client,
                None,
                BufReader::new(reader_half),
                writer_half,
                DaemonizeMode::Auto,
                idle_timeout,
            )
            .await
        }
    }
}

/// Per-connection ACP handler used when no upstream is configured.
///
/// The full inline gateway (`run_inline_access_point`) binds stdio,
/// not an arbitrary UnixStream; routing a per-connection stream into
/// it requires gateway plumbing that lands in M7+. For M6 we accept
/// the connection and close it cleanly — operators that want
/// per-connection ACP without a remote upstream should pass
/// `--remote-server <local-REST-URL>` or run a foreground
/// `ah acp server --daemonize=never`.
pub(crate) async fn run_inline_acp_for_stream<S>(stream: S, _idle_timeout: u64) -> Result<()>
where
    S: ah_ipc::IpcStream + 'static,
{
    drop(stream);
    Ok(())
}

/// Inline access-point fallback used when `--daemonize=never` and no daemon is reachable.
pub(crate) async fn run_inline_access_point(idle_timeout: u64) -> Result<()> {
    let mut config = ServerConfig::default();
    config.acp.enabled = true;
    config.acp.transport = AcpTransportMode::Stdio;
    config.acp.auth_policy = AcpAuthPolicy::Anonymous;
    config.acp.idle_timeout_secs = idle_timeout;
    config.acp.uds_path = None;
    // The same `[history] key-storage` the daemon honours, so this server
    // never migrates a configured Linux key file into the Secret Service.
    config.chat_history_key_storage = crate::chat_history_cmd::configured_history_key_storage();
    config.history_index_features = crate::chat_history_cmd::configured_history_index_features();
    // And the same data-access policy (SDS6).
    config.data_access_policy = crate::data_access_cmd::configured_data_access_policy();

    let access_point = start_inline_access_point(config).await?;
    tracing::info!(
        session_listener = %access_point.session_listener,
        "inline ACP access point serving the token-only session listener"
    );
    let gateway = AcpGateway::bind(access_point.config.acp.clone(), access_point.state.clone())
        .await
        .context("binding inline ACP gateway")?;

    // `access_point` (and with it the session listener) lives until the
    // gateway returns.
    let served = gateway.run().await.context("running inline ACP gateway over stdio");
    drop(access_point);
    served
}

/// The state an inline access point serves ACP from, and the session
/// listener it serves beside it.
pub(crate) struct InlineAccessPoint {
    pub(crate) config: ServerConfig,
    pub(crate) state: ah_rest_server::state::AppState,
    /// The token-only session listener's address (`AH_DAEMON_SESSION_URL`).
    pub(crate) session_listener: std::net::SocketAddr,
    _serving: ah_rest_server::channel_inbound::AbortOnDrop,
}

/// Build an inline access point's state over `config`, with the token-only
/// session listener the daemon binds (`crate::daemon::runtime`, SDS5).
///
/// A session its executor launches names no sandbox, so it runs under the
/// launcher's default profile, `local` (`specs/CLI/sandbox.md` § Sandbox
/// Profile Selection and Shared Flags), and a sandboxed session that holds a
/// capability token reaches the daemon only through that listener: the Linux
/// sandbox opens exactly its port (`specs/Sandboxing/Local-Sandboxing-on-Linux.md`,
/// "Egress is not the host's loopback"). Without it the executor hands the
/// session no `AH_DAEMON_SESSION_URL`, and the session cannot reach its
/// history, notifications or data sources.
pub(crate) async fn start_inline_access_point(
    mut config: ServerConfig,
) -> Result<InlineAccessPoint> {
    let session_listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .context("binding the inline access point's session listener")?;
    let session_addr =
        session_listener.local_addr().context("reading the session listener address")?;
    config.session_listener_addr = Some(session_addr);

    let deps = DefaultServerDependencies::new(config.clone())
        .await
        .context("building inline access-point state")?;
    let mut state = deps.into_state();
    // LR1: install the platform-default service activator so the
    // dispatch path can wake a currently-offline enrolled executor.
    let activator = crate::server::service_activator::platform_default();
    state.executor_activator = activator.clone();
    state.executor_presence.set_activator(activator).await;
    let serving =
        ah_rest_server::Server::spawn_session_listener(state.clone(), &config, session_listener);
    Ok(InlineAccessPoint {
        config,
        state,
        session_listener: session_addr,
        _serving: ah_rest_server::channel_inbound::AbortOnDrop(serving),
    })
}

pub(crate) fn rest_auth_from_env() -> AuthConfig {
    let api_key = ah_proc_contain::server_secrets::var("AH_API_KEY").ok();
    let bearer = ah_proc_contain::server_secrets::var("AH_JWT")
        .ok()
        .or_else(|| ah_proc_contain::server_secrets::var("AH_BEARER").ok());
    if let Some(key) = api_key {
        AuthConfig {
            method: AuthMethod::api_key(key),
            org_id: None,
            team_id: None,
            user_id: None,
        }
    } else if let Some(token) = bearer {
        AuthConfig {
            method: AuthMethod::bearer(token),
            org_id: None,
            team_id: None,
            user_id: None,
        }
    } else {
        AuthConfig::default()
    }
}

/// Minimal REST→ACP bridge: maps a subset of ACP methods to REST API calls and
/// forwards REST session events as `session/update` notifications over the
/// provided I/O channels. The public CLI uses stdio; tests can inject in-memory
/// streams via `run_rest_bridge_with_client`.
async fn run_rest_bridge(
    base_url: &str,
    preload_session: Option<&str>,
    _daemonize: DaemonizeMode,
    _idle_timeout: u64,
) -> Result<()> {
    let auth = rest_auth_from_env();

    let client = RestClient::from_url(base_url, auth.clone())
        .with_context(|| format!("invalid base URL {base_url}"))?;
    let stdin = BufReader::new(io::stdin());
    let stdout = io::stdout();
    run_rest_bridge_with_client(
        client,
        preload_session,
        stdin,
        stdout,
        _daemonize,
        _idle_timeout,
    )
    .await
}

#[async_trait]
trait BridgeClient: Clone + Send + Sync + 'static {
    async fn list_sessions(
        &self,
        filters: Option<&FilterQuery>,
    ) -> Result<SessionListResponse, String>;
    async fn get_session(&self, session_id: &str) -> Result<Session, String>;
    async fn create_task(
        &self,
        request: &CreateTaskRequest,
    ) -> Result<ah_rest_api_contract::CreateTaskResponse, String>;
    async fn cancel_session(&self, session_id: &str) -> Result<(), String>;
    async fn pause_session(&self, session_id: &str) -> Result<(), String>;
    async fn resume_session(&self, session_id: &str) -> Result<(), String>;
    async fn prompt_session(
        &self,
        session_id: &str,
        request: &SessionPromptRequest,
    ) -> Result<SessionPromptResponse, String>;
    async fn stream_session_events(
        &self,
        session_id: &str,
        after: Option<usize>,
    ) -> Result<BoxStream<'static, Result<SessionEvent, String>>, String>;
}

#[async_trait]
impl BridgeClient for RestClient {
    async fn list_sessions(
        &self,
        filters: Option<&FilterQuery>,
    ) -> Result<SessionListResponse, String> {
        RestClient::list_sessions(self, filters).await.map_err(|e| e.to_string())
    }

    async fn get_session(&self, session_id: &str) -> Result<Session, String> {
        RestClient::get_session(self, session_id).await.map_err(|e| e.to_string())
    }

    async fn create_task(
        &self,
        request: &CreateTaskRequest,
    ) -> Result<ah_rest_api_contract::CreateTaskResponse, String> {
        RestClient::create_task(self, request).await.map_err(|e| e.to_string())
    }

    async fn cancel_session(&self, session_id: &str) -> Result<(), String> {
        RestClient::cancel_session(self, session_id).await.map_err(|e| e.to_string())
    }

    async fn pause_session(&self, session_id: &str) -> Result<(), String> {
        RestClient::pause_session(self, session_id).await.map_err(|e| e.to_string())
    }

    async fn resume_session(&self, session_id: &str) -> Result<(), String> {
        RestClient::resume_session(self, session_id).await.map_err(|e| e.to_string())
    }

    async fn prompt_session(
        &self,
        session_id: &str,
        request: &SessionPromptRequest,
    ) -> Result<SessionPromptResponse, String> {
        RestClient::prompt_session(self, session_id, request)
            .await
            .map_err(|e| e.to_string())
    }

    async fn stream_session_events(
        &self,
        session_id: &str,
        after: Option<usize>,
    ) -> Result<BoxStream<'static, Result<SessionEvent, String>>, String> {
        let stream = RestClient::follow_session_events(self, session_id, after)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Box::pin(stream.map(|item| item.map_err(|e| e.to_string()))))
    }
}

async fn run_rest_bridge_with_client<C, R, W>(
    client: C,
    preload_session: Option<&str>,
    reader: R,
    writer: W,
    _daemonize: DaemonizeMode,
    _idle_timeout: u64,
) -> Result<()>
where
    C: BridgeClient,
    R: AsyncBufRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let writer = Arc::new(AsyncMutex::new(writer));
    let subscriptions: Arc<AsyncMutex<Vec<tokio::task::JoinHandle<()>>>> =
        Arc::new(AsyncMutex::new(vec![]));

    if let Some(sess) = preload_session {
        spawn_session_stream(
            sess.to_string(),
            None,
            client.clone(),
            writer.clone(),
            subscriptions.clone(),
        )
        .await?;
        if let Ok(session) = client.get_session(sess).await {
            send_session_notification(&writer, session_snapshot_to_notification(&session))
                .await
                .ok();
        }
    }

    let mut lines = reader.lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(err) => {
                send_json_lines(&writer, json_error(Value::Null, -32700, &err.to_string()))
                    .await
                    .ok();
                continue;
            }
        };
        let id = value.get("id").cloned().unwrap_or(Value::Null);
        let method = value.get("method").and_then(|m| m.as_str());
        let params = value.get("params").cloned().unwrap_or(Value::Null);

        let result = match method {
            Some("initialize") => Ok(json!({
                "protocolVersion": "1.0",
                "capabilities": {
                    "loadSession": true,
                    "promptCapabilities": { "image": false, "audio": false, "embeddedContext": false, "meta": null },
                    "mcp": { "http": true, "sse": true, "meta": null },
                    "transports": ["stdio"],
                    "_meta": { "agent.harbor": { "transports": ["stdio"] } }
                },
                "authMethods": []
            })),
            Some("session/list") => {
                let filters: Option<FilterQuery> = serde_json::from_value(params.clone()).ok();
                client
                    .list_sessions(filters.as_ref())
                    .await
                    .map(|resp| json!({ "items": resp.items, "total": resp.total.unwrap_or(resp.items.len() as u32) }))
            }
            Some("session/load") => {
                if let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) {
                    let after = params.get("after").and_then(|v| v.as_u64()).map(|v| v as usize);
                    spawn_session_stream(
                        session_id.to_string(),
                        after,
                        client.clone(),
                        writer.clone(),
                        subscriptions.clone(),
                    )
                    .await
                    .ok();
                    match client.get_session(session_id).await {
                        Ok(session) => {
                            if after.unwrap_or(0) == 0 {
                                send_session_notification(
                                    &writer,
                                    session_snapshot_to_notification(&session),
                                )
                                .await
                                .ok();
                            }
                            Ok(session_to_response(&session))
                        }
                        Err(err) => Ok(json!({
                            "sessionId": session_id,
                            "status": "unknown",
                            "_meta": {
                                "_ah": {
                                    "ahrBacked": true,
                                    "after": after,
                                    "metadataUnavailable": err,
                                }
                            }
                        })),
                    }
                } else {
                    Err("missing sessionId".into())
                }
            }
            Some("session/new") => match build_create_task(params.clone()) {
                Ok(req) => client.create_task(&req).await.map(|resp| {
                    let sid = resp.session_ids.first().cloned().unwrap_or_default();
                    tokio::spawn(spawn_session_stream(
                        sid.clone(),
                        None,
                        client.clone(),
                        writer.clone(),
                        subscriptions.clone(),
                    ));
                    json!({ "sessionId": sid, "status": resp.status })
                }),
                Err(err) => Err(err),
            },
            Some("session/cancel") => {
                if let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) {
                    client.cancel_session(session_id).await.map(|_| json!({}))
                } else {
                    Err("missing sessionId".into())
                }
            }
            Some("session/pause") => {
                if let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) {
                    client.pause_session(session_id).await.map(|_| json!({}))
                } else {
                    Err("missing sessionId".into())
                }
            }
            Some("session/resume") => {
                if let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) {
                    client.resume_session(session_id).await.map(|_| json!({}))
                } else {
                    Err("missing sessionId".into())
                }
            }
            Some("session/prompt") => {
                if let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) {
                    match prompt_from_params(&params) {
                        Ok(req) => client
                            .prompt_session(session_id, &req)
                            .await
                            .map(|resp| serde_json::to_value(resp).unwrap_or_else(|_| json!({}))),
                        Err(err) => Err(err),
                    }
                } else {
                    Err("missing sessionId".into())
                }
            }
            _ => Err("method not found".into()),
        };

        match result {
            Ok(res) => {
                send_json_lines(&writer, json!({"jsonrpc":"2.0","id":id,"result":res}))
                    .await
                    .ok();
            }
            Err(err) => {
                send_json_lines(&writer, json_error(id, -32000, &err)).await.ok();
            }
        }
    }

    // Graceful shutdown: drop subscriptions
    let mut subs = subscriptions.lock().await;
    for handle in subs.drain(..) {
        handle.abort();
    }

    Ok(())
}

async fn spawn_session_stream<C, W>(
    session_id: String,
    after: Option<usize>,
    client: C,
    writer: Arc<AsyncMutex<W>>,
    subscriptions: Arc<AsyncMutex<Vec<tokio::task::JoinHandle<()>>>>,
) -> Result<()>
where
    C: BridgeClient,
    W: AsyncWrite + Unpin + Send + 'static,
{
    match client.stream_session_events(&session_id, after).await {
        Ok(mut stream) => {
            let writer_clone = writer.clone();
            let handle = tokio::spawn(async move {
                while let Some(item) = stream.next().await {
                    match item {
                        Ok(event) => {
                            let notif = session_event_to_notification(&session_id, &event);
                            let _ = send_session_notification(&writer_clone, notif).await;
                            if is_terminal_status_event(&event) {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = send_json_lines(
                                &writer_clone,
                                json_error(Value::Null, -32000, &err.to_string()),
                            )
                            .await;
                            break;
                        }
                    }
                }
            });
            subscriptions.lock().await.push(handle);
        }
        Err(_) => {
            if let Ok(session) = client.get_session(&session_id).await {
                send_session_notification(&writer, session_snapshot_to_notification(&session))
                    .await
                    .ok();
            }
        }
    }
    Ok(())
}

fn is_terminal_status_event(event: &SessionEvent) -> bool {
    matches!(event, SessionEvent::Status(status) if status.status.is_terminal())
}

/// Why a `session/new` is refused whose `_meta.sandbox` sets anything beside
/// `profile`: [`build_create_task`]'s request carries none of it, so the agent
/// would run without what was asked for. A setting that is `null` or an empty
/// list or object asks for nothing.
fn unsent_sandbox_settings(params: &Value) -> Option<String> {
    let unset = |value: &Value| match value {
        Value::Null => true,
        Value::Array(entries) => entries.is_empty(),
        Value::Object(entries) => entries.is_empty(),
        _ => false,
    };
    let sandbox = params.pointer("/_meta/sandbox").filter(|sandbox| !unset(sandbox))?;
    let what = match sandbox.as_object() {
        Some(settings) => settings
            .iter()
            .filter(|(key, value)| key.as_str() != "profile" && !unset(value))
            .map(|(key, _)| format!("sandbox.{key}"))
            .collect::<Vec<_>>()
            .join(", "),
        None => "sandbox".to_string(),
    };
    (!what.is_empty()).then(|| {
        format!(
            "`ah acp` does not hand on {what} of a session/new to the server; nothing was \
             started. Leave it out, or start the agent with `ah agent start` and its sandbox flags"
        )
    })
}

fn build_create_task(params: Value) -> Result<CreateTaskRequest, String> {
    let prompt = params
        .get("prompt")
        .or_else(|| params.get("message"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| "prompt/message is required".to_string())?;
    // The request below carries no sandbox, so the server cannot refuse the
    // name of a profile it does not support: that is done here.
    if let Some(why) = ah_core::agent_executor::acp_sandbox_profile_refusal(&params) {
        return Err(why);
    }

    if let Some(why) = unsent_sandbox_settings(&params) {
        return Err(why);
    }

    let repo_meta = params
        .get("_meta")
        .and_then(|m| m.get("repoUrl"))
        .and_then(|v| v.as_str())
        .and_then(|s| Url::parse(s).ok());

    Ok(CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: params.get("tenantId").and_then(|v| v.as_str()).map(|s| s.to_string()),
        project_id: params.get("projectId").and_then(|v| v.as_str()).map(|s| s.to_string()),
        prompt,
        repo: RepoConfig {
            mode: repo_meta.as_ref().map(|_| RepoMode::Git).unwrap_or(RepoMode::None),
            url: repo_meta,
            branch: params
                .get("_meta")
                .and_then(|m| m.get("branch"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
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
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: ah_domain_types::model_defaults::provider_model("claude"),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None, // Uses default (native for API)
        extensions: None,
        manager: None,
        labels: Default::default(),
        webhooks: Default::default(),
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
    })
}

fn session_to_response(session: &Session) -> Value {
    json!({
        "sessionId": session.id,
        "status": session.status,
        "workspace": {
            "mountPath": session.workspace.mount_path,
            "snapshotProvider": session.workspace.snapshot_provider,
            "readOnly": matches!(session.status, ah_rest_api_contract::SessionStatus::Paused)
        },
        "task": {
            "prompt": session.task.prompt,
            "labels": session.task.labels
        },
        "links": session.links
    })
}

fn prompt_from_params(params: &Value) -> Result<SessionPromptRequest, String> {
    let prompt = params
        .get("prompt")
        .or_else(|| params.get("message"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "prompt/message is required".to_string())?
        .to_string();

    Ok(SessionPromptRequest {
        prompt,
        from: None,
        operation_id: None,
    })
}

async fn send_json_lines<W>(writer: &Arc<AsyncMutex<W>>, payload: Value) -> Result<(), ()>
where
    W: AsyncWrite + Unpin + Send,
{
    let mut guard = writer.lock().await;
    let mut buf = serde_json::to_vec(&payload).map_err(|_| ())?;
    buf.push(b'\n');
    guard.write_all(&buf).await.map_err(|_| ())?;
    guard.flush().await.map_err(|_| ())
}

async fn send_session_notification<W>(
    writer: &Arc<AsyncMutex<W>>,
    notification: SessionNotification,
) -> Result<(), ()>
where
    W: AsyncWriteExt + Unpin + Send,
{
    send_json_lines(writer, notification_envelope(&notification)).await
}

fn json_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}
