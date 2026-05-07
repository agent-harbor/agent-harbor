// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct agent launcher commands: `ah codex`, `ah claude`, `ah copilot`, etc.
//!
//! Each command is a thin wrapper around [`AgentStartArgs`] that presets the
//! agent type and exposes a simplified flag surface.
//!
//! ## Session recording
//!
//! By default, launcher commands wrap agent execution with AHR session
//! recording (equivalent to `ah agent record -- <cmd>`). This can be
//! disabled with `--no-record`. The `--no-viewer` flag keeps recording
//! active but disables the TUI session viewer overlay (headless mode).
//!
//! When recording is enabled, the launcher re-invokes itself as a child
//! process with `--no-record` appended, wrapped inside a `RecordArgs`
//! session. The `--no-record` flag prevents infinite recursion.
//!
//! ## Refactoring Plan (M6)
//!
//! These commands are designed to replace the inner command in the existing
//! agent launch flow:
//!
//! Current:  `ah agent record "ah agent start --agent codex --prompt '...' ..."`
//! Target:   `ah agent record "ah codex '...' ..."`
//!
//! The refactoring involves updating these call sites:
//!
//! 1. **TUI dashboard** (`crates/ah-tui/src/viewer.rs` → `launch_task_from_instruction`):
//!    Construct `ah codex` / `ah claude` commands instead of `ah agent start --agent codex`.
//!
//! 2. **Task create flow** (`crates/ah-cli/src/task.rs`):
//!    When spawning agents, use launcher commands.
//!
//! 3. **REST server task executor** (`crates/ah-rest-server/`):
//!    When the server launches agents for REST API tasks, use launcher commands.
//!
//! Prerequisites for the refactoring:
//! - All M0-M5 tests passing in CI (done)
//! - Unified E2E test (tests/unified-e2e/) passes with the new flow
//! - `ah agent start --agent codex` continues to work (backward compatibility)

use std::path::PathBuf;

use clap::Args;

use ah_domain_types::AgentSoftware;

use crate::common_agent_flags::CommonAgentFlags;

/// Compute an auto-generated AHR recording output path.
///
/// Recordings are stored under `<data_dir>/agent-harbor/recordings/YYYY/MM/<session_id>.ahr`.
fn compute_ahr_path(session_id: Option<&str>) -> Option<PathBuf> {
    let id = session_id
        .map(|s| s.to_string())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let now = chrono::Utc::now();
    let recordings_dir = dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("agent-harbor")
        .join("recordings")
        .join(now.format("%Y").to_string())
        .join(now.format("%m").to_string());
    std::fs::create_dir_all(&recordings_dir).ok()?;
    Some(recordings_dir.join(format!("{}.ahr", id)))
}

/// Build a child command line from the current process's arguments, inserting
/// `--no-record` to prevent infinite recursion.
///
/// Returns `(program, args)` suitable for `RecordArgs`.
fn build_no_record_command() -> (String, Vec<String>) {
    let mut env_args: Vec<String> = std::env::args().collect();

    // The first element is the program name (the `ah` binary).
    let program = if env_args.is_empty() {
        // Fallback: resolve from current exe
        std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| "ah".to_string())
    } else {
        env_args.remove(0)
    };

    // Insert --no-record right after the subcommand name.
    // env_args[0] is the subcommand (e.g., "claude", "codex").
    // We insert --no-record at position 1 (after the subcommand).
    if !env_args.is_empty() {
        env_args.insert(1, "--no-record".to_string());
    } else {
        env_args.push("--no-record".to_string());
    }

    (program, env_args)
}

fn recording_env_vars_for_agent(agent: AgentSoftware) -> Vec<String> {
    let keys: &[&str] = match agent {
        AgentSoftware::Claude => &[
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_API_KEY_FILE",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ],
        AgentSoftware::Codex | AgentSoftware::CloudCodex => &[
            "OPENAI_API_KEY",
            "OPENAI_API_KEY_FILE",
            "OPENAI_API_BASE",
            "OPENAI_BASE_URL",
            "CODEX_API_KEY",
            "CODEX_API_BASE",
        ],
        AgentSoftware::Copilot => &[
            "COPILOT_PROVIDER_BASE_URL",
            "COPILOT_PROVIDER_TYPE",
            "COPILOT_PROVIDER_API_KEY",
            "COPILOT_PROVIDER_BEARER_TOKEN",
            "COPILOT_PROVIDER_WIRE_API",
            "COPILOT_MODEL",
            "COPILOT_PROVIDER_MODEL_ID",
            "COPILOT_PROVIDER_WIRE_MODEL",
            "COPILOT_PROVIDER_MAX_PROMPT_TOKENS",
            "COPILOT_PROVIDER_MAX_OUTPUT_TOKENS",
            "COPILOT_ALLOW_ALL",
        ],
        AgentSoftware::CursorCli => &[
            "CURSOR_API_ENDPOINT",
            "CURSOR_AUTH_TOKEN",
            "CURSOR_API_KEY",
            "AH_CURSOR_FORCE_FILE_CREDENTIALS",
            "AH_CURSOR_FORCE_HTTP1_AGENT",
            "NODE_OPTIONS",
        ],
        _ => &[],
    };

    keys.iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| format!("{key}={value}")))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordingBackend {
    FullRecorder,
    PassthroughApi,
}

fn recording_backend_for(
    _headless: bool,
    _hooks_available: bool,
    _initial_input: Option<&str>,
) -> RecordingBackend {
    // The full recorder owns snapshot IPC and the command-trace bridge. Hooked
    // agents need that IPC; unhooked agents need the bridge. Passthrough is
    // intentionally not selected by direct agent launchers because recorded
    // agent sessions must preserve snapshot indicators in every mode.
    RecordingBackend::FullRecorder
}

/// Generate a direct-launcher Args struct for a specific agent.
macro_rules! define_agent_launcher {
    ($struct_name:ident, $agent:expr, $doc:literal) => {
        #[doc = $doc]
        #[derive(Args, Clone)]
        pub struct $struct_name {
            /// Task prompt (optional in interactive mode, required with --non-interactive)
            pub prompt: Option<String>,

            #[command(flatten)]
            pub common: CommonAgentFlags,

            /// Additional arguments passed directly to the agent CLI (after --)
            #[arg(last = true)]
            pub extra_args: Vec<String>,
        }

        impl $struct_name {
            pub async fn run(self) -> anyhow::Result<()> {
                // Check recording flags before consuming self
                let should_record = !self.common.no_record;
                let headless = self.common.recording_headless();

                if should_record {
                    // Wrap execution with the recorder: re-invoke ourselves
                    // with --no-record as a child of RecordArgs.
                    return self.run_with_recording(headless).await;
                }

                // No recording — run the agent directly
                let mut args = self.common.into_agent_start_args($agent)?;
                if let Some(p) = self.prompt {
                    args.prompt = Some(p);
                }
                if !self.extra_args.is_empty() {
                    let extra = self.extra_args.join(" ");
                    args.agent_flags = Some(match args.agent_flags {
                        Some(existing) => format!("{existing} {extra}"),
                        None => extra,
                    });
                }
                args.run().await
            }

            async fn run_with_recording(self, headless: bool) -> anyhow::Result<()> {
                let (command, args) = build_no_record_command();
                let session_id = uuid::Uuid::new_v4().to_string();
                let out_file = std::env::var_os("AH_RECORD_OUT_FILE")
                    .map(PathBuf::from)
                    .or_else(|| compute_ahr_path(Some(&session_id)));
                let repo = self
                    .common
                    .cwd
                    .as_ref()
                    .map(|cwd| cwd.to_string_lossy().to_string());

                // Agents with native hook support (PostToolUse, plugins) provide
                // precise snapshot timing. When hooks are available, suppress
                // shim-triggered snapshots to avoid duplicates.
                let hooks_available = $agent.has_snapshot_hooks();
                let initial_input = std::env::var("AH_RECORD_INITIAL_INPUT").ok();
                let recording_backend =
                    recording_backend_for(headless, hooks_available, initial_input.as_deref());

                let record_args = ah_tui::record::RecordArgs {
                    command,
                    args,
                    env_vars: recording_env_vars_for_agent($agent),
                    out_file,
                    brotli_q: 4,
                    repo,
                    cols: None,
                    session_id: Some(session_id),
                    rows: None,
                    headless,
                    overlay_key: 2,
                    gutter: ah_tui::record::CliGutterPosition::Left,
                    line_numbers: false,
                    agent_activity_ui: false,
                    hooks_available,
                    task_manager_socket: None,
                    passthrough: false,
                    cmd: None,
                    session_socket: None,
                    parent_recorder_socket: None,
                    notification_socket: None,
                    initial_input,
                    initial_input_delay_ms: std::env::var("AH_RECORD_INITIAL_INPUT_DELAY_MS")
                        .ok()
                        .and_then(|value| value.parse::<u64>().ok())
                        .unwrap_or(750),
                };

                if recording_backend == RecordingBackend::PassthroughApi {
                    // Simple headless mode: use the passthrough API when the
                    // run does not need recorder-owned IPC or PTY injection.
                    ah_tui::record::execute_with_passthrough_api(record_args).await
                } else {
                    // Full recorder mode: need TuiDependencies.
                    // Use the headless recording dependencies to avoid the
                    // expensive full TUI dependency chain (multiplexer, task
                    // manager, etc.) that requires a running dashboard.
                    // The recorder creates its own lightweight TUI when a
                    // viewer is requested, and keeps hook IPC available in
                    // headless mode.
                    // Debug: trace that we're about to call execute
                    if let Ok(trace_path) = std::env::var("AH_SNAPSHOT_TRACE_LOG") {
                        use std::io::Write;
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .create(true).append(true).open(&trace_path)
                        {
                            let _ = writeln!(f, "[launcher] run_with_recording: about to call execute(), headless={}", headless);
                        }
                    }
                    let deps = crate::tui::TuiArgs::get_headless_record_dependencies(
                        None,               // repo
                        None,               // experimental_features
                        None,               // repositories config
                        Default::default(), // tui config
                    )
                    .await?;
                    ah_tui::record::execute(deps, record_args).await
                }
            }
        }
    };
}

define_agent_launcher!(CodexArgs, AgentSoftware::Codex, "Launch OpenAI Codex agent");

define_agent_launcher!(
    ClaudeArgs,
    AgentSoftware::Claude,
    "Launch Claude Code agent"
);

define_agent_launcher!(
    CopilotArgs,
    AgentSoftware::Copilot,
    "Launch GitHub Copilot agent"
);

define_agent_launcher!(
    GeminiArgs,
    AgentSoftware::Gemini,
    "Launch Google Gemini agent"
);

define_agent_launcher!(GooseArgs, AgentSoftware::Goose, "Launch Goose agent");

define_agent_launcher!(AmpArgs, AgentSoftware::Amp, "Launch Sourcegraph Amp agent");

define_agent_launcher!(
    CursorArgs,
    AgentSoftware::CursorCli,
    "Launch Cursor CLI agent"
);

define_agent_launcher!(
    OpencodeArgs,
    AgentSoftware::Opencode,
    "Launch OpenCode agent"
);

define_agent_launcher!(QwenArgs, AgentSoftware::Qwen, "Launch Qwen Code agent");

#[cfg(test)]
mod tests {
    use super::*;

    struct EnvGuard {
        key: &'static str,
        old: Option<String>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let old = std::env::var(key).ok();
            #[allow(unused_unsafe)]
            {
                std::env::set_var(key, value);
            }
            Self { key, old }
        }

        fn unset(key: &'static str) -> Self {
            let old = std::env::var(key).ok();
            #[allow(unused_unsafe)]
            {
                std::env::remove_var(key);
            }
            Self { key, old }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            #[allow(unused_unsafe)]
            {
                if let Some(value) = &self.old {
                    std::env::set_var(self.key, value);
                } else {
                    std::env::remove_var(self.key);
                }
            }
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn cursor_recording_forwards_mock_protocol_environment() {
        let _endpoint = EnvGuard::set("CURSOR_API_ENDPOINT", "http://127.0.0.1:12345");
        let _token = EnvGuard::set("CURSOR_AUTH_TOKEN", "test-token");
        let _force_file = EnvGuard::set("AH_CURSOR_FORCE_FILE_CREDENTIALS", "1");
        let _force_http = EnvGuard::set("AH_CURSOR_FORCE_HTTP1_AGENT", "1");
        let _node = EnvGuard::unset("NODE_OPTIONS");

        let env_vars = recording_env_vars_for_agent(AgentSoftware::CursorCli);

        assert!(env_vars.contains(&"CURSOR_API_ENDPOINT=http://127.0.0.1:12345".to_string()));
        assert!(env_vars.contains(&"CURSOR_AUTH_TOKEN=test-token".to_string()));
        assert!(env_vars.contains(&"AH_CURSOR_FORCE_FILE_CREDENTIALS=1".to_string()));
        assert!(env_vars.contains(&"AH_CURSOR_FORCE_HTTP1_AGENT=1".to_string()));
    }

    #[test]
    #[serial_test::serial(env)]
    fn codex_recording_forwards_proxy_environment_without_cursor_environment() {
        let _endpoint = EnvGuard::set("CURSOR_API_ENDPOINT", "http://127.0.0.1:12345");
        let _openai_base = EnvGuard::set("OPENAI_BASE_URL", "http://127.0.0.1:23456/");
        let _openai_key = EnvGuard::set("OPENAI_API_KEY", "test-openai-key");
        let _codex_base = EnvGuard::set("CODEX_API_BASE", "http://127.0.0.1:23456/");
        let _codex_key = EnvGuard::set("CODEX_API_KEY", "test-codex-key");

        let env_vars = recording_env_vars_for_agent(AgentSoftware::Codex);

        assert!(env_vars.contains(&"OPENAI_BASE_URL=http://127.0.0.1:23456/".to_string()));
        assert!(env_vars.contains(&"OPENAI_API_KEY=test-openai-key".to_string()));
        assert!(env_vars.contains(&"CODEX_API_BASE=http://127.0.0.1:23456/".to_string()));
        assert!(env_vars.contains(&"CODEX_API_KEY=test-codex-key".to_string()));
        assert!(!env_vars.iter().any(|value| value.starts_with("CURSOR_API_ENDPOINT=")));
    }

    #[test]
    #[serial_test::serial(env)]
    fn copilot_recording_forwards_custom_provider_environment() {
        let _base = EnvGuard::set("COPILOT_PROVIDER_BASE_URL", "http://127.0.0.1:12345/v1");
        let _kind = EnvGuard::set("COPILOT_PROVIDER_TYPE", "openai");
        let _key = EnvGuard::set("COPILOT_PROVIDER_API_KEY", "test-key");
        let _model = EnvGuard::set("COPILOT_MODEL", "gpt-4");
        let _wire = EnvGuard::set("COPILOT_PROVIDER_WIRE_API", "completions");

        let env_vars = recording_env_vars_for_agent(AgentSoftware::Copilot);

        assert!(
            env_vars.contains(&"COPILOT_PROVIDER_BASE_URL=http://127.0.0.1:12345/v1".to_string())
        );
        assert!(env_vars.contains(&"COPILOT_PROVIDER_TYPE=openai".to_string()));
        assert!(env_vars.contains(&"COPILOT_PROVIDER_API_KEY=test-key".to_string()));
        assert!(env_vars.contains(&"COPILOT_MODEL=gpt-4".to_string()));
        assert!(env_vars.contains(&"COPILOT_PROVIDER_WIRE_API=completions".to_string()));
    }

    #[test]
    #[serial_test::serial(env)]
    fn claude_recording_forwards_mock_protocol_environment() {
        let _base = EnvGuard::set("ANTHROPIC_BASE_URL", "http://127.0.0.1:12345");
        let _key = EnvGuard::set("ANTHROPIC_API_KEY", "test-key-main_agent");
        let _traffic = EnvGuard::set("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");

        let env_vars = recording_env_vars_for_agent(AgentSoftware::Claude);

        assert!(env_vars.contains(&"ANTHROPIC_BASE_URL=http://127.0.0.1:12345".to_string()));
        assert!(env_vars.contains(&"ANTHROPIC_API_KEY=test-key-main_agent".to_string()));
        assert!(env_vars.contains(&"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1".to_string()));
    }

    #[test]
    fn recording_backend_keeps_full_recorder_when_hooks_need_snapshot_ipc() {
        assert_eq!(
            recording_backend_for(true, false, None),
            RecordingBackend::FullRecorder
        );
        assert_eq!(
            recording_backend_for(false, false, None),
            RecordingBackend::FullRecorder
        );
        assert_eq!(
            recording_backend_for(true, true, None),
            RecordingBackend::FullRecorder
        );
        assert_eq!(
            recording_backend_for(true, false, Some("prompt\\r")),
            RecordingBackend::FullRecorder
        );
    }
}
