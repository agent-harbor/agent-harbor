// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_core::task_manager_ipc::connect as ipc_connect;
use ah_core::task_manager_wire::TaskManagerMessage;
use anyhow::{Context, Result};
use clap::Parser;
use std::io::IsTerminal;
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
        let _raw_mode = RawModeGuard::enable_if_terminal()?;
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
            let mut pending = Vec::new();
            loop {
                let n = match stdin.read(&mut buf).await {
                    Ok(0) => return,
                    Ok(n) => n,
                    Err(_) => return,
                };
                pending.extend_from_slice(&buf[..n]);
                let input = drain_terminal_auto_responses(&mut pending);
                if !input.is_empty() {
                    let msg = TaskManagerMessage::InjectInput(input);
                    if msg.write_to(&mut writer).await.is_err() {
                        break;
                    }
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

fn drain_terminal_auto_responses(buffer: &mut Vec<u8>) -> Vec<u8> {
    let mut output = Vec::with_capacity(buffer.len());
    let mut index = 0;

    while index < buffer.len() {
        if buffer[index] != 0x1b {
            output.push(buffer[index]);
            index += 1;
            continue;
        }

        let Some(kind) = buffer.get(index + 1).copied() else {
            break;
        };

        if kind == b'[' {
            let Some(end) = find_csi_end(buffer, index + 2) else {
                break;
            };
            let sequence = &buffer[index..=end];
            if is_terminal_report_csi(sequence) {
                index = end + 1;
            } else {
                output.extend_from_slice(sequence);
                index = end + 1;
            }
            continue;
        }

        if kind == b'^' && buffer.get(index + 2) == Some(&b'R') {
            // Ghostty can answer terminal queries with ESC ^ R before a DCS
            // terminal-name report. It is not a user key sequence and, unlike
            // PM/APC string controls, we have observed it without its own ST.
            index += 3;
            continue;
        }

        if matches!(kind, b'P' | b']' | b'^' | b'_') {
            let Some(end) = find_string_control_end(buffer, index + 2) else {
                break;
            };
            // DCS/OSC/PM/APC responses such as Ghostty's terminal-name report
            // are generated by the outer terminal, not typed by the user. Do not
            // inject them into the supervised agent's prompt.
            index = end;
            continue;
        }

        output.push(buffer[index]);
        index += 1;
    }

    buffer.drain(..index);
    output
}

fn find_csi_end(buffer: &[u8], start: usize) -> Option<usize> {
    buffer[start..]
        .iter()
        .position(|byte| (0x40..=0x7e).contains(byte))
        .map(|offset| start + offset)
}

fn find_string_control_end(buffer: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index < buffer.len() {
        if buffer[index] == 0x07 {
            return Some(index + 1);
        }
        if buffer[index] == 0x1b && buffer.get(index + 1) == Some(&b'\\') {
            return Some(index + 2);
        }
        index += 1;
    }
    None
}

fn is_terminal_report_csi(sequence: &[u8]) -> bool {
    if !sequence.starts_with(b"\x1b[") {
        return false;
    }
    let Some(final_byte) = sequence.last().copied() else {
        return false;
    };
    let body = &sequence[2..sequence.len().saturating_sub(1)];

    match final_byte {
        // Primary/secondary device attributes.
        b'c' => body.starts_with(b"?") || body.starts_with(b">"),
        // Kitty keyboard protocol status reports, for example ESC[?7u.
        b'u' => body.starts_with(b"?"),
        // Focus in/out reports emitted when focus tracking is enabled.
        b'I' | b'O' => body.is_empty(),
        // DECRPM mode reports, for example ESC[?2026;2$y.
        b'y' => body.contains(&b'$'),
        // Cursor position reports, for example ESC[12;40R. The recorder answers
        // cursor-position queries inside the supervised PTY, so outer-terminal
        // replies are auto-responses rather than user input.
        b'R' => is_cursor_position_report(sequence),
        // Device status reports, for example ESC[0n.
        b'n' => body.iter().all(|byte| byte.is_ascii_digit() || *byte == b';'),
        _ => false,
    }
}

fn is_cursor_position_report(sequence: &[u8]) -> bool {
    if !sequence.starts_with(b"\x1b[") || sequence.last() != Some(&b'R') {
        return false;
    }
    let body = &sequence[2..sequence.len().saturating_sub(1)];
    body.iter().all(|byte| byte.is_ascii_digit() || *byte == b';')
}

struct RawModeGuard {
    enabled: bool,
}

impl RawModeGuard {
    fn enable_if_terminal() -> Result<Self> {
        if std::io::stdin().is_terminal() {
            crossterm::terminal::enable_raw_mode()
                .context("failed to enable raw terminal mode for session follower")?;
            Ok(Self { enabled: true })
        } else {
            Ok(Self { enabled: false })
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::drain_terminal_auto_responses;

    #[test]
    fn terminal_response_filter_strips_ghostty_reports() {
        let mut buffer =
            b"/login\x1bP>|ghostty 1.3.1\x1b\\\x1b[?62;22;52c\x1b[?2026;2$y\r".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"/login\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_strips_privacy_message_wrapped_report() {
        let mut buffer = b"\x1b^R\x1bP>|ghostty 1.3.1\x1b\\\x1b[?62;22;52c/login\r".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"/login\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_does_not_block_input_after_privacy_report() {
        let mut buffer = b"\x1b^R/login\r".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"/login\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_preserves_user_escape_keys() {
        let mut buffer = b"\x1b[A\x1b[Btyped\r".to_vec();

        assert_eq!(
            drain_terminal_auto_responses(&mut buffer),
            b"\x1b[A\x1b[Btyped\r"
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_keeps_incomplete_report_pending() {
        let mut buffer = b"ok\x1bP>|ghostty".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"ok");
        assert_eq!(buffer, b"\x1bP>|ghostty");

        buffer.extend_from_slice(b" 1.3.1\x1b\\\r");
        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"\r");
        assert!(buffer.is_empty());
    }

    #[test]
    fn terminal_response_filter_strips_cursor_and_status_reports() {
        let mut buffer = b"\x1b[12;40Rhello\x1b[0n".to_vec();

        assert_eq!(drain_terminal_auto_responses(&mut buffer), b"hello");
        assert!(buffer.is_empty());
    }
}
