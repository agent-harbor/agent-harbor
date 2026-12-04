// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Forking an Antigravity (`agy`) conversation through the language server
//! its ACP server runs in process.
//!
//! `agy acp` (1.5.5) serves no ACP `session/fork`, but the language server it
//! starts answers the `exa.language_server_pb.LanguageServerService`
//! Connect-JSON RPC on a local HTTP port, including `ForkConversation`. The
//! fork is then opened over ACP with `session/load` and prompted as any
//! session. This is option D of `specs/Manager-Agent.md` (How a Manager
//! Session Is Made: Candidates Under Evaluation), measured by the Manager
//! fork tests; it is not offered by [`super::select_fork_mechanism`].
//!
//! The RPC is private and undocumented, and changes with agy releases
//! (`specs/Antigravity-Launcher.md`, Fragility & version pinning), so every
//! use of it is in this module.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The log line naming the language server's HTTP port.
const PORT_LINE: &str = "Language server listening on random port at ";

/// The stable name of this mechanism in the fork matrices.
pub const AGY_FORK_CONVERSATION: &str = "agy_fork_conversation";

/// The language server an `agy acp` process runs.
#[derive(Debug, Clone)]
pub struct AgyLanguageServer {
    base: String,
    client: reqwest::Client,
}

impl AgyLanguageServer {
    /// The server whose HTTP port `agy acp --log-file <log>` wrote into `log`,
    /// waiting up to `wait` for the line to appear.
    pub async fn from_log(log: &Path, wait: Duration) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if let Ok(text) = tokio::fs::read_to_string(log).await {
                if let Some(port) = http_port(&text) {
                    return Ok(Self {
                        base: format!(
                            "http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService"
                        ),
                        client: reqwest::Client::builder()
                            .no_proxy()
                            .timeout(Duration::from_secs(30))
                            .build()?,
                    });
                }
            }
            if tokio::time::Instant::now() >= deadline {
                bail!("no language-server HTTP port in {}", log.display());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// One Connect-JSON call.
    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let response = self
            .client
            .post(format!("{}/{method}", self.base))
            .header("Connect-Protocol-Version", "1")
            .json(&params)
            .send()
            .await
            .with_context(|| format!("agy language server {method}"))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("agy language server {method}: HTTP {status}: {body}");
        }
        Ok(body)
    }

    /// Fork `conversation` at its latest step, in the workspace `work`;
    /// returns the new conversation's ID, which `session/load` opens over ACP.
    pub async fn fork_conversation(&self, conversation: &str, work: &Path) -> Result<String> {
        let trajectory =
            self.call("GetCascadeTrajectory", json!({"cascadeId": conversation})).await?;
        let steps = trajectory
            .pointer("/trajectory/steps")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if steps == 0 {
            bail!("agy conversation {conversation} has no steps to fork at");
        }
        let work_uri = url::Url::from_directory_path(work)
            .map_err(|()| anyhow::anyhow!("{} is not an absolute directory", work.display()))?;
        let forked = self
            .call(
                "ForkConversation",
                json!({
                    "sourceCascadeId": conversation,
                    "forkAtStepIndex": steps - 1,
                    "targetForkWorkspace": "FORK_TARGET_CURRENT_WORKSPACE",
                    "sourceWorkspaceUris": [work_uri.as_str().trim_end_matches('/')],
                }),
            )
            .await?;
        forked
            .get("newCascadeId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .context("ForkConversation returned no newCascadeId")
    }

    /// Delete `conversation` (a fork once its turn has been read), so a
    /// long-lived agy does not keep every fork it made.
    pub async fn delete_conversation(&self, conversation: &str) -> Result<()> {
        self.call(
            "DeleteCascadeTrajectory",
            json!({"cascadeId": conversation}),
        )
        .await?;
        Ok(())
    }
}

/// The HTTP port in an agy log, from the line that names it (the HTTPS gRPC
/// port's line is skipped).
fn http_port(log: &str) -> Option<u16> {
    log.lines().find_map(|line| {
        let rest = &line[line.find(PORT_LINE)? + PORT_LINE.len()..];
        let (port, kind) = rest.split_once(' ')?;
        (kind.trim_end() == "for HTTP").then(|| port.parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_http_port_is_read_and_the_grpc_port_skipped() {
        let log = "I1113 server.go:1107] Language server listening on random port at 34833 for HTTPS (gRPC)\n\
                   I1113 server.go:1115] Language server listening on random port at 41849 for HTTP\n";
        assert_eq!(http_port(log), Some(41849));
        assert_eq!(http_port("nothing here"), None);
    }
}
