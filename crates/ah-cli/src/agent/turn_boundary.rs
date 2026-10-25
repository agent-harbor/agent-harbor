// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent turn-boundary started|ended` — the hook command Agent Harbor
//! installs into an agent's own hook system so the recorder that owns its
//! terminal learns where its turns begin and end (Agent Notification Channel
//! M6, TUI injection; `specs/Agent-Notification-Channel.md` § "TUI
//! injection"; `ah_agents::notification_capability::tui`).
//!
//! It sends the recorder's IPC socket an `Activity` — the same message Claude
//! Code's `Stop` / `UserPromptSubmit` hooks send through `ah agent fs snapshot
//! --activity` — and nothing else. The socket comes from the environment the
//! recorder exports (`AH_RECORDER_IPC_SOCKET`, or Gemini CLI's
//! `GEMINI_CLI_AH_RECORDER_IPC_SOCKET`), so the installed command names no
//! session and the managed home every session shares stays
//! session-independent.
//!
//! A hook runs inside the agent's turn loop, and several agents treat a hook's
//! output or exit status as a decision (Goose and Copilot continue the turn on
//! exit 2, Qwen adds `UserPromptSubmit` output to the model's context, Gemini
//! CLI turns plain text into a system message). So it always exits 0, prints
//! nothing unless asked for an acknowledgement (`--ack json` prints `{}`, for
//! AntiGravity, whose hooks must answer JSON), reads and discards the hook
//! payload on stdin, and never waits on the recorder longer than
//! [`RECORDER_DEADLINE`].

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, ValueEnum};

/// How long the hook waits for the recorder's answer.
pub const RECORDER_DEADLINE: Duration = Duration::from_secs(3);

/// The edge of the turn the hook reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TurnBoundaryEdge {
    /// The agent started working on a prompt.
    Started,
    /// The agent's turn ended; it waits for input.
    Ended,
}

/// What the hook prints on success.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TurnBoundaryAck {
    /// Print `{}`.
    Json,
}

/// Arguments for `ah agent turn-boundary`.
#[derive(Args, Clone, Debug)]
pub struct AgentTurnBoundaryArgs {
    /// Which edge of the agent's turn this hook reports.
    #[arg(value_enum)]
    pub edge: TurnBoundaryEdge,

    /// Print an acknowledgement the agent's hook runner requires.
    #[arg(long, value_enum)]
    pub ack: Option<TurnBoundaryAck>,
}

/// The recorder's IPC socket as `variable` (the environment) names it.
pub fn recorder_socket(variable: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    [
        "AH_RECORDER_IPC_SOCKET",
        ah_agents::notification_capability::GEMINI_RECORDER_SOCKET_ENV,
    ]
    .into_iter()
    .find_map(|name| variable(name).map(|value| value.trim().to_string()))
    .filter(|value| !value.is_empty())
    .map(PathBuf::from)
}

impl AgentTurnBoundaryArgs {
    /// Report the edge and exit 0, whatever happens.
    pub async fn run(self) -> anyhow::Result<()> {
        drain_stdin();
        if let Some(socket) = recorder_socket(|name| std::env::var(name).ok()) {
            let awaiting_input = self.edge == TurnBoundaryEdge::Ended;
            let client = ah_recorder::ipc::IpcClient::new(socket.clone());
            match tokio::time::timeout(RECORDER_DEADLINE, client.notify_activity(awaiting_input))
                .await
            {
                Ok(Ok(response)) if response.is_success() => {}
                Ok(Ok(response)) => tracing::debug!(
                    component = "ah-cli",
                    operation = "tui_inject",
                    socket = %socket.display(),
                    "the recorder refused the turn boundary: {}",
                    response.error_message().unwrap_or_default()
                ),
                Ok(Err(error)) => tracing::debug!(
                    component = "ah-cli",
                    operation = "tui_inject",
                    socket = %socket.display(),
                    "could not report the turn boundary to the recorder: {error}"
                ),
                Err(_) => tracing::debug!(
                    component = "ah-cli",
                    operation = "tui_inject",
                    socket = %socket.display(),
                    "the recorder did not answer the turn boundary in time"
                ),
            }
        } else {
            tracing::debug!(
                component = "ah-cli",
                operation = "tui_inject",
                "no recorder socket in the hook's environment; the turn boundary is not reported"
            );
        }
        if self.ack == Some(TurnBoundaryAck::Json) {
            // The acknowledgement is the hook's protocol output, not a log
            // line; a failed write only makes the agent log a hook error.
            use std::io::Write as _;
            let mut stdout = std::io::stdout().lock();
            if let Err(error) = writeln!(stdout, "{{}}").and_then(|()| stdout.flush()) {
                tracing::debug!(
                    component = "ah-cli",
                    operation = "tui_inject",
                    "could not write the hook acknowledgement: {error}"
                );
            }
        }
        Ok(())
    }
}

/// Read and discard the hook payload, so an agent that writes it before
/// reading the hook's output never blocks on a full pipe. A terminal is not a
/// payload and is left alone.
fn drain_stdin() {
    use std::io::IsTerminal as _;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return;
    }
    // A hook payload is small; a stdin that never ends (an agent that keeps
    // it open) must not hold the hook, so the read runs on its own thread and
    // is abandoned after the deadline.
    let reader = std::thread::spawn(move || {
        let mut sink = Vec::new();
        let _ = stdin.lock().take(1 << 20).read_to_end(&mut sink);
    });
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while !reader.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn the_socket_comes_from_the_recorders_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| value.to_string())
            }
        };
        assert_eq!(
            recorder_socket(env(&[("AH_RECORDER_IPC_SOCKET", "/run/a.sock")])),
            Some(PathBuf::from("/run/a.sock"))
        );
        assert_eq!(
            recorder_socket(env(&[("GEMINI_CLI_AH_RECORDER_IPC_SOCKET", "/run/g.sock")])),
            Some(PathBuf::from("/run/g.sock")),
            "Gemini CLI's sanitized hook environment"
        );
        assert_eq!(
            recorder_socket(env(&[("AH_RECORDER_IPC_SOCKET", " ")])),
            None
        );
        assert_eq!(recorder_socket(env(&[])), None);
    }
}
