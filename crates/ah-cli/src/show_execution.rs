// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_core::task_manager_ipc::connect as ipc_connect;
use ah_core::task_manager_wire::TaskManagerMessage;
use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::signal;
use tracing::debug;

/// Attach to a running recorder session socket and stream output.
#[derive(Parser, Debug, Clone)]
pub struct ShowExecArgs {
    /// Original command (for display only)
    #[arg(value_name = "CMD")]
    pub command: String,

    /// Legacy no-op flag kept for compatibility with older helper strings
    #[arg(long, default_value_t = false, hide = true)]
    pub follow: bool,

    /// Execution id (telemetry only)
    #[arg(long, value_name = "ID")]
    pub id: Option<String>,

    /// Session id (telemetry only)
    #[arg(long, value_name = "SESSION")]
    pub session: Option<String>,

    /// Path to the session socket (Unix domain)
    #[arg(long, value_name = "PATH")]
    pub session_socket: Option<PathBuf>,
}

impl ShowExecArgs {
    pub async fn run(self) -> Result<()> {
        let socket_path = if let Some(p) = self.session_socket {
            p
        } else {
            let env = std::env::var("AH_CMDTRACE_SESSION_SOCKET")
                .context("session socket not provided and AH_CMDTRACE_SESSION_SOCKET missing")?;
            PathBuf::from(env)
        };

        let stream = ipc_connect(&socket_path)
            .await
            .with_context(|| format!("Failed to connect to {}", socket_path.display()))?;

        // Spawn reader to print PTY output
        let (mut reader, mut writer) = tokio::io::split(stream);

        let mut stdout = tokio::io::stdout();
        let mut reader_task = tokio::spawn(async move {
            loop {
                match TaskManagerMessage::read_from(&mut reader).await {
                    Ok(TaskManagerMessage::PtyData(data)) => {
                        let _ = stdout.write_all(&data).await;
                        let _ = stdout.flush().await;
                    }
                    Ok(TaskManagerMessage::PtyResize((c, r))) => {
                        debug!(cols = c, rows = r, "session socket resize");
                    }
                    Ok(TaskManagerMessage::CommandChunk(chunk)) => {
                        let _ = stdout.write_all(&chunk.data).await;
                        let _ = stdout.flush().await;
                    }
                    Ok(TaskManagerMessage::PtyExit(code)) => {
                        debug!(exit_code = code, "Received PtyExit from recorder");
                        break;
                    }
                    Ok(TaskManagerMessage::ExitStatus(_)) => {
                        break;
                    }
                    Ok(TaskManagerMessage::Signal(_)) => {
                        // Signals are control plane only; ignore on follower
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });

        // Forward stdin to InjectInput
        let mut stdin = tokio::io::stdin();
        let writer_task = tokio::spawn(async move {
            let mut buf = [0u8; 1024];
            loop {
                let n = match stdin.read(&mut buf).await {
                    Ok(0) => return,
                    Ok(n) => n,
                    Err(_) => return,
                };
                let msg = TaskManagerMessage::InjectInput(buf[..n].to_vec());
                if msg.write_to(&mut writer).await.is_err() {
                    break;
                }
            }
        });

        // Exit when socket closes or on SIGINT/SIGTERM
        tokio::select! {
            _ = signal::ctrl_c() => {},
            _ = &mut reader_task => {},
        }

        writer_task.abort();
        reader_task.abort();
        Ok(())
    }
}
