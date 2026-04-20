// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::AcpLaunchCommand;
use anyhow::Result;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::process::Command;
use tokio::time::{Duration, timeout};
use tokio_util::codec::{FramedRead, FramedWrite, LinesCodec};
use tracing::warn;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub model_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub async fn probe_agent_models(
    cmd: &AcpLaunchCommand,
    prefix: &str,
) -> Result<(Vec<ModelInfo>, Option<String>)> {
    // Master timeout to ensure the entire probe operation completes in a bounded time.
    // This is a safety net in case any internal operation hangs unexpectedly.
    const MASTER_TIMEOUT: Duration = Duration::from_secs(45);

    match timeout(MASTER_TIMEOUT, probe_agent_models_inner(cmd, prefix)).await {
        Ok(result) => result,
        Err(_) => {
            warn!(
                %prefix,
                "probe_agent_models timed out after {:?}",
                MASTER_TIMEOUT
            );
            Ok((Vec::new(), None))
        }
    }
}

/// Inner implementation of probe_agent_models with individual operation timeouts.
async fn probe_agent_models_inner(
    cmd: &AcpLaunchCommand,
    prefix: &str,
) -> Result<(Vec<ModelInfo>, Option<String>)> {
    const INIT_TIMEOUT: Duration = Duration::from_secs(10);
    const SESSION_TIMEOUT: Duration = Duration::from_secs(20);

    let mut child = Command::new(&cmd.binary);
    child
        .args(&cmd.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .envs(std::env::vars());

    let mut child = match child.spawn() {
        Ok(c) => c,
        Err(err) => {
            warn!(?err, %prefix, "failed to spawn agent during model probe");
            return Ok((Vec::new(), None));
        }
    };
    tracing::info!(%prefix, "ACP agent spawned successfully, starting handshake");

    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            shutdown_probe_child(&mut child).await;
            return Ok((Vec::new(), None));
        }
    };
    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            shutdown_probe_child(&mut child).await;
            return Ok((Vec::new(), None));
        }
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
        tracing::warn!(%prefix, "failed to write initialize request to agent");
        shutdown_probe_child(&mut child).await;
        return Ok((Vec::new(), None));
    }
    tracing::debug!(%prefix, "sent initialize request");

    // capture initialize response for agentInfo
    let mut agent_name: Option<String> = None;
    match timeout(INIT_TIMEOUT, reader.next()).await {
        Ok(Some(Ok(line))) => {
            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                if let Some(result) = val.get("result") {
                    if let Some(info) = result.get("agentInfo").or_else(|| result.get("agent_info"))
                    {
                        agent_name = info
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string())
                            .or_else(|| {
                                info.get("title").and_then(|v| v.as_str()).map(|s| s.to_string())
                            });
                    }
                }
            }
        }
        Ok(Some(Err(err))) => {
            warn!(?err, %prefix, "failed reading initialize response from agent");
            shutdown_probe_child(&mut child).await;
            return Ok((Vec::new(), None));
        }
        Ok(None) => {
            warn!(%prefix, "agent closed stdout before initialize response");
            shutdown_probe_child(&mut child).await;
            return Ok((Vec::new(), None));
        }
        Err(_) => {
            warn!(%prefix, "timed out waiting for initialize response");
            shutdown_probe_child(&mut child).await;
            return Ok((Vec::new(), None));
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
        tracing::warn!(%prefix, "failed to write session/new request to agent");
        shutdown_probe_child(&mut child).await;
        return Ok((Vec::new(), agent_name));
    }
    tracing::debug!(%prefix, "sent session/new request");

    let models = match timeout(SESSION_TIMEOUT, async {
        let mut models: Vec<ModelInfo> = Vec::new();

        // Consume messages until we get the response to id: 2
        while let Some(line_result) = reader.next().await {
            let line = match line_result {
                Ok(line) => line,
                Err(err) => {
                    warn!(?err, %prefix, "failed reading session/new response from agent");
                    break;
                }
            };

            if let Ok(val) = serde_json::from_str::<Value>(&line) {
                // Check if this is the response to our request
                if val.get("id") == Some(&json!(2)) {
                    if let Some(result) = val.get("result") {
                        if let Some(models_block) = result.get("models") {
                            if let Some(arr) =
                                models_block.get("availableModels").and_then(|v| v.as_array())
                            {
                                for m in arr {
                                    if let Some(model_id) =
                                        m.get("modelId").and_then(|v| v.as_str())
                                    {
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
                            } else {
                                tracing::warn!(
                                    %prefix,
                                    ?models_block,
                                    "models.availableModels missing or not array"
                                );
                            }
                        } else {
                            tracing::warn!(%prefix, "models field missing in session/new result");
                        }
                    } else {
                        tracing::warn!(%prefix, ?val, "result field missing in session/new response");
                    }
                    break; // Found our response
                }
                // Ignore other messages (notifications, etc.)
            }
        }

        models
    })
    .await
    {
        Ok(models) => models,
        Err(_) => {
            warn!(%prefix, "timed out waiting for session/new response");
            Vec::new()
        }
    };

    shutdown_probe_child(&mut child).await;

    tracing::info!(count = models.len(), %prefix, agent = ?agent_name, "probed models from agent");
    Ok((models, agent_name))
}

/// Ensure the probe child process is terminated before returning.
/// Uses a timeout to prevent hanging if the process doesn't respond to SIGKILL.
async fn shutdown_probe_child(child: &mut tokio::process::Child) {
    const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

    let _ = child.kill().await;

    // Wait with timeout to prevent hanging on zombie processes or slow cleanup
    if timeout(SHUTDOWN_TIMEOUT, child.wait()).await.is_err() {
        tracing::warn!("Timed out waiting for probe child to exit after kill");
    }
}
