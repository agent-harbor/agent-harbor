// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal ACP access-point that forwards each incoming ACP connection on a
//! Unix-domain socket to a freshly spawned ACP-capable agent process.
//! The agent command can be supplied multiple times via `--acp-agent-cmd`.
//! When `--acp-standard-agents` is enabled (default), the access point will
//! auto-discover well-known ACP agents (`opencode`, `goose`) and add them to
//! the launch list if found on PATH.
//!
//! Usage example:
//! `ah agent access-point --acp-uds /tmp/ah-acp.sock --acp-standard-agents false --acp-agent-cmd "mock-agent --scenario /tmp/foo.yaml"`

#![cfg(unix)]

use ah_acp_bridge::{default_uds_path, ensure_uds_parent};
use ah_domain_types::AcpLaunchCommand;
use anyhow::{Context, Result, bail};
use clap::Args;
use futures_util::{SinkExt, future::try_join};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::Arc,
};
use tokio::{net::UnixListener, process::Command, sync::Mutex};
use tokio_stream::StreamExt;
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Args)]
pub struct AccessPointArgs {
    /// Unix-domain socket path to bind for ACP clients (default: platform path)
    #[arg(long = "acp-uds")]
    pub acp_uds: Option<PathBuf>,

    /// External ACP agent command (repeatable). Each value is parsed with shell-style splitting.
    #[arg(long = "acp-agent-cmd", value_name = "CMD", action = clap::ArgAction::Append)]
    pub acp_agent_cmd: Vec<String>,

    /// Auto-discover standard ACP agents (opencode, goose) when present on PATH.
    #[arg(
        long = "acp-standard-agents",
        default_value_t = true,
        action = clap::ArgAction::Set,
        value_name = "BOOL"
    )]
    pub acp_standard_agents: bool,
}

impl AccessPointArgs {
    pub async fn run(self) -> Result<()> {
        let uds = self.acp_uds.clone().unwrap_or_else(default_uds_path);
        ensure_uds_parent(&uds)?;
        if uds.exists() {
            let _ = std::fs::remove_file(&uds);
        }

        let commands = build_agent_commands(&self)?;
        let agents = build_agent_descriptors(commands).await?;

        debug!(?uds, agents = agents.len(), "access-point configured");

        let listener = UnixListener::bind(&uds)
            .with_context(|| format!("bind ACP access point at {}", uds.display()))?;
        let _ = std::fs::set_permissions(&uds, std::fs::Permissions::from_mode(0o600));
        info!("ACP access point listening on {}", uds.display());

        let agents = Arc::new(agents);
        let idx = Arc::new(Mutex::new(0usize));

        loop {
            let (stream, _) = listener.accept().await?;
            let cmds = agents.clone();
            let idx = idx.clone();
            tokio::spawn(async move {
                debug!("accepted ACP client connection");
                if let Err(err) = handle_connection(stream, cmds, idx).await {
                    warn!(?err, "access-point connection closed with error");
                }
            });
        }
    }
}

fn build_agent_commands(args: &AccessPointArgs) -> Result<Vec<AcpLaunchCommand>> {
    let mut commands: Vec<AcpLaunchCommand> = Vec::new();

    tracing::debug!(
        ?args.acp_standard_agents,
        supplied_cmds = %args.acp_agent_cmd.len(),
        "building ACP agent command list"
    );

    for cmd in &args.acp_agent_cmd {
        commands.push(
            AcpLaunchCommand::from_command_string(cmd)
                .map_err(|e| anyhow::anyhow!("invalid --acp-agent-cmd: {e}"))?,
        );
    }

    if args.acp_standard_agents {
        if which::which("opencode").is_ok() {
            tracing::debug!("discovered standard agent on PATH: opencode");
            commands.push(
                AcpLaunchCommand::from_command_string("opencode acp")
                    .expect("static string parses"),
            );
        }
        if which::which("goose").is_ok() {
            tracing::debug!("discovered standard agent on PATH: goose");
            commands.push(
                AcpLaunchCommand::from_command_string("goose acp").expect("static string parses"),
            );
        }
    }

    if commands.is_empty() {
        tracing::warn!(
            "no ACP agents configured or discovered; access point cannot serve models/list"
        );
        bail!("no ACP agents configured; supply --acp-agent-cmd or enable standard agents");
    }

    Ok(commands)
}

#[derive(Debug, Clone)]
struct AgentDescriptor {
    cmd: AcpLaunchCommand,
    /// Human-friendly identifier (usually the binary stem) used for model prefixing
    prefix: String,
    /// Optional agent-provided identity from initialize.agentInfo.name/title
    agent_name: Option<String>,
    /// Models discovered during startup (without prefix)
    models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelInfo {
    model_id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

impl ModelInfo {
    fn prefixed(&self, prefix: &str) -> Self {
        Self {
            model_id: format!("{prefix}/{}", self.model_id),
            name: format!("{prefix}/{}", self.name),
            description: self.description.clone(),
        }
    }
}

async fn build_agent_descriptors(commands: Vec<AcpLaunchCommand>) -> Result<Vec<AgentDescriptor>> {
    let mut seen = HashMap::<String, usize>::new();
    let mut descriptors = Vec::new();

    for cmd in commands {
        let stem = cmd.binary.file_stem().and_then(|s| s.to_str()).unwrap_or("agent").to_string();
        let count = seen.entry(stem.clone()).or_insert(0);
        let prefix = if *count == 0 {
            stem.clone()
        } else {
            format!("{stem}-{}", *count + 1)
        };
        *seen.get_mut(&stem).unwrap() += 1;

        let mut descriptor = AgentDescriptor {
            cmd: cmd.clone(),
            prefix,
            // Default identity: basename of executable/command
            agent_name: Some(stem.clone()),
            models: Vec::new(),
        };

        let (models, agent_name) = probe_agent_models(&descriptor).await.unwrap_or_default();
        descriptor.models = models;
        if let Some(name) = agent_name {
            descriptor.prefix = name.clone();
            descriptor.agent_name = Some(name);
        }
        descriptors.push(descriptor);
    }

    Ok(descriptors)
}

async fn handle_connection(
    stream: tokio::net::UnixStream,
    agents: Arc<Vec<AgentDescriptor>>,
    idx: Arc<Mutex<usize>>,
) -> Result<()> {
    // Derive next agent in round-robin as default for sessions that do not
    // specify a prefixed model.
    let default_agent = {
        let mut guard = idx.lock().await;
        let cmd = agents.get(*guard % agents.len()).cloned().unwrap();
        *guard = guard.saturating_add(1);
        cmd
    };

    run_prefixed_proxy(stream, agents, default_agent).await
}

async fn probe_agent_models(
    descriptor: &AgentDescriptor,
) -> Result<(Vec<ModelInfo>, Option<String>)> {
    let mut child = Command::new(&descriptor.cmd.binary);
    child
        .args(&descriptor.cmd.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .envs(std::env::vars());

    let mut child = match child.spawn() {
        Ok(c) => c,
        Err(err) => {
            warn!(?err, prefix = %descriptor.prefix, "failed to spawn agent during model probe");
            return Ok((Vec::new(), None));
        }
    };

    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => return Ok((Vec::new(), None)),
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => return Ok((Vec::new(), None)),
    };

    let mut writer = FramedWrite::new(stdin, LinesCodec::new());
    let mut reader = FramedRead::new(stdout, LinesCodec::new());

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                "mcpCapabilities": {"http": false, "sse": false},
                "loadSession": false
            }
        }
    });
    if writer.send(init.to_string()).await.is_err() {
        return Ok((Vec::new(), None));
    }
    // capture initialize response for agentInfo
    let mut agent_name: Option<String> = None;
    if let Some(Ok(line)) = reader.next().await {
        if let Ok(val) = serde_json::from_str::<Value>(&line) {
            if let Some(result) = val.get("result") {
                if let Some(info) = result.get("agentInfo").or_else(|| result.get("agent_info")) {
                    agent_name =
                        info.get("name").and_then(|v| v.as_str()).map(|s| s.to_string()).or_else(
                            || info.get("title").and_then(|v| v.as_str()).map(|s| s.to_string()),
                        );
                }
            }
        }
    }

    let cwd = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("/"))
        .to_string_lossy()
        .to_string();

    let new_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": {
            "cwd": cwd,
            "mcpServers": []
        }
    });

    if writer.send(new_req.to_string()).await.is_err() {
        return Ok((Vec::new(), agent_name));
    }

    let mut models: Vec<ModelInfo> = Vec::new();

    if let Some(Ok(line)) = reader.next().await {
        if let Ok(val) = serde_json::from_str::<Value>(&line) {
            if let Some(result) = val.get("result") {
                if let Some(models_block) = result.get("models") {
                    if let Some(arr) =
                        models_block.get("availableModels").and_then(|v| v.as_array())
                    {
                        for m in arr {
                            if let Some(model_id) = m.get("modelId").and_then(|v| v.as_str()) {
                                let name = m
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(model_id)
                                    .to_string();
                                let description = m
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                                models.push(ModelInfo {
                                    model_id: model_id.to_string(),
                                    name,
                                    description,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    let _ = child.kill().await;
    let _ = child.wait().await;

    debug!(count = models.len(), prefix = %descriptor.prefix, agent = ?agent_name, "probed models from agent");
    Ok((models, agent_name))
}

async fn run_prefixed_proxy(
    stream: tokio::net::UnixStream,
    agents: Arc<Vec<AgentDescriptor>>,
    default_agent: AgentDescriptor,
) -> Result<()> {
    let (client_read, client_write) = stream.into_split();
    let mut client_reader = FramedRead::new(client_read, LinesCodec::new());
    let mut client_writer = FramedWrite::new(client_write, LinesCodec::new());

    // --- Handshake: initialize ---
    let init_msg: Value = loop {
        let Some(line) = client_reader.next().await.transpose()? else {
            return Ok(());
        };
        match serde_json::from_str::<Value>(&line) {
            Ok(val) => {
                if val.get("method").and_then(|m| m.as_str()) == Some("initialize") {
                    break val;
                }
                send_invalid_request(
                    &mut client_writer,
                    val.get("id").cloned(),
                    "expected initialize method",
                )
                .await?;
            }
            Err(err) => {
                send_parse_error(&mut client_writer, None, &err.to_string()).await?;
            }
        }
    };
    let init_id = init_msg.get("id").cloned().unwrap_or(json!(null));
    let init_params = init_msg.get("params").cloned().unwrap_or(json!({}));
    let protocol_version = init_params.get("protocolVersion").and_then(|v| v.as_u64()).unwrap_or(1);

    // Respond immediately so clients can proceed while we choose an upstream agent.
    let init_resp = json!({
        "jsonrpc": "2.0",
        "id": init_id,
        "result": {
            "protocolVersion": protocol_version,
            "agentCapabilities": {
                "loadSession": false,
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                "mcpCapabilities": {"http": false, "sse": false}
            },
            "authMethods": []
        }
    });
    client_writer.send(init_resp.to_string()).await?;

    // Await session/new to determine target agent
    // --- Handshake: session/new ---
    let mut session_msg: Value = loop {
        let Some(line) = client_reader.next().await.transpose()? else {
            return Ok(());
        };
        match serde_json::from_str::<Value>(&line) {
            Ok(val) => {
                if val.get("method").and_then(|m| m.as_str()) == Some("session/new") {
                    break val;
                }
                send_invalid_request(
                    &mut client_writer,
                    val.get("id").cloned(),
                    "expected session/new method",
                )
                .await?;
            }
            Err(err) => {
                send_parse_error(&mut client_writer, None, &err.to_string()).await?;
            }
        }
    };
    let session_id = session_msg.get("id").cloned().unwrap_or(json!(null));
    let session_params_readonly = session_msg.get("params").and_then(|v| v.as_object());

    let chosen_agent = choose_agent(session_params_readonly, &agents, &default_agent);
    let prefix = chosen_agent.prefix.clone();
    debug!(prefix = %prefix, "routing session to agent");

    // Strip prefix from modelId before forwarding
    if let Some(params_obj) = session_msg.get_mut("params").and_then(|v| v.as_object_mut()) {
        if let Some(model_val) =
            params_obj.get_mut("modelId").and_then(|v| v.as_str()).map(|s| s.to_string())
        {
            if let Some(stripped) = model_val.strip_prefix(&format!("{}/", prefix)) {
                params_obj.insert("modelId".to_string(), json!(stripped));
            }
        }
    }

    // Spawn upstream agent
    let mut upstream = spawn_agent_process(chosen_agent)?;

    // Send initialize downstream (internal id)
    let mut upstream_writer = FramedWrite::new(
        upstream.stdin.take().context("agent stdin")?,
        LinesCodec::new(),
    );
    let mut upstream_reader = FramedRead::new(
        upstream.stdout.take().context("agent stdout")?,
        LinesCodec::new(),
    );

    let upstream_init = json!({
        "jsonrpc": "2.0",
        "id": 99999,
        "method": "initialize",
        "params": init_params,
    });
    upstream_writer
        .send(upstream_init.to_string())
        .await
        .context("send upstream initialize")?;
    let _ = upstream_reader.next().await; // ignore init response

    // Forward session/new to upstream
    upstream_writer
        .send(session_msg.to_string())
        .await
        .context("forward session/new to upstream")?;

    // Wait for upstream response matching the session/new id
    while let Some(line) = upstream_reader.next().await {
        let line = line?;
        let mut val: Value = serde_json::from_str(&line).context("parse upstream response")?;

        if val.get("id") == Some(&session_id) {
            if let Some(result) = val.get_mut("result") {
                rewrite_models_with_prefix(result, &prefix, &agents);
            }
            client_writer.send(val.to_string()).await?;
            break;
        } else {
            // Forward any notifications before the session response
            client_writer.send(line).await?;
        }
    }

    // Bridge remaining messages verbatim
    let client_to_upstream = async {
        let mut upstream_writer = upstream_writer;
        let mut reader = client_reader;
        while let Some(line) = reader.next().await {
            let line = line?;
            upstream_writer.send(line).await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let upstream_to_client = async {
        let mut writer = client_writer;
        let mut reader = upstream_reader;
        while let Some(line) = reader.next().await {
            let line = line?;
            writer.send(line).await?;
        }
        Result::<(), anyhow::Error>::Ok(())
    };

    let _ = try_join(client_to_upstream, upstream_to_client).await;
    let _ = upstream.kill().await;
    let _ = upstream.wait().await;
    Ok(())
}

fn spawn_agent_process(agent: &AgentDescriptor) -> Result<tokio::process::Child> {
    let mut child = Command::new(&agent.cmd.binary);
    child
        .args(&agent.cmd.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .envs(std::env::vars())
        .kill_on_drop(true);
    child
        .spawn()
        .with_context(|| format!("spawn agent '{}'", agent.cmd.to_command_string()))
}

fn choose_agent<'a>(
    params: Option<&serde_json::Map<String, Value>>,
    agents: &'a [AgentDescriptor],
    default_agent: &'a AgentDescriptor,
) -> &'a AgentDescriptor {
    if let Some(map) = params {
        if let Some(model) =
            map.get("modelId").and_then(|v| v.as_str()).and_then(|s| s.split_once('/'))
        {
            let (prefix, _) = model;
            if let Some(agent) = agents.iter().find(|a| a.prefix == prefix) {
                return agent;
            }
        }
    }
    default_agent
}

fn rewrite_models_with_prefix(result: &mut Value, chosen_prefix: &str, agents: &[AgentDescriptor]) {
    let mut aggregated: Vec<Value> = Vec::new();
    let mut seen = HashSet::new();
    for agent in agents {
        for model in &agent.models {
            let prefixed = model.prefixed(&agent.prefix);
            if seen.insert(prefixed.model_id.clone()) {
                aggregated.push(json!({
                    "modelId": prefixed.model_id,
                    "name": prefixed.name,
                    "description": prefixed.description,
                }));
            }
        }
    }

    if aggregated.is_empty() {
        if let Some(models) = result.get_mut("models") {
            if let Some(arr) = models.get_mut("availableModels").and_then(|v| v.as_array_mut()) {
                for entry in arr.iter_mut() {
                    if let Some(mid) =
                        entry.get_mut("modelId").and_then(|v| v.as_str()).map(|s| s.to_string())
                    {
                        *entry.get_mut("modelId").unwrap() =
                            json!(format!("{}/{}", chosen_prefix, mid));
                    }
                }
            }
            if let Some(current) = models.get_mut("currentModelId") {
                if let Some(cur_str) = current.as_str() {
                    *current = json!(format!("{}/{}", chosen_prefix, cur_str));
                }
            }
        }
        return;
    }

    let current_prefixed = result
        .get("models")
        .and_then(|m| m.get("currentModelId"))
        .and_then(|v| v.as_str())
        .map(|id| format!("{}/{}", chosen_prefix, id))
        .unwrap_or_else(|| {
            aggregated
                .first()
                .and_then(|v| v.get("modelId"))
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_string()
        });

    result["models"] = json!({
        "availableModels": aggregated,
        "currentModelId": current_prefixed,
    });
}

async fn send_parse_error(
    client_writer: &mut FramedWrite<tokio::net::unix::OwnedWriteHalf, LinesCodec>,
    id: Option<Value>,
    message: &str,
) -> Result<()> {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(json!(null)),
        "error": {
            "code": -32700,
            "message": format!("parse error: {message}"),
        }
    });
    client_writer.send(err.to_string()).await?;
    Ok(())
}

async fn send_invalid_request(
    client_writer: &mut FramedWrite<tokio::net::unix::OwnedWriteHalf, LinesCodec>,
    id: Option<Value>,
    message: &str,
) -> Result<()> {
    let err = json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(json!(null)),
        "error": {
            "code": -32600,
            "message": message,
        }
    });
    client_writer.send(err.to_string()).await?;
    Ok(())
}
