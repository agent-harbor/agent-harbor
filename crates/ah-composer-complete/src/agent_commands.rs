// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The slash commands each agent harness offers in its own composer, which
//! the `/` menu shows first in a session (WebUI-PRD WAC-AREQ2: "the agent's
//! commands (the harness's own slash commands, such as `/compact`)"). Keyed by
//! the agent software's name (`claude`, `codex`, ...); an agent not listed
//! offers none.

/// The commands of `agent`, each with its description.
pub fn for_agent(agent: &str) -> &'static [(&'static str, &'static str)] {
    match agent {
        "claude" | "claude-code" => CLAUDE,
        "codex" => CODEX,
        "gemini" => GEMINI,
        "qwen" => GEMINI,
        "opencode" => OPENCODE,
        "copilot" => COPILOT,
        _ => &[],
    }
}

const CLAUDE: &[(&str, &str)] = &[
    ("add-dir", "add a working directory"),
    ("agents", "manage subagents"),
    ("clear", "clear the conversation history"),
    (
        "compact",
        "compact the conversation, with optional focus instructions",
    ),
    ("config", "open the settings"),
    ("context", "show the context window's use"),
    ("cost", "show the session's token use"),
    ("doctor", "check the installation"),
    ("export", "export the conversation"),
    ("help", "show the commands"),
    ("hooks", "manage hooks"),
    ("init", "write a CLAUDE.md for the project"),
    ("mcp", "manage MCP servers"),
    ("memory", "edit the memory files"),
    ("model", "choose the model"),
    ("permissions", "manage tool permissions"),
    ("resume", "resume an earlier conversation"),
    ("review", "review a pull request"),
    ("status", "show the version, model and account"),
    ("todos", "list the todo items"),
];

const CODEX: &[(&str, &str)] = &[
    ("approvals", "choose what runs without approval"),
    ("compact", "summarize the conversation to free context"),
    ("diff", "show the git diff, untracked files included"),
    ("init", "write an AGENTS.md for the project"),
    ("mcp", "list the MCP tools"),
    ("mention", "mention a file"),
    ("model", "choose the model and reasoning effort"),
    ("new", "start a new conversation"),
    ("review", "review the current changes"),
    ("status", "show the session's configuration and token use"),
];

const GEMINI: &[(&str, &str)] = &[
    ("chat", "save, resume or list conversation checkpoints"),
    ("clear", "clear the screen and the conversation"),
    ("compress", "replace the context with a summary"),
    ("copy", "copy the last output"),
    ("directory", "manage the workspace directories"),
    ("help", "show the commands"),
    ("mcp", "list the MCP servers and tools"),
    ("memory", "manage the instructional context"),
    ("restore", "restore files from before a tool ran"),
    ("stats", "show the session's statistics"),
    ("tools", "list the available tools"),
];

const OPENCODE: &[(&str, &str)] = &[
    ("compact", "compact the session"),
    ("init", "write an AGENTS.md for the project"),
    ("models", "list the models"),
    ("new", "start a new session"),
    ("share", "share the session"),
    ("undo", "undo the last message"),
    ("redo", "redo the last undone message"),
];

const COPILOT: &[(&str, &str)] = &[
    ("clear", "clear the conversation"),
    ("cwd", "change the working directory"),
    ("mcp", "manage MCP servers"),
    ("model", "choose the model"),
    ("usage", "show the session's usage"),
];

#[cfg(test)]
mod tests {
    #[test]
    fn known_agents_have_commands_and_others_none() {
        assert!(super::for_agent("claude").iter().any(|(n, _)| *n == "compact"));
        assert!(super::for_agent("codex").iter().any(|(n, _)| *n == "compact"));
        assert!(super::for_agent("unknown-agent").is_empty());
    }
}
