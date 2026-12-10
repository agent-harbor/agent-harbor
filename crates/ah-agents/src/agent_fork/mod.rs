// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Short-lived forks of a running agent session.
//!
//! A persistent agent answers a question from a **fork** of itself: the fork
//! inherits the parent's context, answers, returns the answer, and ends, and
//! nothing is written to the parent (`specs/Persistent-Agents.md`, Questions
//! and How a fork is made). A fork is cheap only when its first request
//! reproduces the parent's last request prefix, so the provider's prompt cache
//! is read rather than rewritten
//! (`specs/3rd-Party-Agents/Prompt-Caching.md`).
//!
//! This module chooses **how** to fork each agent and implements each way:
//!
//! | Mechanism                         | Placement   | Module                  |
//! | --------------------------------- | ----------- | ----------------------- |
//! | Claude Code `--resume --fork-session` | process | [`process`]             |
//! | Codex `codex exec fork --ephemeral`   | process | [`process`]             |
//! | Codex app-server `thread/fork`        | in-process | [`codex_app_server`] |
//! | ACP `session/fork` (goose, probed)    | in-process | [`acp_host`]         |
//! | Session-file reconstruction           | reconstruction | `ah_core::SessionForker::fork_session_in_place` |
//!
//! Driving a fork through an agent's terminal UI is not used. A parent whose
//! running agent cannot fork in place falls back by agent
//! ([`fallback_fork_mechanism`]): a codex-acp parent is forked with `codex exec
//! fork`, agents with one session file per session are reconstructed, and any
//! other agent is refused at selection ([`SelectionError::NoForkMechanism`]).
//!
//! What every mechanism guarantees:
//!
//! - **The parent's latest completed turn.** A turn in flight on the parent is
//!   excluded where the mechanism can express it, and refused where it cannot
//!   ([`ForkPointError`]); it is never silently included.
//! - **The parent keeps running.** In-process forks are separate sessions or
//!   threads on the parent's connection, served concurrently.
//! - **The fork ends.** A process fork exits; an in-process fork is released
//!   (`session/close`, `thread/unsubscribe`).
//! - **Its own identity.** Each fork is its own Agent Harbor session linked to
//!   its parent ([`ForkIdentity`], and
//!   `ah_local_db::fork_sessions::short_lived_fork_record`), with its own
//!   proxy session ([`ProxySessionKey`]).
//!
//! [`matrix`] measures, per agent and mechanism, whether the fork reproduces
//! the parent's prefix.

pub mod acp_host;
pub mod agy;
pub mod codex_app_server;
pub mod jsonrpc;
pub mod matrix;
pub mod process;

use std::path::Path;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::broadcast::{self, error::TryRecvError};

pub use acp_host::{AcpForkHost, AcpForkSupport, AcpHostConfig, probe_acp_session_fork};
pub use codex_app_server::{
    CodexAppServerConfig, CodexAppServerHost, ThreadCompaction, ThreadForkOptions, ThreadRelease,
};
pub use process::{ProcessForkKind, ProcessForkOutcome, ProcessForkSpec};

use crate::agent_init::AcpAgentCapabilities;
use ah_core::AgentType;

/// How a fork is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkMechanism {
    /// `claude -p --resume <id> --fork-session`, a separate process.
    ClaudeResumeForkSession,
    /// `codex exec fork --ephemeral <id>`, a separate process. Only an
    /// ephemeral fork can keep the parent's `prompt_cache_key` (Codex 0.155+).
    /// On the pinned 0.154.0 no Codex fork is cache-eligible (this one also
    /// loses the goal tools, so its prefix diverges at `tools`); it is chosen
    /// because it persists nothing and is the only form that can become
    /// eligible (`specs/3rd-Party-Agents/Prompt-Caching.md`, Measured Fork
    /// Matrix).
    CodexExecForkEphemeral,
    /// `codex exec fork <id>` without `--ephemeral`. Measured for the matrix;
    /// never selected: it reproduces the parent's prefix, but on every Codex
    /// version under its own cache key, and it persists a rollout.
    CodexExecFork,
    /// The Codex app-server's `thread/fork`, inside the parent's process.
    CodexAppServerThreadFork {
        /// `ephemeral: true`: the selected form.
        ephemeral: bool,
    },
    /// ACP `session/fork`, inside the parent's agent process.
    AcpSessionFork,
    /// Agent Harbor's session-file reconstruction, in the parent's directory.
    Reconstruction,
}

/// Where a fork runs relative to its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkPlacement {
    /// A separate short-lived process of the agent's CLI.
    Process,
    /// A session or thread inside the parent's running agent process.
    InProcess,
    /// A new process launched over a reconstructed session file.
    Reconstruction,
}

impl ForkMechanism {
    /// The name the matrix and the session ledger record.
    pub fn stable_name(self) -> &'static str {
        match self {
            Self::ClaudeResumeForkSession => "claude_resume_fork_session",
            Self::CodexExecForkEphemeral => "codex_exec_fork_ephemeral",
            Self::CodexExecFork => "codex_exec_fork",
            Self::CodexAppServerThreadFork { ephemeral: true } => {
                "codex_app_server_thread_fork_ephemeral"
            }
            Self::CodexAppServerThreadFork { ephemeral: false } => "codex_app_server_thread_fork",
            Self::AcpSessionFork => "acp_session_fork",
            Self::Reconstruction => "reconstruction",
        }
    }

    /// Where forks made this way run.
    pub fn placement(self) -> ForkPlacement {
        match self {
            Self::ClaudeResumeForkSession | Self::CodexExecForkEphemeral | Self::CodexExecFork => {
                ForkPlacement::Process
            }
            Self::CodexAppServerThreadFork { .. } | Self::AcpSessionFork => {
                ForkPlacement::InProcess
            }
            Self::Reconstruction => ForkPlacement::Reconstruction,
        }
    }
}

/// How the parent session runs, which decides the mechanisms open to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParentRuntime {
    /// Claude Code's CLI, with a persisted session to resume.
    ClaudeCodeCli,
    /// Codex's CLI, with a persisted thread to resume.
    CodexCli,
    /// A Codex app-server holding the parent thread.
    CodexAppServer {
        /// The parent thread is loaded in that server. An unloaded thread can
        /// only be forked from its rollout, i.e. by `codex exec fork`.
        thread_loaded: bool,
    },
    /// An ACP agent holding the parent session.
    Acp {
        /// The agent behind the ACP server, which decides the fallback when
        /// it cannot fork in place: codex-acp's session is a Codex thread,
        /// forked from its rollout by `codex exec fork`.
        agent: AgentType,
        /// What the agent declared in `initialize` (boxed: it is by far the
        /// largest variant).
        capabilities: Box<AcpAgentCapabilities>,
        /// What probing `session/fork` found, when it was probed.
        probe: Option<AcpForkSupport>,
    },
    /// Any other agent, run neither through its headless CLI nor through a
    /// server that forks: only the fallbacks of [`fallback_fork_mechanism`]
    /// are available.
    Other {
        /// The agent.
        agent: AgentType,
    },
}

/// Why a mechanism could not be chosen yet.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectionError {
    /// The ACP agent does not advertise `session/fork`; probe it first
    /// ([`AcpForkHost::fork_support`]) and select again with the result.
    #[error("session/fork is not advertised; probe it before selecting a mechanism")]
    ProbeRequired,
    /// No mechanism can fork this parent. Reported up front, so that no
    /// caller starts a fork that is then refused.
    #[error("{} cannot be forked: {reason}", agent.display_name())]
    NoForkMechanism {
        /// The parent's agent.
        agent: AgentType,
        /// Why none of the mechanisms applies.
        reason: String,
    },
}

/// Choose the fork mechanism for a parent, in the order of preference of
/// `specs/Persistent-Agents.md` (How a fork is made): a native fork, in
/// process when the parent's agent is running and can fork in place, as a
/// separate process when the agent's CLI can; otherwise session-file
/// reconstruction; otherwise [`SelectionError::NoForkMechanism`]. A mechanism
/// is returned only if it can be carried out for the parent's agent.
pub fn select_fork_mechanism(parent: &ParentRuntime) -> Result<ForkMechanism, SelectionError> {
    Ok(match parent {
        ParentRuntime::ClaudeCodeCli => ForkMechanism::ClaudeResumeForkSession,
        ParentRuntime::CodexCli => ForkMechanism::CodexExecForkEphemeral,
        ParentRuntime::CodexAppServer {
            thread_loaded: true,
        } => ForkMechanism::CodexAppServerThreadFork { ephemeral: true },
        ParentRuntime::CodexAppServer {
            thread_loaded: false,
        } => ForkMechanism::CodexExecForkEphemeral,
        ParentRuntime::Acp {
            agent,
            capabilities,
            probe,
        } => {
            if capabilities.session.fork {
                ForkMechanism::AcpSessionFork
            } else {
                match probe {
                    None => return Err(SelectionError::ProbeRequired),
                    Some(support) if support.is_supported() => ForkMechanism::AcpSessionFork,
                    Some(_) => return fallback_fork_mechanism(agent),
                }
            }
        }
        ParentRuntime::Other { agent } => return fallback_fork_mechanism(agent),
    })
}

/// How to fork a parent of `agent` whose running agent cannot fork it in
/// place (an ACP agent without `session/fork`, or a parent run any other
/// way).
///
/// - **Codex**: `codex exec fork --ephemeral` of the parent's thread. Every
///   Codex front end persists a thread as a rollout under `CODEX_HOME`, and
///   codex-acp's ACP session ID is that thread's ID, so the process fork
///   reads the rollout the parent's server keeps writing. Codex is never
///   reconstructed (`ah_core::in_place_fork_unsupported_reason`).
/// - **Agents with one native session file per session ID** (Claude Code,
///   Gemini CLI, Qwen Code): session-file reconstruction.
/// - **Every other agent**: [`SelectionError::NoForkMechanism`]. goose and
///   opencode fork only through ACP `session/fork` (goose serves it, opencode
///   advertises it), and reconstruction would overwrite their single session
///   database; for agents with neither, no mechanism is known.
pub fn fallback_fork_mechanism(agent: &AgentType) -> Result<ForkMechanism, SelectionError> {
    if *agent == AgentType::Codex {
        return Ok(ForkMechanism::CodexExecForkEphemeral);
    }
    match ah_core::in_place_fork_unsupported_reason(agent) {
        None => Ok(ForkMechanism::Reconstruction),
        Some(_) if matches!(agent, AgentType::Goose | AgentType::OpenCode) => {
            Err(SelectionError::NoForkMechanism {
                agent: agent.clone(),
                reason: "it forks only through ACP session/fork, and reconstruction would \
                         overwrite its single session database"
                    .to_string(),
            })
        }
        Some(reason) => Err(SelectionError::NoForkMechanism {
            agent: agent.clone(),
            reason,
        }),
    }
}

/// A fork could not be made at the parent's latest completed turn.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ForkPointError {
    /// The parent has a turn in flight and this mechanism cannot exclude it.
    #[error("the parent is mid-turn and {mechanism} cannot fork before the turn in flight")]
    ParentBusyUnsupported {
        /// The mechanism's stable name.
        mechanism: &'static str,
    },
    /// The parent has no completed turn to fork at.
    #[error("the parent has no completed turn to fork at")]
    NoCompletedTurn,
    /// The fork point cannot be expressed exactly.
    #[error("the fork point is ambiguous: {reason}")]
    Ambiguous {
        /// Why.
        reason: &'static str,
    },
}

/// One completed turn of an in-process host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    /// The agent's reply text.
    pub text: String,
    /// The stop reason (ACP) or turn status (Codex).
    pub stop_reason: Option<String>,
    /// The turn's ID, where the protocol has one (Codex).
    pub turn_id: Option<String>,
    /// When the prompt was sent.
    pub started_at: SystemTime,
    /// When the turn completed.
    pub finished_at: SystemTime,
    /// The turn's ACP `session/update` notifications' `update` objects, in
    /// order, the reply's chunks included (ACP); empty for Codex.
    pub updates: Vec<Value>,
}

/// The key the LLM proxy attributes a fork's requests by.
///
/// A process fork is launched with its own proxy credential, so its traffic
/// arrives in a proxy session of its own. An in-process fork shares the
/// parent's process and credential, so it is told apart by an identifier its
/// requests carry: Codex sends the fork's `thread_id` in `client_metadata`
/// (the proxy's `codex_request_session_key`), goose sends the ACP session ID
/// in its `agent-session-id` header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum ProxySessionKey {
    /// The fork's own proxy credential.
    Credential(String),
    /// A Codex fork's `thread_id`.
    CodexThreadId(String),
    /// An ACP fork's session ID.
    AcpSessionId(String),
}

impl ProxySessionKey {
    /// The key's value.
    pub fn value(&self) -> &str {
        match self {
            Self::Credential(value) | Self::CodexThreadId(value) | Self::AcpSessionId(value) => {
                value
            }
        }
    }
}

/// Who a fork is: its own session, its parent, how it was made, and how its
/// traffic is attributed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkIdentity {
    /// The fork's Agent Harbor session ID.
    pub fork_session_id: String,
    /// The parent's Agent Harbor session ID.
    pub parent_session_id: String,
    /// How it was made.
    pub mechanism: ForkMechanism,
    /// The agent's own ID for the fork.
    pub native_session_id: Option<String>,
    /// The fork's proxy session.
    pub proxy_session: ProxySessionKey,
}

/// Run `command` in `dir`, setting `$PWD` too: several agent launchers are
/// wrapper scripts that read `$PWD` rather than `getcwd()`.
pub(crate) fn set_working_dir(command: &mut Command, dir: &Path) {
    ah_core::child_working_dir::set_tokio_child_working_dir(command, dir);
}

/// Take every message already queued on `receiver` and keep those `select`
/// maps to a value. Fails if the receiver lagged, because a lost message
/// would silently truncate an answer.
pub(crate) fn drain_matching<T>(
    receiver: &mut broadcast::Receiver<Value>,
    mut select: impl FnMut(&Value) -> Option<T>,
) -> anyhow::Result<Vec<T>> {
    let mut out = Vec::new();
    loop {
        match receiver.try_recv() {
            Ok(message) => {
                if let Some(value) = select(&message) {
                    out.push(value);
                }
            }
            Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => return Ok(out),
            Err(TryRecvError::Lagged(skipped)) => {
                anyhow::bail!("lost {skipped} agent notifications while collecting a reply")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acp_agent(agent: AgentType, fork: bool, probe: Option<AcpForkSupport>) -> ParentRuntime {
        let mut capabilities = AcpAgentCapabilities::default();
        capabilities.session.fork = fork;
        ParentRuntime::Acp {
            agent,
            capabilities: Box::new(capabilities),
            probe,
        }
    }

    fn acp(fork: bool, probe: Option<AcpForkSupport>) -> ParentRuntime {
        acp_agent(AgentType::ClaudeCode, fork, probe)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn mechanisms_follow_the_specified_preference() {
        assert_eq!(
            select_fork_mechanism(&ParentRuntime::ClaudeCodeCli),
            Ok(ForkMechanism::ClaudeResumeForkSession)
        );
        assert_eq!(
            select_fork_mechanism(&ParentRuntime::CodexCli),
            Ok(ForkMechanism::CodexExecForkEphemeral)
        );
        assert_eq!(
            select_fork_mechanism(&ParentRuntime::CodexAppServer {
                thread_loaded: true
            }),
            Ok(ForkMechanism::CodexAppServerThreadFork { ephemeral: true })
        );
        assert_eq!(
            select_fork_mechanism(&ParentRuntime::CodexAppServer {
                thread_loaded: false
            }),
            Ok(ForkMechanism::CodexExecForkEphemeral)
        );
        assert_eq!(
            select_fork_mechanism(&ParentRuntime::Other {
                agent: AgentType::ClaudeCode
            }),
            Ok(ForkMechanism::Reconstruction)
        );
    }

    /// Every mechanism selection returns can be carried out: Codex is forked
    /// natively rather than reconstructed, and an agent with no mechanism is
    /// refused up front.
    #[test]
    #[serial_test::parallel(env)]
    fn a_parent_without_a_native_fork_falls_back_only_where_one_works() {
        // codex-acp answers session/fork with "Method not found"; its session
        // is a Codex thread, forked from its rollout.
        assert_eq!(
            select_fork_mechanism(&acp_agent(
                AgentType::Codex,
                false,
                Some(AcpForkSupport::Unsupported)
            )),
            Ok(ForkMechanism::CodexExecForkEphemeral)
        );
        assert_eq!(
            select_fork_mechanism(&ParentRuntime::Other {
                agent: AgentType::Codex
            }),
            Ok(ForkMechanism::CodexExecForkEphemeral)
        );
        for agent in [AgentType::Gemini, AgentType::Qwen] {
            assert_eq!(
                select_fork_mechanism(&ParentRuntime::Other {
                    agent: agent.clone()
                }),
                Ok(ForkMechanism::Reconstruction),
                "{agent:?}"
            );
        }
        // opencode advertises session/fork over ACP; anywhere else it has no
        // mechanism, and neither does an ACP goose that stopped serving it.
        assert_eq!(
            select_fork_mechanism(&acp_agent(AgentType::OpenCode, true, None)),
            Ok(ForkMechanism::AcpSessionFork)
        );
        for parent in [
            ParentRuntime::Other {
                agent: AgentType::OpenCode,
            },
            ParentRuntime::Other {
                agent: AgentType::Goose,
            },
            acp_agent(AgentType::Goose, false, Some(AcpForkSupport::Unsupported)),
            ParentRuntime::Other {
                agent: AgentType::Copilot,
            },
        ] {
            assert!(
                matches!(
                    select_fork_mechanism(&parent),
                    Err(SelectionError::NoForkMechanism { .. })
                ),
                "{parent:?}"
            );
        }
        // Whatever is selected as reconstruction, reconstruction accepts.
        for agent in [
            AgentType::ClaudeCode,
            AgentType::Codex,
            AgentType::Goose,
            AgentType::OpenCode,
            AgentType::Grok,
            AgentType::Gemini,
            AgentType::Qwen,
            AgentType::Copilot,
            AgentType::AntiGravity,
        ] {
            if fallback_fork_mechanism(&agent) == Ok(ForkMechanism::Reconstruction) {
                assert_eq!(
                    ah_core::in_place_fork_unsupported_reason(&agent),
                    None,
                    "{agent:?}"
                );
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unadvertised_acp_fork_must_be_probed() {
        assert_eq!(
            select_fork_mechanism(&acp(true, None)),
            Ok(ForkMechanism::AcpSessionFork)
        );
        assert_eq!(
            select_fork_mechanism(&acp(false, None)),
            Err(SelectionError::ProbeRequired)
        );
        assert_eq!(
            select_fork_mechanism(&acp(false, Some(AcpForkSupport::ServedUnadvertised))),
            Ok(ForkMechanism::AcpSessionFork)
        );
        assert_eq!(
            select_fork_mechanism(&acp(false, Some(AcpForkSupport::Unsupported))),
            Ok(ForkMechanism::Reconstruction)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn stable_names_and_placements() {
        assert_eq!(
            ForkMechanism::AcpSessionFork.placement(),
            ForkPlacement::InProcess
        );
        assert_eq!(
            ForkMechanism::CodexExecFork.placement(),
            ForkPlacement::Process
        );
        assert_eq!(
            ForkMechanism::CodexAppServerThreadFork { ephemeral: true }.stable_name(),
            "codex_app_server_thread_fork_ephemeral"
        );
        let identity = ForkIdentity {
            fork_session_id: "f".into(),
            parent_session_id: "p".into(),
            mechanism: ForkMechanism::CodexAppServerThreadFork { ephemeral: true },
            native_session_id: Some("t".into()),
            proxy_session: ProxySessionKey::CodexThreadId("t".into()),
        };
        let json = serde_json::to_value(&identity).expect("serialise");
        assert_eq!(json["proxy_session"]["kind"], "codex_thread_id");
        assert_eq!(identity.proxy_session.value(), "t");
    }
}
