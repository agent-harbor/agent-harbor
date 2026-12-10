// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The start of the launch prompt's hold: `ah agent start` tells the recorder
//! that holds its launch prompt when it starts the agent
//! (`specs/Configuration.md` § "The launch prompt of an `assembly` launch").
//! The hand-over itself is `super::start::hand_launch_prompt_to_recorder`.

use std::path::PathBuf;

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
        super::start::LAUNCH_PROMPT_HANDOFF_TIMEOUT,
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
            super::start::LAUNCH_PROMPT_HANDOFF_TIMEOUT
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
