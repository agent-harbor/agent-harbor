// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An ACP client's turn-control link to the task manager
//! (`TaskManagerMessage::RegisterTurnControl`; `specs/REST-Service/API.md`
//! § Interrupt the Current Turn and § Answer a held question).
//!
//! The daemon sends `InterruptTurn` on it when someone interrupts the
//! session's turn, and `DeliverQuestionAnswer` when someone answers the
//! permission request the session holds. Every ACP client a launch runs opens
//! it: `ah tui acp-client` and the launcher that drives the agent itself when
//! it forwards to a task manager (`ah agent start`). While it is open, the
//! session holds the agent's permission requests
//! ([`crate::AcpAgentSession::set_hold_permission_requests`]) instead of
//! approving them.

use std::path::Path;
use std::time::Duration;

use ah_core::task_manager_ipc::{BoxedIpcStream, connect_trusted};
use ah_core::task_manager_wire::TaskManagerMessage;
use anyhow::Context as _;

/// How long connecting and registering may take.
const LINK_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// What the turn-control link brings the client's dispatch loop.
#[derive(Debug, PartialEq, Eq)]
pub enum TurnControl {
    /// Interrupt the agent's current turn.
    Interrupt,
    /// A person's answer to the permission request the session holds.
    Answer(String),
}

/// How long a task manager has to confirm that it serves the link.
const LINK_ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Open `session_id`'s turn-control link on the task manager's socket. It
/// carries no prompts, so a one-turn launch opens it too.
///
/// The link is open only once the task manager echoes the registration: one
/// that predates the link reads the frame and says nothing, and a session
/// holding its permission requests there would never see them answered. So
/// no echo within [`LINK_ACK_TIMEOUT`] is an error, and the caller approves
/// the agent's permission requests as before.
pub async fn connect(socket_path: &Path, session_id: &str) -> anyhow::Result<BoxedIpcStream> {
    connect_within(socket_path, session_id, LINK_ACK_TIMEOUT).await
}

async fn connect_within(
    socket_path: &Path,
    session_id: &str,
    ack_within: Duration,
) -> anyhow::Result<BoxedIpcStream> {
    let mut stream = tokio::time::timeout(LINK_IO_TIMEOUT, connect_trusted(socket_path))
        .await
        .map_err(|_| anyhow::anyhow!("turn-control socket connect timed out"))?
        .context("connect turn-control socket")?;
    let registration = TaskManagerMessage::RegisterTurnControl(session_id.as_bytes().to_vec());
    tokio::time::timeout(LINK_IO_TIMEOUT, registration.write_to(&mut stream))
        .await
        .map_err(|_| anyhow::anyhow!("turn-control registration write timed out"))?
        .context("write turn-control registration")?;
    match tokio::time::timeout(ack_within, TaskManagerMessage::read_from(&mut stream)).await {
        Ok(Ok(echo)) if echo == registration => Ok(stream),
        Ok(Ok(other)) => {
            let answered: String = format!("{other:?}").chars().take(80).collect();
            Err(anyhow::anyhow!(
                "the task manager does not serve the turn-control link: it answered {answered}"
            ))
        }
        Ok(Err(error)) => Err(anyhow::Error::from(error)
            .context("the task manager does not serve the turn-control link")),
        Err(_) => Err(anyhow::anyhow!(
            "the task manager does not serve the turn-control link: no echo of the \
             registration within {ack_within:?}"
        )),
    }
}

/// Read `stream` until it closes, passing each `InterruptTurn` and each
/// answer to a held permission request (`DeliverQuestionAnswer`) to
/// `controls`. Other frames are not addressed to this link.
pub async fn run_reader(
    mut stream: BoxedIpcStream,
    controls: tokio::sync::mpsc::UnboundedSender<TurnControl>,
) {
    loop {
        let control = match TaskManagerMessage::read_from(&mut stream).await {
            Ok(TaskManagerMessage::InterruptTurn(_)) => TurnControl::Interrupt,
            Ok(TaskManagerMessage::DeliverQuestionAnswer(bytes)) => {
                TurnControl::Answer(String::from_utf8_lossy(&bytes).into_owned())
            }
            Ok(_) => continue,
            Err(_) => return,
        };
        if controls.send(control).is_err() {
            return;
        }
    }
}

/// An [`crate::AcpAgentSession`]'s open turn-control link: the frames it brings,
/// and the task reading them, which ends with the link.
pub struct SessionLink {
    controls: tokio::sync::mpsc::UnboundedReceiver<TurnControl>,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for SessionLink {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// Open `session_id`'s link for a launcher that drives `session` itself. With
/// it open, the session holds the agent's permission requests; without it
/// (no echo, or no task manager) the session approves them as before, and
/// this says so.
pub async fn open(
    session: &crate::AcpAgentSession,
    socket_path: &Path,
    session_id: &str,
) -> Option<SessionLink> {
    match connect(socket_path, session_id).await {
        Ok(stream) => {
            session.set_hold_permission_requests(true);
            let (sender, controls) = tokio::sync::mpsc::unbounded_channel();
            let reader = tokio::spawn(run_reader(stream, sender));
            Some(SessionLink { controls, reader })
        }
        Err(error) => {
            tracing::warn!(
                %session_id,
                error = format!("{error:#}"),
                "turn-control link unavailable: the agent's permission requests are \
                 approved by this client and the turn cannot be interrupted"
            );
            None
        }
    }
}

/// The next frame of `link`. Pending for ever without a link, and once the
/// link has closed (it is then dropped), so it can sit in a `select!`.
pub async fn next(link: &mut Option<SessionLink>) -> TurnControl {
    if let Some(open) = link.as_mut() {
        if let Some(control) = open.controls.recv().await {
            return control;
        }
    }
    *link = None;
    std::future::pending().await
}

/// Pass `control` to `session`: an answer to the permission request it holds,
/// or an interrupt of its turn (`session/cancel`).
pub async fn apply(session: &mut crate::AcpAgentSession, control: TurnControl) {
    match control {
        TurnControl::Answer(answer) => match session.answer_held_permission(&answer).await {
            Ok(true) => tracing::debug!("answered the agent's held permission request"),
            Ok(false) => tracing::warn!(%answer, "no held permission request takes the answer"),
            Err(error) => tracing::warn!(%error, "could not answer the agent's permission request"),
        },
        TurnControl::Interrupt => {
            if let Err(error) = session.cancel_turn().await {
                tracing::warn!(%error, "could not interrupt the agent's turn");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::task_manager_ipc::IpcListener;

    /// A task manager that serves the link echoes its registration, and only
    /// then is the link open. One that reads the registration and does not
    /// answer (a task manager that predates the link, such as the local one,
    /// which ignores the frame) leaves no link: a session holding permission
    /// requests there would never see them answered.
    ///
    /// @tag ah-agents acp
    /// @spec specs/REST-Service/API.md#answer-a-held-question
    #[tokio::test]
    async fn the_link_is_open_only_once_the_task_manager_echoes_its_registration() {
        let dir = tempfile::tempdir().expect("socket directory");

        let serving = dir.path().join("serving.sock");
        let mut listener = IpcListener::bind(&serving).expect("bind");
        let (link, _server) = tokio::join!(
            connect_within(&serving, "held-session", Duration::from_secs(5)),
            async {
                let mut server = listener.accept().await.expect("accept");
                let opener = TaskManagerMessage::read_from(&mut server).await.expect("opener");
                assert_eq!(
                    opener,
                    TaskManagerMessage::RegisterTurnControl(b"held-session".to_vec())
                );
                opener.write_to(&mut server).await.expect("echo the registration");
                server
            }
        );
        if let Err(error) = &link {
            panic!("an echoed registration opens the link: {error:#}");
        }

        let silent = dir.path().join("silent.sock");
        let mut listener = IpcListener::bind(&silent).expect("bind");
        let (link, _server) = tokio::join!(
            connect_within(&silent, "held-session", Duration::from_millis(300)),
            async {
                let mut server = listener.accept().await.expect("accept");
                let _ = TaskManagerMessage::read_from(&mut server).await;
                server
            }
        );
        let Err(error) = link else {
            panic!("negative control: an unanswered registration opened a link");
        };
        assert!(
            format!("{error:#}").contains("does not serve the turn-control link"),
            "{error:#}"
        );
    }
}
