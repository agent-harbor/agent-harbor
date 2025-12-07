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
use futures_util::future::try_join;
use std::{os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc};
use tokio::{
    io::{self, AsyncWriteExt},
    net::UnixListener,
    process::Command,
    sync::Mutex,
};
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
        debug!(?uds, ?commands, "access-point configured");

        let listener = UnixListener::bind(&uds)
            .with_context(|| format!("bind ACP access point at {}", uds.display()))?;
        let _ = std::fs::set_permissions(&uds, std::fs::Permissions::from_mode(0o600));
        info!("ACP access point listening on {}", uds.display());

        let cmds = Arc::new(commands);
        let idx = Arc::new(Mutex::new(0usize));

        loop {
            let (stream, _) = listener.accept().await?;
            let cmds = cmds.clone();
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

    for cmd in &args.acp_agent_cmd {
        commands.push(
            AcpLaunchCommand::from_command_string(cmd)
                .map_err(|e| anyhow::anyhow!("invalid --acp-agent-cmd: {e}"))?,
        );
    }

    if args.acp_standard_agents {
        if which::which("opencode").is_ok() {
            commands.push(
                AcpLaunchCommand::from_command_string("opencode acp")
                    .expect("static string parses"),
            );
        }
        if which::which("goose").is_ok() {
            commands.push(
                AcpLaunchCommand::from_command_string("goose acp").expect("static string parses"),
            );
        }
    }

    if commands.is_empty() {
        bail!("no ACP agents configured; supply --acp-agent-cmd or enable standard agents");
    }

    Ok(commands)
}

async fn handle_connection(
    stream: tokio::net::UnixStream,
    commands: Arc<Vec<AcpLaunchCommand>>,
    idx: Arc<Mutex<usize>>,
) -> Result<()> {
    let cmd = {
        let mut guard = idx.lock().await;
        let cmd = commands.get(*guard % commands.len()).cloned().unwrap();
        *guard = guard.saturating_add(1);
        cmd
    };

    debug!(?cmd, "spawning ACP agent for client");

    let mut child = Command::new(&cmd.binary);
    child.args(&cmd.args);
    child.stdin(std::process::Stdio::piped());
    child.stdout(std::process::Stdio::piped());
    child.stderr(std::process::Stdio::inherit());
    child.kill_on_drop(true);

    let mut child = child
        .spawn()
        .with_context(|| format!("spawn agent '{}'", cmd.to_command_string()))?;
    debug!(pid = ?child.id(), "agent process spawned");
    let mut child_in = child.stdin.take().context("agent stdin unavailable")?;
    let mut child_out = child.stdout.take().context("agent stdout unavailable")?;

    let (mut server_read, mut server_write) = stream.into_split();

    let up = tokio::spawn(async move {
        io::copy(&mut child_out, &mut server_write).await?;
        server_write.shutdown().await.ok();
        Ok::<_, io::Error>(())
    });
    let down = tokio::spawn(async move {
        io::copy(&mut server_read, &mut child_in).await?;
        child_in.shutdown().await.ok();
        Ok::<_, io::Error>(())
    });

    let _ = try_join(up, down).await;
    let status = child.kill().await.ok();
    let waited = child.wait().await.ok();
    debug!(?status, ?waited, "agent process terminated");
    Ok(())
}
