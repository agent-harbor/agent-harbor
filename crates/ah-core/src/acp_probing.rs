// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_domain_types::AcpLaunchCommand;
use anyhow::Result;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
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

fn extract_models_from_session_result(result: &Value) -> Vec<ModelInfo> {
    let mut models = Vec::new();
    let mut seen = HashSet::new();

    if let Some(arr) = result
        .get("models")
        .and_then(|models_block| models_block.get("availableModels"))
        .and_then(|v| v.as_array())
    {
        for m in arr {
            let Some(model_id) = m.get("modelId").and_then(|v| v.as_str()) else {
                continue;
            };
            push_model_info(
                &mut models,
                &mut seen,
                model_id,
                m.get("name").and_then(|v| v.as_str()),
                m.get("description").and_then(|v| v.as_str()),
            );
        }
    }

    if models.is_empty() {
        extract_models_from_config_options(result, &mut models, &mut seen);
    }

    models
}

fn extract_models_from_config_options(
    result: &Value,
    models: &mut Vec<ModelInfo>,
    seen: &mut HashSet<String>,
) {
    let Some(options) = result.get("configOptions").and_then(|v| v.as_array()) else {
        return;
    };

    for option in options {
        if option.get("id").and_then(|v| v.as_str()) != Some("model") {
            continue;
        }

        if let Some(arr) = option.get("options").and_then(|v| v.as_array()) {
            for entry in arr {
                let Some(model_id) = entry.get("value").and_then(|v| v.as_str()) else {
                    continue;
                };
                push_model_info(
                    models,
                    seen,
                    model_id,
                    entry.get("name").and_then(|v| v.as_str()),
                    entry.get("description").and_then(|v| v.as_str()),
                );
            }
        }

        if let Some(current) = option.get("currentValue").and_then(|v| v.as_str()) {
            push_model_info(models, seen, current, None, None);
        }
    }
}

fn push_model_info(
    models: &mut Vec<ModelInfo>,
    seen: &mut HashSet<String>,
    model_id: &str,
    name: Option<&str>,
    description: Option<&str>,
) {
    if !seen.insert(model_id.to_string()) {
        return;
    }

    models.push(ModelInfo {
        model_id: model_id.to_string(),
        name: name.unwrap_or(model_id).to_string(),
        description: description.map(str::to_string),
    });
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
    // Run by a server (the access point's model discovery at start-up), the
    // probed agent is the server's child: it gets none of the server's secrets
    // (`crate::server_secrets`) and inherits the rest. (It used to copy the
    // whole environment explicitly, which no scrub could then remove from.)
    crate::server_secrets::scrub_tokio(&mut child);
    child
        .args(&cmd.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);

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
            // The probe serves nothing to the agent. `loadSession`,
            // `promptCapabilities` and `mcpCapabilities` are AGENT
            // capabilities (ACP initialization) and are never sent.
            "clientCapabilities": {}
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
                        models = extract_models_from_session_result(result);
                        if models.is_empty() {
                            tracing::warn!(
                                %prefix,
                                ?result,
                                "session/new result did not include models or model configOptions"
                            );
                        } else {
                            tracing::debug!(
                                %prefix,
                                count = models.len(),
                                "extracted models from session/new result"
                            );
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The access point's model probe starts each ACP agent as a real child:
    /// an agent that reports its environment and exits gets none of the
    /// server's secrets planted here, and a name that is not one.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn a_probed_agent_inherits_no_server_secret() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let report = dir.path().join("env.txt");
        let agent = dir.path().join("reporting-acp-agent");
        std::fs::write(
            &agent,
            format!("#!/bin/sh\nenv > '{}'\nexit 0\n", report.display()),
        )
        .unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        // SAFETY: serialized with the other tests that touch the environment.
        unsafe {
            std::env::set_var("AH_VAULT_PASSPHRASE", "planted-passphrase");
            std::env::set_var("AH_SHIELD_SECRET", "planted-shield");
            std::env::set_var("AH_SESSION_ID", "kept-session");
        }
        let command = AcpLaunchCommand {
            binary: agent.clone(),
            args: Vec::new(),
        };
        let _ = probe_agent_models_inner(&command, "probe").await;
        unsafe {
            std::env::remove_var("AH_VAULT_PASSPHRASE");
            std::env::remove_var("AH_SHIELD_SECRET");
            std::env::remove_var("AH_SESSION_ID");
        }
        let seen = std::fs::read_to_string(&report).expect("the agent ran and reported");
        assert!(
            seen.contains("AH_SESSION_ID=kept-session"),
            "vacuity: {seen}"
        );
        assert!(!seen.contains("planted"), "{seen}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn extracts_models_from_standard_acp_model_state() {
        let result = json!({
            "models": {
                "availableModels": [
                    {
                        "modelId": "provider/fast",
                        "name": "Fast",
                        "description": "Fast model"
                    },
                    {
                        "modelId": "provider/slow"
                    }
                ],
                "currentModelId": "provider/fast"
            }
        });

        let models = extract_models_from_session_result(&result);

        assert_eq!(models.len(), 2);
        assert_eq!(models[0].model_id, "provider/fast");
        assert_eq!(models[0].name, "Fast");
        assert_eq!(models[0].description.as_deref(), Some("Fast model"));
        assert_eq!(models[1].model_id, "provider/slow");
        assert_eq!(models[1].name, "provider/slow");
        assert_eq!(models[1].description, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn extracts_models_from_opencode_config_options() {
        let result = json!({
            "sessionId": "ses_test",
            "configOptions": [
                {
                    "id": "mode",
                    "name": "Session Mode",
                    "options": [
                        {"value": "build", "name": "build"}
                    ]
                },
                {
                    "id": "model",
                    "name": "Model",
                    "currentValue": "test-proxy/test-model",
                    "options": [
                        {
                            "value": "opencode/big-pickle",
                            "name": "OpenCode Zen/Big Pickle"
                        },
                        {
                            "value": "test-proxy/test-model",
                            "name": "Test Proxy/test-model",
                            "description": "Hermetic model"
                        }
                    ]
                }
            ]
        });

        let models = extract_models_from_session_result(&result);

        assert_eq!(
            models.iter().map(|m| m.model_id.as_str()).collect::<Vec<_>>(),
            vec!["opencode/big-pickle", "test-proxy/test-model"]
        );
        assert_eq!(models[0].name, "OpenCode Zen/Big Pickle");
        assert_eq!(models[1].name, "Test Proxy/test-model");
        assert_eq!(models[1].description.as_deref(), Some("Hermetic model"));
    }
}
