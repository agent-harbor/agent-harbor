// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified `RunningAgent` trait that abstracts the three concrete agent
//! execution backends used across Agent Harbor:
//!
//! 1. **ACP** — a structured-IO agent driven over JSON-RPC stdio
//!    (e.g. `claude-agent-acp`, `mock-agent`). Surfaced through
//!    `AcpRunningAgent` in `ah-agents`.
//! 2. **PTY** — a terminal-UI agent recorded under a passthrough recorder
//!    (e.g. `claude`, `codex`, `goose` TUIs). Surfaced through
//!    `PtyRunningAgent` in `ah-agents`.
//! 3. **Remote** — an agent owned by another process (the local daemon, a
//!    devcontainer, or an in-VM dispatcher) and addressed via the
//!    `ah-rest-server` HTTP API. Surfaced through `RemoteRunningAgent` in
//!    this crate.
//!
//! ## Why a trait?
//!
//! The hybrid ACP server, the TUI shell, the CLI `ah <agent> --sandbox`
//! launcher, and the LR3/LR4 VM launcher all do the same handful of things
//! with a running agent: deliver typed input, observe the resulting
//! `SessionEvent` stream, switch model, respond to permission prompts,
//! stop, and wait for exit. Expressing this as a trait lets the same client
//! code drive every backend, and lets the same server endpoint dispatch
//! to either an in-process handle or a remote one.
//!
//! See `specs/Public/RunningAgent.md` for the design rationale and SC32 in
//! `specs/Public/AH-Server-Consolidation.plan.org` for the rollout plan.

pub mod cross_agent;
pub mod mock;
pub mod remote;
pub mod session;

pub use cross_agent::{CrossAgentReply, ReplyOutcome, deliver_to_agent, park_and_await_reply};
pub use session::{
    Session, SessionDeliveryOutcome, SessionIdentity, SessionInbox, SessionLifecycleSink,
    SessionRegistry, SessionResumer,
};
// Re-exported for convenience so callers of the Session abstraction get the
// authoritative liveness state from this crate's surface.
pub use ah_domain_types::SessionLiveness;
// Re-export the lifecycle-event payload vocabulary so consumers of a `Session`
// can build and inspect emitted lifecycle events. The recorded `SessionEvent`
// and `SessionStatus` themselves are intentionally NOT re-exported here because
// this crate already binds `SessionEvent` to `ah_core::SessionEvent` in the
// `RunningAgent` trait; refer to them as `ah_rest_api_contract::SessionEvent`.
pub use ah_rest_api_contract::{
    ContextInjectionTag, GROUP_AMBIENT_BUFFER_HEADER, GroupBufferMessage,
    MULTI_PARTICIPANT_PREAMBLE, Participant, ParticipantKind, ParticipantOrigin, ParticipantState,
    ParticipantTransition, ParticipantTrust, RosterEntry, SessionContextInjectionEvent,
    SessionDeliverer, SessionEndOutcome, SessionRoster, attribution_framing_marker,
    escape_participant_framing, render_attributed_message, render_group_ambient_buffer,
    render_join_announcement, render_leave_announcement, render_manager_relay,
};

use std::sync::Arc;

use ah_core::task_manager::SessionEvent;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast;

/// Typed input delivered to a running agent.
///
/// Backends declare what they accept via [`AgentCapabilities`]. Sending an
/// input variant a backend does not support returns
/// [`RunningAgentError::NotSupported`] — callers should consult
/// [`RunningAgent::capabilities`] before choosing a variant.
///
/// On the wire the variants serialize using the externally-tagged
/// `{ "kind": ..., "payload": ... }` shape so the REST API can carry them
/// in JSON request bodies without parsing tricks.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum AgentInput {
    /// Free-form natural-language prompt. The backend chooses the encoding:
    /// ACP wraps it in a `session/prompt` request with a text content
    /// block; PTY writes the bytes followed by a newline (or carriage
    /// return) to the master fd; Remote forwards it to the server.
    Prompt(String),

    /// Raw bytes delivered as-if typed at the terminal. Only meaningful for
    /// backends with `raw_terminal_input: true`. ACP rejects this with
    /// [`RunningAgentError::NotSupported`].
    Keystrokes(Vec<u8>),

    /// Escape hatch for ACP-native methods that the trait does not expose
    /// (e.g. `session/load`, custom extension methods). Only the ACP
    /// backend accepts this variant.
    AcpRequest(serde_json::Value),
}

/// Where an intercepted agent command / file operation should execute.
///
/// A [`RunningAgent`] backend can be told, via
/// [`RunningAgent::set_command_redirect`], to forward the agent's terminal
/// commands and file operations somewhere other than the local host. When the
/// redirect is [`CommandRedirect::Local`] (the default) the backend behaves
/// exactly as it did before this facility existed — for ACP that means the
/// legacy `AH_REMOTE_COMMAND_EXEC_SOCKET` environment variable remains the
/// transport/fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CommandRedirect {
    /// Run locally (today's default).
    #[default]
    Local,
    /// Forward the agent's commands + file ops to a remote command-exec
    /// service over the given (already-forwarded) socket.
    Remote {
        /// Path to the (already-forwarded) command-exec socket to drive.
        command_exec_socket: std::path::PathBuf,
        /// Optional exec nonce the remote command-exec service expects. When
        /// present it is the same value the handlers otherwise obtain from the
        /// environment/daemon; carried here so a later step can thread it
        /// through the command-exec transport.
        exec_nonce: Option<String>,
    },
}

/// The env-var name the command-trace shim's passthrough rewrite consults to
/// route a self-exec'd command to a remote command-exec service (the M3
/// selection hook). Setting it on an agent process makes the shim run its
/// rewrite headless and forward the command to the daemon instead of executing
/// it locally.
pub const ENV_REMOTE_COMMAND_EXEC_SOCKET: &str = "AH_REMOTE_COMMAND_EXEC_SOCKET";

impl CommandRedirect {
    /// The environment overrides an agent process needs so that its
    /// intercepted (self-exec'd) commands and file ops route to this redirect
    /// target.
    ///
    /// This is the SINGLE shared construction of the redirect env, consumed by
    /// two callers:
    ///
    /// * the **native exec path** (`ah agent start --agent <native>` over
    ///   `ah ssh`), which merges these into the agent-launch config alongside
    ///   the command-trace shim `LD_PRELOAD` — see
    ///   `crates/ah-cli/src/remote.rs::remote_agent_env` (which produces the
    ///   same `AH_REMOTE_COMMAND_EXEC_SOCKET` entry for an in-place session);
    /// * `PtyRunningAgent::spawn`, which injects them at PTY-spawn time (the
    ///   `RunningAgent`/PTY seam — see `crates/ah-agents/src/pty_running_agent.rs`;
    ///   a spawn-owning instance advertises `command_redirect: true` and bakes
    ///   this env into the agent child).
    ///
    /// [`CommandRedirect::Local`] returns no overrides: the agent keeps its
    /// default local behavior (and, for the ACP backend, the legacy
    /// `AH_REMOTE_COMMAND_EXEC_SOCKET` env-var fallback still applies).
    ///
    /// The routing-witness nonce is injected daemon-side into each command-exec
    /// child (`AH_REMOTE_EXEC_NONCE`), NOT into the agent process, so it is not
    /// part of the agent env here; it is carried on the variant for a later step
    /// that threads it through the command-exec transport directly.
    pub fn agent_env(&self) -> Vec<(String, String)> {
        match self {
            CommandRedirect::Local => Vec::new(),
            CommandRedirect::Remote {
                command_exec_socket,
                exec_nonce: _,
            } => vec![(
                ENV_REMOTE_COMMAND_EXEC_SOCKET.to_string(),
                command_exec_socket.to_string_lossy().into_owned(),
            )],
        }
    }

    /// Reconstruct the redirect decision from the ambient agent env — the
    /// inverse of [`CommandRedirect::agent_env`].
    ///
    /// The parent (`ah ssh` / `ah task`) builds the single [`CommandRedirect`]
    /// and serializes its command-exec portion into the launched agent's env via
    /// [`CommandRedirect::agent_env`]. A child that owns a `RunningAgent`/ACP
    /// session (e.g. the `ah agent start` ACP subprocess) reconstructs the same
    /// decision here and drives the session with it, so the routing is steered by
    /// the redirect OBJECT rather than by scattered ad-hoc env reads. The env
    /// remains the transport (the command-trace shim protocol is env-based) and
    /// the session-level fallback still consults the same var, so behavior is
    /// unchanged — the DECISION is simply single-sourced.
    ///
    /// Returns [`CommandRedirect::Local`] when the env var is unset/empty.
    /// `exec_nonce` is always `None` here: the routing-witness nonce is injected
    /// daemon-side into command-exec children, never into the agent env.
    pub fn from_agent_env() -> Self {
        match std::env::var_os(ENV_REMOTE_COMMAND_EXEC_SOCKET) {
            Some(sock) if !sock.is_empty() => CommandRedirect::Remote {
                command_exec_socket: std::path::PathBuf::from(sock),
                exec_nonce: None,
            },
            _ => CommandRedirect::Local,
        }
    }
}

/// Static description of what a backend can do.
///
/// Returned by [`RunningAgent::capabilities`]. Clients consult this struct
/// once and route calls accordingly — there is no negotiation protocol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCapabilities {
    /// `send_input(Prompt(...))` is accepted. Effectively always true in
    /// practice; flagged for completeness and forward compatibility with
    /// pure-observation backends.
    pub structured_prompt: bool,

    /// `set_model(...)` is honoured (vs. returning `NotSupported`).
    pub set_model: bool,

    /// `respond_to_permission(...)` can be routed to the backend. PTY-only
    /// agents typically expose permission flows through the TUI itself, so
    /// the back-channel returns `NotSupported`.
    pub permission_callbacks: bool,

    /// `send_input(Keystrokes(...))` is accepted.
    pub raw_terminal_input: bool,

    /// `true` when the backend is a remote handle (events arrive over the
    /// network, latency applies). Useful for UI affordances and for tests
    /// that need to skip latency-sensitive assertions.
    pub remote: bool,

    /// `set_command_redirect(...)` is honoured (vs. returning `NotSupported`).
    /// Backends that can route the agent's intercepted commands / file ops to
    /// a [`CommandRedirect`] target set this `true`.
    pub command_redirect: bool,
}

impl AgentCapabilities {
    /// Capability profile for the ACP backend.
    pub const ACP: Self = Self {
        structured_prompt: true,
        set_model: true,
        permission_callbacks: true,
        raw_terminal_input: false,
        remote: false,
        command_redirect: true,
    };

    /// Capability profile for the PTY backend.
    pub const PTY: Self = Self {
        structured_prompt: true,
        set_model: false,
        permission_callbacks: false,
        raw_terminal_input: true,
        remote: false,
        command_redirect: false,
    };

    /// Capability profile for an in-memory mock (used by tests).
    pub const MOCK: Self = Self {
        structured_prompt: true,
        set_model: true,
        permission_callbacks: true,
        raw_terminal_input: true,
        remote: false,
        command_redirect: false,
    };
}

/// Errors a [`RunningAgent`] method can return.
///
/// Backend-specific failures are wrapped in [`RunningAgentError::Transport`]
/// or [`RunningAgentError::SendFailed`]; semantic mismatches (asking PTY to
/// `set_model`, or asking ACP to take keystrokes) raise
/// [`RunningAgentError::NotSupported`] without any I/O.
#[derive(Debug, Error)]
pub enum RunningAgentError {
    /// The backend does not support this operation. The string describes
    /// which operation was attempted, so the caller can surface a useful
    /// error message in the UI without inspecting the variant.
    #[error("operation not supported by this backend: {0}")]
    NotSupported(String),

    /// The backend acknowledges the operation, but the agent process is
    /// not in a state that can accept it — for example, a PTY agent is
    /// mid-tool-execution and not at a prompt, or an ACP agent has
    /// already exited.
    #[error("agent is not in a runnable state: {0}")]
    NotRunning(String),

    /// The input was accepted at the API but failed to reach the agent.
    #[error("failed to send input to agent: {0}")]
    SendFailed(String),

    /// Network / IPC / process layer error.
    #[error("transport error: {0}")]
    Transport(String),

    /// Catch-all wrapper.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl RunningAgentError {
    /// Convenience constructor for `NotSupported` from a `&str`.
    pub fn not_supported(op: impl Into<String>) -> Self {
        Self::NotSupported(op.into())
    }

    /// Convenience constructor for `NotRunning` from a `&str`.
    pub fn not_running(reason: impl Into<String>) -> Self {
        Self::NotRunning(reason.into())
    }
}

/// Result alias for trait methods.
pub type RunningAgentResult<T> = Result<T, RunningAgentError>;

/// Unified handle to a running agent.
///
/// See the crate-level docs for the three concrete impls and SC32 in
/// `specs/Public/AH-Server-Consolidation.plan.org` for the rollout plan.
#[async_trait]
pub trait RunningAgent: Send + Sync {
    /// Stable session identifier. Used as a key in registries and as a
    /// suffix on log lines. Matches the session id in REST URLs and in
    /// `SessionEvent::Status` payloads.
    fn session_id(&self) -> &str;

    /// Static capability profile. Cheap; safe to call repeatedly. Clients
    /// should consult this before picking an [`AgentInput`] variant.
    fn capabilities(&self) -> AgentCapabilities;

    /// Deliver an input to the agent. Returns `Ok(())` once the input has
    /// been handed off to the transport layer — the agent may still take
    /// time to process it; observe [`subscribe_events`] for the response.
    async fn send_input(&self, input: AgentInput) -> RunningAgentResult<()>;

    /// Subscribe to the session-event stream. Each subscriber gets an
    /// independent receiver; the underlying channel is bounded but
    /// late-joiners do not get historical events — for that, query the
    /// session's event history via the REST API.
    fn subscribe_events(&self) -> broadcast::Receiver<SessionEvent>;

    /// Switch the active model. Returns `NotSupported` for PTY backends.
    async fn set_model(&self, model_id: &str) -> RunningAgentResult<()>;

    /// Respond to a permission request that the agent issued via the
    /// session-event stream. The `req_id` must match the id surfaced by
    /// the corresponding permission-request event. Returns `NotSupported`
    /// for PTY backends.
    async fn respond_to_permission(&self, req_id: &str, allow: bool) -> RunningAgentResult<()>;

    /// Best-effort graceful stop. Backends are free to escalate to SIGKILL
    /// after their own timeout. Idempotent.
    async fn stop(&self) -> RunningAgentResult<()>;

    /// Wait until the agent exits, then return its exit code. For backends
    /// that cannot observe an exit code (remote SSE-only) returns `0` on
    /// completion and a non-zero code on failure.
    async fn wait_for_exit(&self) -> RunningAgentResult<i32>;

    /// Cheap liveness probe. Implementations should not perform I/O here;
    /// this is intended for UI polling at human-perceptible cadence.
    async fn is_running(&self) -> bool;

    /// Declare where the agent's intercepted commands / file ops must run.
    ///
    /// Backends that cannot honor a redirect return [`RunningAgentError::NotSupported`]
    /// (the default). Backends advertising `command_redirect: true` in
    /// [`AgentCapabilities`] store the redirect and consult it when routing the
    /// agent's terminal commands and file operations. Passing
    /// [`CommandRedirect::Local`] restores the default (local / env-fallback)
    /// behavior.
    async fn set_command_redirect(&self, _redirect: CommandRedirect) -> RunningAgentResult<()> {
        Err(RunningAgentError::not_supported("set_command_redirect"))
    }
}

/// Type alias for a dyn-trait pointer to a running agent.
pub type SharedRunningAgent = Arc<dyn RunningAgent>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_input_round_trips_through_json() {
        let inputs = vec![
            AgentInput::Prompt("hello world".to_string()),
            AgentInput::Keystrokes(vec![0x1b, b'[', b'A']),
            AgentInput::AcpRequest(serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/load",
                "params": { "sessionId": "abc" }
            })),
        ];

        for input in inputs {
            let s = serde_json::to_string(&input).expect("serialize");
            let back: AgentInput = serde_json::from_str(&s).expect("deserialize");
            // Compare via JSON to side-step the lack of `PartialEq` on the enum.
            assert_eq!(
                serde_json::to_value(&input).unwrap(),
                serde_json::to_value(&back).unwrap()
            );
        }
    }

    #[test]
    fn capabilities_presets_are_distinct() {
        assert_ne!(AgentCapabilities::ACP, AgentCapabilities::PTY);
        const { assert!(AgentCapabilities::ACP.set_model) };
        const { assert!(!AgentCapabilities::PTY.set_model) };
        const { assert!(AgentCapabilities::PTY.raw_terminal_input) };
        const { assert!(!AgentCapabilities::ACP.raw_terminal_input) };
    }

    #[test]
    fn not_supported_helper_carries_message() {
        let err = RunningAgentError::not_supported("set_model");
        assert!(err.to_string().contains("set_model"));
    }

    #[test]
    fn command_redirect_defaults_to_local() {
        assert_eq!(CommandRedirect::default(), CommandRedirect::Local);
    }

    #[test]
    fn command_redirect_agent_env_shared_helper() {
        // Local: no overrides — the agent keeps its default local behavior.
        assert!(CommandRedirect::Local.agent_env().is_empty());

        // Remote: exactly the command-exec routing var the shim's passthrough
        // rewrite consults (the same entry `remote_agent_env` produces for the
        // native exec path). The nonce is daemon-side, so it is NOT in the env.
        let redirect = CommandRedirect::Remote {
            command_exec_socket: std::path::PathBuf::from("/tmp/cmd-exec.sock"),
            exec_nonce: Some("nonce-xyz".to_string()),
        };
        let env = redirect.agent_env();
        assert_eq!(
            env,
            vec![(
                ENV_REMOTE_COMMAND_EXEC_SOCKET.to_string(),
                "/tmp/cmd-exec.sock".to_string()
            )]
        );
        assert!(
            !env.iter().any(|(_, v)| v.contains("nonce-xyz")),
            "the routing-witness nonce is injected daemon-side, not into the agent env"
        );
    }

    #[test]
    fn from_agent_env_is_inverse_of_agent_env() {
        // A `Remote` redirect serialized to env and reconstructed yields an
        // equivalent `Remote` (nonce is never in the env, so it comes back None).
        let sock = std::path::PathBuf::from("/tmp/roundtrip-cmd.sock");
        let redirect = CommandRedirect::Remote {
            command_exec_socket: sock.clone(),
            exec_nonce: Some("nonce".to_string()),
        };
        // SAFETY: single-threaded unit test mutating a process-global env var.
        for (k, v) in redirect.agent_env() {
            unsafe { std::env::set_var(&k, &v) };
        }
        assert_eq!(
            CommandRedirect::from_agent_env(),
            CommandRedirect::Remote {
                command_exec_socket: sock,
                exec_nonce: None,
            }
        );
        unsafe { std::env::remove_var(ENV_REMOTE_COMMAND_EXEC_SOCKET) };

        // Absent/empty env → Local (the default local/env-fallback behavior).
        assert_eq!(CommandRedirect::from_agent_env(), CommandRedirect::Local);
    }

    #[test]
    fn only_acp_preset_advertises_command_redirect() {
        const { assert!(AgentCapabilities::ACP.command_redirect) };
        const { assert!(!AgentCapabilities::PTY.command_redirect) };
        const { assert!(!AgentCapabilities::MOCK.command_redirect) };
    }
}
