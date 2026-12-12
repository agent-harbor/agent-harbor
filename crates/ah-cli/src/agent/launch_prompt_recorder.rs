// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent start`'s side of the launch prompt the recorder types
//! (`specs/Configuration.md` § "The launch prompt of an `assembly` launch"):
//! the hand-over before the agent starts, and the report that the agent is
//! starting, which starts the prompt's hold.

use std::path::PathBuf;

/// How long `ah agent start` waits for its recorder to take the launch
/// prompt. The recorder answers from its event loop at once.
pub(crate) const LAUNCH_PROMPT_HANDOFF_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

/// Hand `prompt` to the recorder that owns this launch's terminal (the
/// `ah agent record` whose IPC socket this process inherited), to type into
/// the agent as a user message of its own after its first turn
/// (`specs/Configuration.md` § "The launch prompt of an `assembly` launch").
/// Sent before the agent starts.
///
/// `token` is the one the recorder handed the launch it records
/// ([`ah_recorder::ipc::LAUNCH_PROMPT_TOKEN_ENV`]). A process that inherited
/// only the recorder's socket (a launch the agent of an enclosing session
/// makes of its own) has none, and is not the launch that recorder records.
///
/// Returns whether the recorder took it. Without a recorder of this launch
/// (`--no-record`), or when it refuses or does not answer, the launch keeps
/// the prompt in the agent's first turn.
pub(crate) async fn hand_launch_prompt_to_recorder(
    prompt: &str,
    recorder_socket: Option<PathBuf>,
    token: Option<&str>,
) -> bool {
    let (Some(socket), Some(token)) = (recorder_socket, token) else {
        tracing::info!(
            component = "ah-cli",
            operation = "launch_prompt",
            "no recorder owns the agent's terminal for this launch (no recorder socket, or no \
             token from it), so the launch prompt stays in the agent's first turn, behind the \
             session preamble"
        );
        return false;
    };
    let client = ah_recorder::ipc::IpcClient::new(socket.clone());
    let refused = match tokio::time::timeout(
        LAUNCH_PROMPT_HANDOFF_TIMEOUT,
        client.notify_launch_prompt(token, prompt),
    )
    .await
    {
        Ok(Ok(response)) if response.is_success() => {
            tracing::info!(
                component = "ah-cli",
                operation = "launch_prompt",
                "the recorder holds the launch prompt; the agent's first turn carries the \
                 session preamble alone"
            );
            return true;
        }
        Ok(Ok(response)) => format!(
            "the recorder refused it: {}",
            response.error_message().unwrap_or_default()
        ),
        Ok(Err(error)) => format!("could not reach the recorder: {error}"),
        Err(_) => format!(
            "the recorder did not answer within {:?}",
            LAUNCH_PROMPT_HANDOFF_TIMEOUT
        ),
    };
    tracing::warn!(
        component = "ah-cli",
        operation = "launch_prompt",
        socket = %socket.display(),
        reason = %refused,
        "the launch prompt stays in the agent's first turn, behind the session preamble"
    );
    false
}

/// Tell the recorder that holds the launch prompt (`recorder`: its socket
/// and the token it handed this launch, [`super::start::AgentStartArgs::launch_prompt_recorder`])
/// that the agent is starting now, so the prompt's two-minute hold starts
/// here rather than at the hand-over (`specs/Configuration.md` § "The launch
/// prompt of an `assembly` launch"). Nothing to do without one. A report the
/// recorder does not take is logged: the recorder then starts the hold at
/// the agent's first turn boundary.
pub(crate) async fn report_agent_start_to_recorder(recorder: Option<&(PathBuf, String)>) {
    let Some((socket, token)) = recorder else {
        return;
    };
    let client = ah_recorder::ipc::IpcClient::new(socket.clone());
    let failure = match tokio::time::timeout(
        LAUNCH_PROMPT_HANDOFF_TIMEOUT,
        client.notify_launch_prompt_agent_started(token),
    )
    .await
    {
        Ok(Ok(response)) if response.is_success() => return,
        Ok(Ok(response)) => format!(
            "the recorder refused it: {}",
            response.error_message().unwrap_or_default()
        ),
        Ok(Err(error)) => format!("could not reach the recorder: {error}"),
        Err(_) => format!(
            "the recorder did not answer within {:?}",
            LAUNCH_PROMPT_HANDOFF_TIMEOUT
        ),
    };
    tracing::warn!(
        component = "ah-cli",
        operation = "launch_prompt",
        socket = %socket.display(),
        reason = %failure,
        "could not tell the recorder the agent is starting; it starts the launch prompt's hold \
         at the agent's first turn boundary"
    );
}
