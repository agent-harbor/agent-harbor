// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The environment variables Agent Harbor's agent launchers set themselves,
//! which `agent-config.env` may not set
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Session
//! environment: "A name that a launcher sets itself (the proxy and credential
//! variables) is refused with an error naming the launcher").
//!
//! A launcher owns a variable when it writes it on the agent's command: the
//! LLM proxy endpoint and the credential it routes through it, the agent's
//! home and configuration directories, and the files Shared Agent
//! Configuration's own delivery points the agent at. A value from
//! `agent-config.env` would either be overwritten (the launcher sets its own
//! after the configured environment) or would take the session off the route
//! the launcher chose, so the name is refused when the layer is validated,
//! not silently dropped at launch.
//!
//! The table is checked against the launchers by `ah-agents`'s
//! `agent_config::session_settings` tests: every credential variable of
//! `ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS` and every variable
//! the session-settings emitter sets must have an entry here.

/// Who sets a launcher-owned variable, as the refusal names it.
pub type LauncherName = &'static str;

const CLAUDE: LauncherName = "the Claude Code launcher (`ah claude`)";
const CODEX: LauncherName = "the Codex launcher (`ah codex`)";
const GEMINI: LauncherName = "the Gemini CLI launcher (`ah gemini`)";
const COPILOT: LauncherName = "the Copilot CLI launcher (`ah copilot`)";
const CURSOR: LauncherName = "the Cursor CLI launcher (`ah cursor-cli`)";
const OPENCODE: LauncherName = "the OpenCode launcher (`ah opencode`)";
const AMP: LauncherName = "the Amp launcher (`ah amp`)";
const GROK: LauncherName = "the Grok Build launcher (`ah grok`)";
const MUSE: LauncherName = "the Muse launcher (`ah muse`)";
const MINIMAX: LauncherName = "the MiniMax Code launcher (`ah minimax-code`)";
const QWEN: LauncherName = "the Qwen Code launcher (`ah qwen`)";
const GOOSE: LauncherName = "the Goose launcher (`ah goose`)";
const ZCODE: LauncherName = "the ZCode launcher (`ah zcode`)";
const OPENAI_COMPATIBLE: LauncherName =
    "the Codex, OpenCode, Qwen Code and Goose launchers (their OpenAI-compatible provider)";
const EVERY: LauncherName = "every agent launcher (the agent's home and configuration directories)";
const PROXY: LauncherName =
    "the agent launch's network proxy (the sandbox and LLM proxy routing of `ah agent start`)";
const AH: LauncherName = "the Agent Harbor launch (`ah agent start` sets the `AH_` variables)";

/// The launcher-owned names, each with the launcher that sets it.
pub const LAUNCHER_OWNED_ENV: &[(&str, LauncherName)] = &[
    // LLM proxy endpoints and the credentials routed through them.
    ("ANTHROPIC_BASE_URL", CLAUDE),
    ("ANTHROPIC_API_KEY", CLAUDE),
    ("ANTHROPIC_API_KEY_FILE", CLAUDE),
    ("ANTHROPIC_AUTH_TOKEN", CLAUDE),
    ("CLAUDE_CODE_OAUTH_TOKEN", CLAUDE),
    ("CLAUDE_CONFIG_DIR", CLAUDE),
    ("AH_CLAUDE_STATUS_LINE_CHAIN", CLAUDE),
    ("OPENAI_BASE_URL", OPENAI_COMPATIBLE),
    ("OPENAI_API_BASE", OPENAI_COMPATIBLE),
    ("OPENAI_API_KEY", OPENAI_COMPATIBLE),
    ("OPENAI_API_KEY_FILE", CODEX),
    ("OPENAI_HOST", GOOSE),
    ("OPENAI_BASE_PATH", GOOSE),
    ("CODEX_API_KEY", CODEX),
    ("CODEX_API_BASE", CODEX),
    ("CODEX_HOME", CODEX),
    ("GOOGLE_GEMINI_BASE_URL", GEMINI),
    ("GEMINI_API_KEY", GEMINI),
    ("GOOGLE_API_KEY", GEMINI),
    ("GEMINI_DIR", GEMINI),
    ("GEMINI_CLI_TRUST_WORKSPACE", GEMINI),
    ("GEMINI_CLI_SYSTEM_SETTINGS_PATH", GEMINI),
    ("GEMINI_CLI_SYSTEM_DEFAULTS_PATH", GEMINI),
    ("COPILOT_HOME", COPILOT),
    ("COPILOT_MODEL", COPILOT),
    ("COPILOT_ALLOW_ALL", COPILOT),
    ("COPILOT_PROVIDER_BASE_URL", COPILOT),
    ("COPILOT_PROVIDER_TYPE", COPILOT),
    ("COPILOT_PROVIDER_API_KEY", COPILOT),
    ("COPILOT_GITHUB_TOKEN", COPILOT),
    ("GITHUB_COPILOT_TOKEN", COPILOT),
    ("GH_TOKEN", COPILOT),
    ("GITHUB_TOKEN", COPILOT),
    ("CURSOR_API_KEY", CURSOR),
    ("CURSOR_AUTH_TOKEN", CURSOR),
    ("CURSOR_API_ENDPOINT", CURSOR),
    ("OPENCODE_API_KEY", OPENCODE),
    ("OPENCODE_CONFIG", OPENCODE),
    ("OPENCODE_CONFIG_CONTENT", OPENCODE),
    ("OPENCODE_TUI_CONFIG", OPENCODE),
    ("AMP_URL", AMP),
    ("AMP_API_KEY", AMP),
    ("GROK_HOME", GROK),
    ("XAI_API_KEY", GROK),
    ("GROK_CODE_XAI_API_KEY", GROK),
    ("GROK_API_BASE_URL", GROK),
    ("GROK_MODELS_BASE_URL", GROK),
    ("GROK_CLI_CHAT_PROXY_BASE_URL", GROK),
    ("META_API_KEY", MUSE),
    ("MCODE_PROVIDER_API_KEY", MINIMAX),
    ("MINIMAX_DATA_DIR", MINIMAX),
    ("QWEN_API_KEY", QWEN),
    ("QWEN_DEFAULT_AUTH_TYPE", QWEN),
    ("GOOSE_PROVIDER", GOOSE),
    ("GOOSE_MODEL", GOOSE),
    ("GOOSE_ANTHROPIC_API_KEY", GOOSE),
    ("GOOSE_GEMINI_API_KEY", GOOSE),
    ("GOOSE_GOOGLE_API_KEY", GOOSE),
    ("GOOSE_OPENAI_API_KEY", GOOSE),
    ("GOOSE_OPENROUTER_API_KEY", GOOSE),
    ("GOOSE_PROVIDER__API_KEY", GOOSE),
    ("OPENROUTER_API_KEY", GOOSE),
    ("ZCODE_DATA_BASE_DIR", ZCODE),
    // The agent's home and configuration directories.
    ("HOME", EVERY),
    ("USERPROFILE", EVERY),
    ("XDG_CONFIG_HOME", EVERY),
    ("XDG_DATA_HOME", EVERY),
    ("XDG_STATE_HOME", EVERY),
    ("XDG_CACHE_HOME", EVERY),
    // The network proxy a launch routes the agent through.
    ("HTTP_PROXY", PROXY),
    ("HTTPS_PROXY", PROXY),
    ("ALL_PROXY", PROXY),
    ("NO_PROXY", PROXY),
    ("http_proxy", PROXY),
    ("https_proxy", PROXY),
    ("all_proxy", PROXY),
    ("no_proxy", PROXY),
    // Agent Harbor's credential-store override.
    ("_AH_INTERNAL_CREDENTIALS_STORAGE_PATH", AH),
];

/// The launcher that sets `name`, when a launcher owns it: an entry of
/// [`LAUNCHER_OWNED_ENV`], or any `AH_`/`_AH_` variable (Agent Harbor's own
/// launch state: the session id, the command-trace sockets, the monitoring
/// switches).
///
/// Names are compared ignoring ASCII case: Windows environment names are
/// case-insensitive, so `anthropic_base_url` there *is* `ANTHROPIC_BASE_URL`
/// (<https://learn.microsoft.com/en-us/windows/win32/procthread/environment-variables>),
/// and one configuration file serves every platform. Refusing a differently
/// cased name on Unix as well costs nothing a session needs.
pub fn launcher_owning(name: &str) -> Option<LauncherName> {
    if let Some((_, launcher)) =
        LAUNCHER_OWNED_ENV.iter().find(|(owned, _)| owned.eq_ignore_ascii_case(name))
    {
        return Some(launcher);
    }
    let upper = name.to_ascii_uppercase();
    (upper.starts_with("AH_") || upper.starts_with("_AH_")).then_some(AH)
}

/// Refuse a launcher-owned `name` with an error naming the launcher.
pub fn validate_not_launcher_owned(name: &str) -> Result<(), String> {
    match launcher_owning(name) {
        None => Ok(()),
        Some(launcher) => Err(format!(
            "`{name}` is set by {launcher}; agent-config.env cannot set it (a credential \
             belongs in an Extension's `[[credentials]]`, and the launcher's own routing is not \
             configurable here)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_credential_and_ah_names_are_owned_and_others_are_not() {
        assert_eq!(launcher_owning("ANTHROPIC_BASE_URL"), Some(CLAUDE));
        assert_eq!(launcher_owning("HTTPS_PROXY"), Some(PROXY));
        assert_eq!(launcher_owning("AH_SESSION_ID"), Some(AH));
        assert_eq!(launcher_owning("RUST_LOG"), None);
        assert_eq!(launcher_owning("ANTHROPIC_BASE_URLX"), None);
        // Windows names are case-insensitive: a differently cased spelling
        // of an owned name is refused too.
        assert_eq!(launcher_owning("anthropic_base_url"), Some(CLAUDE));
        assert_eq!(launcher_owning("Https_Proxy"), Some(PROXY));
        assert_eq!(launcher_owning("ah_session_id"), Some(AH));
        let error = validate_not_launcher_owned("OPENAI_API_KEY").unwrap_err();
        assert!(error.contains("Codex"), "{error}");
    }

    #[test]
    fn the_table_has_no_duplicate_names() {
        let mut names: Vec<&str> = LAUNCHER_OWNED_ENV.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(before, names.len(), "a name is listed twice");
    }
}
