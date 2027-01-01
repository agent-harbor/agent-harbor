// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AI Coding Agent Abstraction Layer
//!
//! This crate provides a unified interface for interacting with various AI coding agents
//! such as Claude Code, Codex CLI, Gemini CLI, and others.
//!
//! # Features
//!
//! The crate uses feature gates to enable specific agent backends:
//!
//! - `claude` - Claude Code agent
//! - `codex` - OpenAI Codex CLI agent
//! - `gemini` - Google Gemini CLI agent
//! - `opencode` - OpenCode agent
//! - `qwen` - Qwen Code agent
//! - `cursor-cli` - Cursor CLI agent
//! - `goose` - Goose agent
//! - `copilot-cli` - GitHub Copilot CLI agent
//! - `crush` - Crush agent
//! - `groq` - Groq Code CLI agent
//! - `amp` - Amp agent
//! - `grok-build` - Grok Build CLI agent
//! - `muse` - Meta Muse Code CLI agent
//! - `zcode` - Z.ai ZCode CLI agent
//! - `minimax-code` - MiniMax Code CLI agent (`mcode`)
//! - `windsurf` - Windsurf agent
//!
//! # Sandbox Enforcement
//!
//! The [`terminal_executor::TerminalCommandExecutor`] supports sandbox enforcement on Linux
//! when a [`SandboxConfig`](ah_config_types::sandbox::SandboxConfig) is provided.
//!
//! When sandboxing is enabled:
//! - Commands are wrapped with `ah sandbox` for namespace isolation
//! - Network is isolated by default (loopback only), with optional internet access via slirp4netns
//! - Process isolation via PID namespace prevents seeing host processes
//! - Filesystem isolation with configurable RW paths and overlays
//! - Resource limits via cgroups v2
//!
//! On other platforms, and for a command on a remote host, a sandbox configuration is
//! refused: the command is not run.
//!
//! ## Example: Sandboxed Terminal Execution
//!
//! ```no_run
//! use ah_agents::terminal_executor::{TerminalCommandExecutor, TerminalExecConfig};
//! use ah_config_types::sandbox::SandboxConfig;
//! use std::path::PathBuf;
//! use std::time::Duration;
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     // Create sandbox configuration
//!     let sandbox_config = SandboxConfig {
//!         allow_network: Some(false), // Network isolated
//!         rw_paths: vec!["/tmp/workspace".to_string()],
//!         ..Default::default()
//!     };
//!
//!     let config = TerminalExecConfig {
//!         session_socket_dir: PathBuf::from("/tmp/sessions"),
//!         sandbox_config: Some(sandbox_config),
//!         default_cwd: Some(PathBuf::from("/tmp/workspace")),
//!         ..Default::default()
//!     };
//!
//!     let mut executor = TerminalCommandExecutor::new(config);
//!
//!     // Execute a command inside the sandbox
//!     let (execution_id, socket_path) = executor
//!         .create_terminal("bash", &["-c".to_string(), "echo Hello".to_string()], None, &[])
//!         .await?;
//!
//!     println!("Sandboxed terminal started: {} at {}", execution_id, socket_path.display());
//!
//!     Ok(())
//! }
//! ```
//!
//! # Example
//!
//! ```no_run
//! use ah_agents::{AgentExecutor, AgentLaunchConfig};
//! use std::path::PathBuf;
//!
//! #[tokio::main]
//! async fn main() -> anyhow::Result<()> {
//!     // Get an agent executor (e.g., Claude Code)
//!     #[cfg(feature = "claude")]
//!     {
//!         let agent = ah_agents::claude();
//!
//!         // Detect version
//!         let version = agent.detect_version().await?;
//!         println!("Claude version: {}", version.version);
//!
//!         // Launch agent
//!         let config = AgentLaunchConfig::new("/tmp/agent-home").prompt("Fix the bug in main.rs")
//!             .api_server("http://localhost:18080");
//!
//!         let mut child = agent.launch(config).await?;
//!         let status = child.wait().await?;
//!         println!("Agent exited with status: {}", status);
//!     }
//!
//!     Ok(())
//! }
//! ```

// Backwards-compatible alias for consuming modules expecting `ah_extensions`

// `<agent> --version` probing for version-stamped session formats
pub mod installed_version;
pub mod version_probe_cache;

// Claude Code session writer
pub mod claude_code;

// Codex session writer
pub mod codex_session;

// Goose session writer
pub mod goose;

// OpenCode session writer
pub mod opencode_session;

// Gemini session writer
pub mod gemini_session;

pub mod qwen_session;

// Grok Build session writer
#[cfg(feature = "grok-build")]
pub mod grok_session;

// Production SessionForker writer registration
pub mod session_writer_registry;

// The SQLite writers' foreign-database work in a helper process (SDS3)
pub mod session_writer_helper;

// Which import mode each agent's session writer provides for an AHR
pub mod ahr_import;

// The Agent Session Supervision §6 capability probe of the binary a launch runs
pub mod recovery_probe;

// AntiGravity session writer
pub mod agy_session;
// Public re-exports
pub mod acp_pool;
pub mod acp_running_agent;
pub mod acp_session;
pub mod agent_compaction;
pub mod agent_config;
pub mod agent_fork;
pub mod agent_init;
pub mod agent_process_group;
pub mod command_trace_bridge;
pub mod credential_acquisition;
pub mod credentials;
pub mod extensions_fixture;
pub mod extensions_translate;
pub mod fake_agent_cli;
/// An agent `exec`ed by a launcher re-run inside a branch view dies with the
/// launcher.
pub mod launcher_lifecycle;
pub mod llm_credentials;
pub mod mcp_config;
pub mod message_rewriter;
pub mod message_router;
pub mod native_tui_question;
pub mod notification_capability;
pub mod oauth_key_exchange;
pub mod one_shot;
pub mod os_keyring;
pub mod overload_timing;
pub mod passthrough_args;
pub(crate) mod paths;
pub mod pending_request;
pub mod process_pool;
pub mod prompt_stdin;
pub mod pty_running_agent;
pub mod request_capture;
pub mod resumed_session;
// The headless half of the safety-prompt gate: the MCP permission-prompt tool
// Claude Code consults in `-p`, where there is no confirmation screen for a
// keystroke driver to read (`specs/Agent-Safety-Prompts.md` § "Auto-accepting
// safety prompts", the Headless sessions bullet).
pub mod safety_permission_prompt;
pub mod session;
pub mod session_entry;
pub mod shared_process;
pub mod task_manager_sink;
pub mod terminal_executor;
pub mod terminal_interceptor;
pub mod traits;
pub mod tui_session;
pub mod turn_control;

// Shared utilities.
//
// `binary_resolver` is public for its launch-resolution surface
// (`node_launch_for_command`): every channel that starts from an agent NAME —
// `ah agent start` inside this crate, and the `ah agent record` recorder outside
// it — must reach the same launchable program, or an agent that is installed
// only as a launcher shim works through one and not the other. Its
// preferred-binary selection is public only as `launch_resolution` and
// `resolve_launch_executable`, from given inputs: a daemon asks what a new
// launch of a running session's agent would resolve now
// (`specs/Live-Upgrades.md` § Detecting a pending upgrade).
pub mod binary_resolver;
// What a running session's agent runs, for pending-upgrade detection
// (`specs/Live-Upgrades.md` § Detecting a pending upgrade).
pub mod agent_record;
// The file a runner leaves for its replacement (`specs/Live-Upgrades.md` §
// Stop and resume).
pub mod runner_handoff;
pub mod snapshot;

// Output matchers for terminal line mapping
pub mod output_matchers;

// Agent message detector for real-time PTY stream processing
pub mod message_detector;

// Integration of message detector with recording session
pub mod message_detector_integration;

// Session file watchers for monitoring agent native session files
pub mod session_watchers;

// Session identity and working directory of converted sessions
// (specs/Native-Session-Migration.md R3, R4, R8)
pub mod session_identity;

// Live scheduled and background work of migrated sessions
// (specs/Native-Session-Migration.md R6, R7)
pub mod session_live_state;

// Agent Harbor's own test sessions in real native stores
// (specs/Fleet-Session-Archive.md §6, §7)
pub mod session_pollution;

// The ledger of native sessions Agent Harbor recorded, which the import skips
// (specs/Fleet-Session-Archive.md §3 "Exclusions", FSA6)
pub mod recorded_native_sessions;

// Whether a live process owns a native session, before it is resumed in place
// (specs/Fleet-Session-Archive.md §5, FSA7b)
pub mod native_session_owner;

// Agent implementations (feature-gated)
#[cfg(feature = "acp")]
pub mod acp;

#[cfg(feature = "claude")]
pub mod claude;

#[cfg(feature = "codex")]
pub mod codex;
pub mod codex_hook_trust;

#[cfg(feature = "cursor-cli")]
pub mod cursor;

/// Whether the program behind `cursor-agent` answers as Cursor CLI, asked
/// before a launch, an ACP client or server, or a sign-in starts it.
pub mod cursor_identity;

/// Cursor's native session stores (CLI `store.db`, agent transcripts, the IDE's
/// `state.vscdb`), read as session records.
pub mod cursor_session;

/// GitHub Copilot Chat's sessions in VS Code (`chatSessions/<id>.json[l]`),
/// read as session records.
pub mod copilot_chat_session;

/// Where VS Code and its forks keep their per-user state.
pub mod vscode_user_dirs;

/// Windsurf's Cascade conversations (`~/.codeium/windsurf/cascade/<id>.pb`),
/// read as AntiGravity trajectories.
pub mod windsurf_session;

/// Zed's agent threads (`threads/threads.db`, the legacy LMDB store) and
/// text threads, read as session records.
pub mod zed_session;

#[cfg(feature = "copilot-cli")]
pub mod copilot;

#[cfg(feature = "gemini")]
pub mod gemini;

#[cfg(feature = "amp")]
pub mod amp;

// OpenCode agent implementation (always available for ACP wrapper support)
// The full AgentExecutor implementation is feature-gated, but credential helpers are always available
pub mod opencode;

#[cfg(feature = "qwen")]
pub mod qwen;

#[cfg(feature = "grok-build")]
pub mod grok;

#[cfg(feature = "muse")]
pub mod muse;

#[cfg(feature = "zcode")]
pub mod zcode;

// The ZCode version probe guard (also used by the recovery probe, which is
// not feature-gated): never run the ZCode desktop app.
pub mod zcode_probe;

// ZCode session writer
#[cfg(feature = "zcode")]
pub mod zcode_session;

#[cfg(feature = "minimax-code")]
pub mod minimax_code;

#[cfg(feature = "minimax-code")]
pub mod minimax_code_session;

pub mod antigravity;
pub mod antigravity_gui;
pub mod cursor_deeplink;
/// The installed Cursor GUI application (macOS; also distributed as "Grok
/// Build"): where it is, its release, and an isolated instance of it.
pub mod cursor_gui_app;
pub mod gui_launcher;

// Common types module
pub mod common;

// Re-export core types
pub use traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
    SkillConfig,
};

// Re-export the Extras per-agent translation layer (EX2)
pub use extensions_translate::{
    ArtifactKind, ExtensionPayload, ExtensionPieceKind, MaterializedArtifact, McpDelivery,
    PlannedCredential, PlannedPlugin, SkillDelivery, TranslationError, TranslationOutcome,
    UnsupportedPiece, UnsupportedReason, apply_to_launch_config, launch_mcp_delivery, materialize,
    teardown, translate,
};

// Re-export ACP session types
pub use acp_pool::AcpAgentPool;
pub use acp_session::{AcpAgentSession, AcpSessionConfig};
pub use process_pool::ProcessPool;
pub use session_entry::{UnifiedSessionEntry, UnifiedSessionEntryBuilder};

// Re-export Claude Code session writer
pub use claude_code::{ClaudeCodeSessionWriter, ClaudeSessionEntry};

// Re-export Codex session writer
pub use codex_session::{CodexRolloutLine, CodexSessionWriter};

// Re-export Goose session writer
pub use goose::{GooseContentBlock, GooseHeader, GooseMessage, GooseSessionWriter};

// Re-export OpenCode session writer
pub use opencode_session::{
    OpenCodeFunction, OpenCodeMessage, OpenCodeMetadata, OpenCodeSession, OpenCodeSessionWriter,
    OpenCodeToolCall,
};

// Re-export Gemini session writer
pub use gemini_session::{GeminiSessionWriter, map_tool_name_to_gemini};

// Re-export Qwen session writer
pub use qwen_session::QwenSessionWriter;

// Re-export Grok session writer
#[cfg(feature = "grok-build")]
pub use grok_session::{
    GrokChatEntry, GrokContentBlock, GrokReasoningSummary, GrokSessionWriter, GrokToolCall,
    validate_grok_session_structure,
};

pub use session_writer_registry::{production_session_forker, register_production_session_writers};

// Re-export AntiGravity session writer
pub use agy_session::{AntiGravitySessionWriter, AntiGravityToolCall, AntiGravityTranscriptEntry};
pub use task_manager_sink::TaskManagerSink;
pub use tui_session::{TuiAcpSession, TuiSessionConfig};

// Re-export common types
pub use common::AgentStatus;
pub use paths::default_session_socket_dir;

// Re-export core agent types
pub use ah_core::agent_binary::AgentBinary;
pub use ah_domain_types::AgentSoftware;

// Test utilities
pub mod test_utils;

// Test support utilities
/// Test-only: which unit tests may change the process environment
/// (`serial(env)`) and which run beside each other (`parallel(env)`).
#[cfg(test)]
mod test_env;
#[cfg(any(test, doctest))]
pub mod test_support;

// Re-export acquisition helpers
pub use credential_acquisition::{
    AcquisitionOptions, AcquisitionResult, CredentialAcquirer, run_acquisition,
};

// Re-export terminal interceptor types
pub use terminal_interceptor::{
    TerminalInterceptError, TerminalInterceptResult, intercept_terminal_create,
};

// Re-export command trace bridge types
pub use command_trace_bridge::{
    AgentActivity, AgentActivityReader, AgentBackgroundLaunches, AgentCommandEvent, AgentCommands,
    AgentCommandsSetup, AgentFileWrites, BackgroundLaunch, BadgeAttributionSetup, CommandTakeover,
    CommandTraceBridge, CommandTraceBridgeConfig, EnvScriptLaunch, LiveAntiHalting,
    LiveAntiHaltingInput, LiveAntiHaltingSetup, OpenStallIncident, OpenStallIncidents,
    agent_shim_incompatibility, convert_command_end, convert_request_to_session_event,
    env_script_launch, recorded_image_blocker, recorded_image_blocker_in, shim_environment_vars,
    sip_replacement_env, sip_replacement_launch,
};
#[cfg(unix)]
pub use command_trace_bridge::{RelayTakeover, find_relay_binary};

// Re-export message detector types
pub use message_detector::{AgentMessageDetector, DetectedAgentMessage};

// Re-export message detector integration types
pub use message_detector_integration::{
    MessageAwareConfig, MessageAwareRecording, to_observed_event, to_observed_event_kind,
    to_session_event,
};

// Re-export session watcher types
pub use session_watchers::{
    ClaudeCodeSessionWatcher, ClaudeReportedModel, CodexSessionWatcher, CopilotSessionWatcher,
    GooseSessionWatcher, IncrementalJsonlParser, SessionEntryType, SessionFileEvent,
    SessionFileWatcher, SessionWatcherError, SessionWatcherResult, WatchStart, content_hash,
    create_watcher_for_path, infer_agent_type_from_path,
};

// Re-export recorder-side native session-file ingestion helpers (FM1).
pub use session_watchers::discovery_report::{
    DiscoveryWatchBy, DiscoveryWatchLog, DiscoveryWatchReport, NATIVE_DISCOVERY_WATCH_EVENT,
};
pub use session_watchers::recorder_ingest::{
    LaunchFork, LaunchResume, MostRecentSessions, NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS,
    NativeSessionApiProjector, NativeSessionFileMetadata, NativeSessionWatchPlan,
    agent_has_recorder_session_watcher, launch_fork, launch_resume,
    native_session_file_event_to_api_event, native_session_file_matches_launch_filters,
    native_session_file_matching_metadata, prepare_recorder_session_watcher,
    prepare_recorder_session_watcher_resuming, prepare_recorder_session_watcher_resuming_id,
    spawn_recorder_session_watcher,
};
pub use session_watchers::session_attribution::{
    AttributionLog, AttributionReason, AttributionRecord, NATIVE_ATTRIBUTION_EVENT,
};

// Convenience constructors for each agent
#[cfg(feature = "claude")]
pub fn claude() -> claude::ClaudeAgent {
    claude::ClaudeAgent::new()
}

#[cfg(feature = "acp")]
pub fn acp() -> acp::AcpAgent {
    acp::AcpAgent::new()
}

#[cfg(feature = "codex")]
pub fn codex() -> codex::CodexAgent {
    codex::CodexAgent::new()
}

#[cfg(feature = "cursor-cli")]
pub fn cursor_cli() -> cursor::CursorAgent {
    cursor::CursorAgent::new()
}

#[cfg(feature = "cursor-cli")]
pub fn cursor() -> cursor::CursorGuiAgent {
    cursor::CursorGuiAgent::new()
}

#[cfg(feature = "copilot-cli")]
pub fn copilot_cli() -> copilot::CopilotAgent {
    copilot::CopilotAgent::new()
}

#[cfg(feature = "gemini")]
pub fn gemini() -> gemini::GeminiAgent {
    gemini::GeminiAgent::new()
}

#[cfg(feature = "opencode")]
pub fn opencode() -> opencode::OpenCode {
    opencode::OpenCode::new()
}

#[cfg(feature = "qwen")]
pub fn qwen() -> qwen::QwenAgent {
    qwen::QwenAgent::new()
}

#[cfg(feature = "goose")]
pub fn goose() -> goose::GooseAgent {
    goose::GooseAgent::new()
}

#[cfg(feature = "amp")]
pub fn amp() -> amp::AmpAgent {
    amp::AmpAgent::new()
}

#[cfg(feature = "grok-build")]
pub fn grok() -> grok::GrokAgent {
    grok::GrokAgent::new()
}

#[cfg(feature = "muse")]
pub fn muse() -> muse::MuseAgent {
    muse::MuseAgent::new()
}

#[cfg(feature = "zcode")]
pub fn zcode() -> zcode::ZcodeAgent {
    zcode::ZcodeAgent::new()
}

/// Create a MiniMax Code agent executor
#[cfg(feature = "minimax-code")]
pub fn minimax_code() -> minimax_code::MinimaxCodeAgent {
    minimax_code::MinimaxCodeAgent::new()
}

pub fn antigravity() -> antigravity::AntiGravityAgent {
    antigravity::AntiGravityAgent::new()
}

/// The Antigravity GUI launcher on the user's real home, where the user's
/// running application keeps its logs and project registry. The launcher
/// only reads there (SEC-915: it writes nothing in the user's own
/// `~/.gemini`).
pub fn antigravity_gui() -> antigravity_gui::AntigravityGuiAgent {
    let home = ah_core::resolve_real_user_home().or_else(dirs::home_dir).unwrap_or_default();
    antigravity_gui::AntigravityGuiAgent::new(&home)
}

/// Get an agent executor by name
///
/// This function returns a boxed trait object for the requested agent.
/// The agent must be enabled via feature flags.
///
/// # Example
///
/// ```
/// # #[cfg(feature = "claude")]
/// # {
/// let agent = ah_agents::agent_by_name("claude").unwrap();
/// # }
/// ```
pub fn agent_by_name(name: &str) -> Option<Box<dyn AgentExecutor>> {
    match name {
        #[cfg(feature = "acp")]
        "acp" => Some(Box::new(acp::AcpAgent::new())),

        #[cfg(feature = "claude")]
        "claude" => Some(Box::new(claude::ClaudeAgent::new())),

        #[cfg(feature = "codex")]
        "codex" => Some(Box::new(codex::CodexAgent::new())),

        #[cfg(feature = "cursor-cli")]
        "cursor" | "cursor-cli" => Some(Box::new(cursor::CursorAgent::new())),

        #[cfg(feature = "cursor-cli")]
        "cursor-gui" => Some(Box::new(cursor::CursorGuiAgent::new())),

        // `copilot` is the REST/launcher spelling (`AgentSoftware::Copilot`'s
        // `cli_arg`); `copilot-cli` is the adapter's own name.
        #[cfg(feature = "copilot-cli")]
        "copilot" | "copilot-cli" => Some(Box::new(copilot::CopilotAgent::new())),

        #[cfg(feature = "gemini")]
        "gemini" => Some(Box::new(gemini::GeminiAgent::new())),

        #[cfg(feature = "opencode")]
        "opencode" => Some(Box::new(opencode::OpenCode::new())),

        #[cfg(feature = "qwen")]
        "qwen" => Some(Box::new(qwen::QwenAgent::new())),

        #[cfg(feature = "goose")]
        "goose" => Some(Box::new(goose::GooseAgent::new())),

        #[cfg(feature = "amp")]
        "amp" => Some(Box::new(amp::AmpAgent::new())),

        #[cfg(feature = "grok-build")]
        "grok" => Some(Box::new(grok::GrokAgent::new())),

        #[cfg(feature = "muse")]
        "muse" => Some(Box::new(muse::MuseAgent::new())),

        #[cfg(feature = "zcode")]
        "zcode" => Some(Box::new(zcode::ZcodeAgent::new())),

        #[cfg(feature = "minimax-code")]
        "minimax-code" | "mcode" => Some(Box::new(minimax_code::MinimaxCodeAgent::new())),

        "agy" => Some(Box::new(antigravity::AntiGravityAgent::new())),
        "antigravity" => {
            // Read only (SEC-915), as in `antigravity_gui()`.
            let home =
                ah_core::resolve_real_user_home().or_else(dirs::home_dir).unwrap_or_default();
            Some(Box::new(antigravity_gui::AntigravityGuiAgent::new(&home)))
        }

        _ => None,
    }
}

/// List all available agents (based on enabled features)
pub fn available_agents() -> Vec<&'static str> {
    #[allow(clippy::vec_init_then_push)]
    {
        let mut agents = Vec::new();

        #[cfg(feature = "acp")]
        agents.push("acp");

        #[cfg(feature = "claude")]
        agents.push("claude");

        #[cfg(feature = "codex")]
        agents.push("codex");

        #[cfg(feature = "cursor-cli")]
        {
            agents.push("cursor-cli");
            agents.push("cursor");
        }

        #[cfg(feature = "gemini")]
        agents.push("gemini");

        #[cfg(feature = "opencode")]
        agents.push("opencode");

        #[cfg(feature = "qwen")]
        agents.push("qwen");

        #[cfg(feature = "goose")]
        agents.push("goose");

        #[cfg(feature = "copilot-cli")]
        agents.push("copilot-cli");

        #[cfg(feature = "crush")]
        agents.push("crush");

        #[cfg(feature = "groq")]
        agents.push("groq");

        #[cfg(feature = "amp")]
        agents.push("amp");

        #[cfg(feature = "grok-build")]
        agents.push("grok");

        #[cfg(feature = "muse")]
        agents.push("muse");

        #[cfg(feature = "zcode")]
        agents.push("zcode");

        #[cfg(feature = "minimax-code")]
        agents.push("minimax-code");

        agents.push("agy");
        agents.push("antigravity");

        #[cfg(feature = "windsurf")]
        agents.push("windsurf");

        agents
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Agents whose CLI is a Node/Bun program (or launches one through a shell
    /// wrapper), and which can therefore resolve their notion of "the current
    /// project" from `$PWD` rather than from `getcwd()`.
    ///
    /// Deliberately excludes `codex` and `goose`: both are native Rust binaries
    /// that read only the OS cwd, so pinning `PWD` for them would be noise.
    const PWD_SENSITIVE_AGENTS: &[&str] = &[
        #[cfg(feature = "opencode")]
        "opencode",
        #[cfg(feature = "claude")]
        "claude",
        #[cfg(feature = "gemini")]
        "gemini",
        #[cfg(feature = "qwen")]
        "qwen",
        #[cfg(feature = "grok-build")]
        "grok",
        #[cfg(feature = "copilot-cli")]
        "copilot-cli",
        #[cfg(feature = "amp")]
        "amp",
        #[cfg(feature = "cursor-cli")]
        "cursor",
        "agy",
        #[cfg(feature = "acp")]
        "acp",
    ];

    /// A launch configuration confined entirely to `home` and `work`.
    ///
    /// `copy_credentials: false` and an explicit `home_dir` keep `prepare_launch`
    /// away from the developer's real profile, and no API server is configured,
    /// so nothing here can reach a live provider — `prepare_launch` builds a
    /// `Command` and never spawns it.
    fn pinned_launch_config(home: &std::path::Path, work: &std::path::Path) -> AgentLaunchConfig {
        use ah_domain_types::{AgentOutputConfig, AgentUiStyle, OutputFormat};
        AgentLaunchConfig {
            prompt: Some("say hello".to_string()),
            home_dir: home.to_path_buf(),
            interactive: false,
            api_server: None,
            api_key: Some("test-key-not-a-real-credential".to_string()),
            api_key_is_placeholder: true,
            mcp_servers: Vec::new(),
            env_vars: Vec::new(),
            working_dir: work.to_path_buf(),
            copy_credentials: false,
            unrestricted: true,
            web_search: false,
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            model: None,
            acp_binary: None,
            acp_stdio_command: None,
            output_config: AgentOutputConfig {
                output_format: OutputFormat::Text,
                agent_ui_style: AgentUiStyle::Native,
                non_interactive: true,
            },
            task_manager_socket: None,
            skill_files: Vec::new(),
            system_prompt: None,
            compaction: None,
            notification_hook: None,
            turn_hooks: None,
            monitor_bootstrap: None,
            passthrough_args: Vec::new(),
            agent_config_args: Vec::new(),
            agent_config_permissions: None,
            agent_config_hooks: None,
            resumed_session_file: None,
            credential_helpers_disabled: false,
            allowed_tools: None,
        }
    }

    /// Regression: every Node/Bun agent launch must pin the child to the
    /// workspace through BOTH the OS cwd and `$PWD`.
    ///
    /// `Command::current_dir()` alone leaves `PWD` inherited from whichever
    /// directory `ah` itself was started in. `opencode run` is the measured
    /// consequence: it bootstraps an instance for `process.cwd()` and a **second**
    /// one for `$PWD`, then runs the turn in the latter, so the whole session
    /// lands in the launcher's directory instead of the workspace (see
    /// `bc9492dc3`, where a test harness with this exact defect drove real
    /// opencode against the agent-harbor checkout and initialised VCS on `dev`).
    ///
    /// Asserted on the prepared `Command` rather than on a live agent, because
    /// the failure mode is a child that works perfectly — on the wrong directory.
    ///
    /// This fails on the pre-fix code for every agent in the table: the launchers
    /// set `current_dir` and never touched `PWD`, so `child_pwd_override` returned
    /// `None`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pwd_sensitive_agents_pin_the_workspace_through_cwd_and_pwd() {
        let mut checked: Vec<&str> = Vec::new();
        let mut unavailable: Vec<(&str, String)> = Vec::new();

        for name in PWD_SENSITIVE_AGENTS {
            let home = tempfile::TempDir::new().expect("create isolated agent home");
            let work = tempfile::TempDir::new().expect("create isolated workspace");
            let agent = agent_by_name(name).unwrap_or_else(|| {
                panic!("agent_by_name({name:?}) must resolve a compiled-in agent")
            });

            let cmd =
                match agent.prepare_launch(pinned_launch_config(home.path(), work.path())).await {
                    Ok(cmd) => cmd,
                    // Some launchers legitimately refuse to prepare without a
                    // resolvable binary or provider on this machine. That is an
                    // environment gap, not a contract violation — but it must not be
                    // able to hollow the test out, which is what the
                    // `checked.contains("opencode")` assertion below guards.
                    Err(error) => {
                        unavailable.push((name, error.to_string()));
                        continue;
                    }
                };

            let std_cmd = cmd.as_std();
            assert_eq!(
                std_cmd.get_current_dir(),
                Some(work.path()),
                "{name}: prepare_launch must set the OS cwd to the workspace"
            );
            assert_eq!(
                ah_core::child_working_dir::child_pwd_override(std_cmd),
                Some(Some(work.path().to_path_buf())),
                "{name}: prepare_launch must also advertise the workspace through \
                 $PWD. An inherited PWD sends a Node/Bun agent to the directory \
                 `ah` was launched from — the opencode failure mode. \
                 (agents skipped as unavailable here: {unavailable:?})"
            );
            checked.push(name);
        }

        assert!(
            checked.contains(&"opencode"),
            "opencode is the agent this invariant was proven on and its \
             prepare_launch needs no installed binary, so it must always be \
             covered; it reported: {unavailable:?}"
        );
    }

    /// Every CLI agent adapter puts the operator's arguments after `--` on the
    /// agent's argv verbatim, contiguous and in order
    /// (`specs/CLI/direct-launchers.md`; Host-Home Launch Composition HL2).
    ///
    /// Asserted on the prepared `Command`: with a non-interactive prompt, the
    /// Unix adapters that feed the prompt on stdin wrap the agent in
    /// `sh -c '… "$@" < file'`, and the arguments must survive that wrapper as
    /// separate elements, which a contiguous window over the outer argv proves.
    /// The ACP bridge and the GUI-class agents have no agent command line for
    /// these arguments and are refused upstream, so they are not listed.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn every_cli_adapter_forwards_passthrough_args_verbatim() {
        const CLI_AGENTS: &[&str] = &[
            #[cfg(feature = "claude")]
            "claude",
            #[cfg(feature = "codex")]
            "codex",
            #[cfg(feature = "gemini")]
            "gemini",
            "agy",
            #[cfg(feature = "grok-build")]
            "grok",
            #[cfg(feature = "muse")]
            "muse",
            #[cfg(feature = "zcode")]
            "zcode",
            #[cfg(feature = "minimax-code")]
            "minimax-code",
            #[cfg(feature = "opencode")]
            "opencode",
            #[cfg(feature = "amp")]
            "amp",
            #[cfg(feature = "copilot-cli")]
            "copilot-cli",
            #[cfg(feature = "cursor-cli")]
            "cursor",
            #[cfg(feature = "qwen")]
            "qwen",
            #[cfg(feature = "goose")]
            "goose",
        ];
        let passthrough: Vec<String> = [
            "--permission-mode",
            "plan",
            "--flag=value",
            "KEY=VALUE",
            "two words",
            "quote\"d 'arg'",
            "--",
            "after-inner-separator",
        ]
        .iter()
        .map(|arg| (*arg).to_string())
        .collect();

        let mut checked: Vec<&str> = Vec::new();
        let mut unavailable: Vec<(&str, String)> = Vec::new();
        for name in CLI_AGENTS {
            let home = tempfile::TempDir::new().expect("create isolated agent home");
            let work = tempfile::TempDir::new().expect("create isolated workspace");
            let agent = agent_by_name(name).unwrap_or_else(|| {
                panic!("agent_by_name({name:?}) must resolve a compiled-in agent")
            });
            let config = pinned_launch_config(home.path(), work.path())
                .passthrough_args(passthrough.clone());
            let cmd = match agent.prepare_launch(config).await {
                Ok(cmd) => cmd,
                // Same environment-gap allowance as the PWD test above, and the
                // same guard below against it hollowing the test out.
                Err(error) => {
                    unavailable.push((name, error.to_string()));
                    continue;
                }
            };
            let argv: Vec<String> =
                cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            assert!(
                argv.windows(passthrough.len()).any(|window| window == passthrough.as_slice()),
                "{name}: passthrough arguments must reach the argv verbatim, contiguous and \
                 in order; argv: {argv:?}"
            );
            checked.push(name);
        }

        assert!(
            checked.contains(&"opencode"),
            "opencode's prepare_launch needs no installed binary, so it must always be \
             covered; skipped as unavailable: {unavailable:?}"
        );
    }

    /// Verifies available_agents returns enabled agents.
    #[test]
    #[serial_test::parallel(env)]
    fn test_available_agents() {
        let agents = available_agents();
        assert!(!agents.is_empty());

        #[cfg(feature = "acp")]
        assert!(agents.contains(&"acp"));

        #[cfg(feature = "claude")]
        assert!(agents.contains(&"claude"));

        #[cfg(feature = "codex")]
        assert!(agents.contains(&"codex"));

        #[cfg(feature = "copilot-cli")]
        assert!(agents.contains(&"copilot-cli"));

        #[cfg(feature = "goose")]
        assert!(agents.contains(&"goose"));

        #[cfg(feature = "grok-build")]
        assert!(agents.contains(&"grok"));

        #[cfg(feature = "muse")]
        assert!(agents.contains(&"muse"));
    }

    /// `agent_by_name("muse")` returns the Muse executor, and
    /// `available_agents()` lists it, when the `muse` feature is on (Muse
    /// campaign M3).
    #[cfg(feature = "muse")]
    #[test]
    fn test_muse_registry_lookup() {
        assert!(
            available_agents().contains(&"muse"),
            "available_agents() must include Muse Code when the muse feature is enabled"
        );
        let agent = agent_by_name("muse").expect("agent_by_name(\"muse\") should resolve");
        assert_eq!(agent.name(), "muse");
        assert_eq!(muse().name(), "muse");
        // The domain spelling REST sessions carry resolves to the same adapter.
        assert_eq!(
            agent_by_name(ah_domain_types::AgentSoftware::Muse.cli_arg()).map(|a| a.name()),
            Some("muse")
        );
    }

    /// Verifies Grok is exposed by the public agent registry when compiled in.
    #[cfg(feature = "grok-build")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_available_agents_includes_grok() {
        let agents = available_agents();
        assert!(
            agents.contains(&"grok"),
            "available_agents() must include Grok Build when the grok-build feature is enabled"
        );

        let agent = agent_by_name("grok").expect("agent_by_name(\"grok\") should resolve");
        assert_eq!(agent.name(), "grok");
    }

    /// Verifies AntiGravity is exposed by the public agent registry.
    #[test]
    #[serial_test::parallel(env)]
    fn test_available_agents_includes_agy() {
        let agents = available_agents();
        assert!(
            agents.contains(&"agy"),
            "available_agents() must include agy"
        );

        let agent = agent_by_name("agy").expect("agent_by_name(\"agy\") should resolve");
        assert_eq!(agent.name(), "agy");
    }

    /// Verifies claude() returns agent with correct name.
    #[cfg(feature = "claude")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_claude_constructor() {
        let agent = claude();
        assert_eq!(agent.name(), "claude");
    }

    /// Verifies acp() returns agent with correct name.
    #[cfg(feature = "acp")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_acp_constructor() {
        let agent = acp();
        assert_eq!(agent.name(), "acp");
    }

    /// Verifies codex() returns agent with correct name.
    #[cfg(feature = "codex")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_codex_constructor() {
        let agent = codex();
        assert_eq!(agent.name(), "codex");
    }

    /// Verifies cursor_cli() returns agent with correct name.
    #[cfg(feature = "cursor-cli")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_cursor_cli_constructor() {
        let agent = cursor_cli();
        assert_eq!(agent.name(), "cursor-cli");
    }

    /// Verifies copilot_cli() returns agent with correct name.
    #[cfg(feature = "copilot-cli")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_copilot_cli_constructor() {
        let agent = copilot_cli();
        assert_eq!(agent.name(), "copilot-cli");
    }

    /// Verifies gemini() returns agent with correct name.
    #[cfg(feature = "gemini")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_gemini_constructor() {
        let agent = gemini();
        assert_eq!(agent.name(), "gemini");
    }

    /// Verifies agent_by_name("claude") returns Claude agent.
    #[cfg(feature = "claude")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_claude() {
        let agent = agent_by_name("claude");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "claude");
    }

    /// Verifies agent_by_name("cursor-cli") returns Cursor agent.
    #[cfg(feature = "cursor-cli")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_cursor_cli() {
        let agent = agent_by_name("cursor-cli");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "cursor-cli");
    }

    /// Verifies agent_by_name("copilot-cli") returns Copilot agent.
    #[cfg(feature = "copilot-cli")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_copilot_cli() {
        let agent = agent_by_name("copilot-cli");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "copilot-cli");
    }

    /// Verifies agent_by_name("gemini") returns Gemini agent.
    #[cfg(feature = "gemini")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_gemini() {
        let agent = agent_by_name("gemini");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "gemini");
    }

    /// Verifies agent_by_name("acp") returns ACP agent.
    #[cfg(feature = "acp")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_acp() {
        let agent = agent_by_name("acp");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "acp");
    }

    /// Verifies agent_by_name returns None for unknown names.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_unknown() {
        let agent = agent_by_name("unknown-agent");
        assert!(agent.is_none());
    }

    /// Verifies opencode() returns agent with correct name.
    #[cfg(feature = "opencode")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_opencode_constructor() {
        let agent = opencode();
        assert_eq!(agent.name(), "opencode");
    }

    /// Verifies agent_by_name("opencode") returns OpenCode agent.
    #[cfg(feature = "opencode")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_opencode() {
        let agent = agent_by_name("opencode");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "opencode");
    }

    /// Verifies goose() returns agent with correct name.
    #[cfg(feature = "goose")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_goose_constructor() {
        let agent = goose();
        assert_eq!(agent.name(), "goose");
    }

    /// Verifies agent_by_name("goose") returns Goose agent.
    #[cfg(feature = "goose")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_goose() {
        let agent = agent_by_name("goose");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "goose");
    }

    /// Verifies amp() returns agent with correct name.
    #[cfg(feature = "amp")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_amp_constructor() {
        let agent = amp();
        assert_eq!(agent.name(), "amp");
    }

    /// Verifies agent_by_name("amp") returns Amp agent.
    #[cfg(feature = "amp")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_amp() {
        let agent = agent_by_name("amp");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "amp");
    }

    /// Verifies grok() returns agent with correct name.
    #[cfg(feature = "grok-build")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_constructor() {
        let agent = grok();
        assert_eq!(agent.name(), "grok");
    }

    /// Verifies agent_by_name("grok") returns Grok agent.
    #[cfg(feature = "grok-build")]
    #[test]
    #[serial_test::parallel(env)]
    fn test_agent_by_name_grok() {
        let agent = agent_by_name("grok");
        assert!(agent.is_some());
        assert_eq!(agent.unwrap().name(), "grok");
    }

    /// The adapter a session of `software` is driven by, named as the adapter
    /// names itself, when this build compiles one in. Exhaustive on purpose:
    /// a new `AgentSoftware` variant does not compile until it is decided
    /// here.
    fn compiled_adapter_for(software: ah_domain_types::AgentSoftware) -> Option<&'static str> {
        use ah_domain_types::AgentSoftware;
        match software {
            AgentSoftware::Claude => cfg!(feature = "claude").then_some("claude"),
            AgentSoftware::Codex => cfg!(feature = "codex").then_some("codex"),
            AgentSoftware::Copilot => cfg!(feature = "copilot-cli").then_some("copilot-cli"),
            AgentSoftware::Gemini => cfg!(feature = "gemini").then_some("gemini"),
            AgentSoftware::Opencode => cfg!(feature = "opencode").then_some("opencode"),
            AgentSoftware::Qwen => cfg!(feature = "qwen").then_some("qwen"),
            AgentSoftware::CursorCli => cfg!(feature = "cursor-cli").then_some("cursor-cli"),
            AgentSoftware::Cursor => cfg!(feature = "cursor-cli").then_some("cursor-gui"),
            AgentSoftware::Goose => cfg!(feature = "goose").then_some("goose"),
            AgentSoftware::Grok => cfg!(feature = "grok-build").then_some("grok"),
            AgentSoftware::Amp => cfg!(feature = "amp").then_some("amp"),
            AgentSoftware::AntiGravity => Some("agy"),
            AgentSoftware::Antigravity => Some("antigravity"),
            AgentSoftware::Acp => cfg!(feature = "acp").then_some("acp"),
            AgentSoftware::Muse => cfg!(feature = "muse").then_some("muse"),
            AgentSoftware::Zcode => cfg!(feature = "zcode").then_some("zcode"),
            AgentSoftware::MinimaxCode => cfg!(feature = "minimax-code").then_some("minimax-code"),
            // Browser-automation agents: no CLI adapter drives them.
            AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor => None,
        }
    }

    /// Every name a REST session carries (`AgentSoftware::cli_arg`) resolves
    /// to that agent's adapter. Callers such as the REST executor's recording
    /// version probe look the adapter up by that spelling, and a spelling the
    /// registry does not know made them silently find none: `copilot` was
    /// registered only as `copilot-cli`.
    #[test]
    #[serial_test::parallel(env)]
    fn every_rest_agent_name_resolves_to_its_adapter() {
        for &software in ah_domain_types::AgentSoftware::all() {
            assert_eq!(
                agent_by_name(software.cli_arg()).map(|adapter| adapter.name()),
                compiled_adapter_for(software),
                "agent_by_name({:?}) for {software:?}",
                software.cli_arg()
            );
        }
    }
}

mod native_model_policy;
pub use native_model_policy::opencode_model_for_provider;
