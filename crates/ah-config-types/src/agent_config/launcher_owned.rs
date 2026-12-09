// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The native settings paths Agent Harbor's launchers own
//! (`specs/Shared-Agent-Configuration/Agent-Specific.md` § The native
//! pass-through: "A launcher-owned leaf … is never delivered, and is reported
//! `ignored (launcher-owned)`").
//!
//! A launcher owns a path when it writes it for the session: the session's
//! credentials and endpoint, Agent Harbor's recording hooks, folder trust and
//! the unattended mode. A native leaf **equal to, under or above** such a path
//! would replace what the launcher chose, so the resolver
//! ([`super::resolve`]) drops it with an `ignored (launcher-owned)` value
//! before it could need consent, and the launchers in `ah-agents` read the
//! same table when they merge the session's settings document into their own
//! (`ah_agents::agent_config::native::strip_launcher_owned`), so a leaf that
//! reached them some other way still cannot replace theirs.
//!
//! Each path is a list of the document's segments: a nested document's
//! dotted key split at its dots, and an Amp key (Amp's settings keys are flat
//! names that hold dots) one segment.

/// The launcher-owned native paths of each agent, by configuration name
/// (`Agent-Specific.md` § Agent names).
pub const LAUNCHER_OWNED_NATIVE: &[(&str, &[&[&str]])] = &[
    (
        // `ah claude`: its process `--settings` document carries the
        // credential helper override, the status-line chain and, in a
        // tool-restricted launch, `defaultMode` (crates/ah-agents/src/claude.rs).
        "claude",
        &[
            &["apiKeyHelper"],
            &["disableAllHooks"],
            &["permissions", "defaultMode"],
            &["statusLine"],
        ],
    ),
    (
        // `ah codex`: its provider routing, compaction observation, hook
        // trust state and session instructions (crates/ah-agents/src/codex.rs).
        "codex",
        &[
            &["developer_instructions"],
            &["hooks", "state"],
            &["compact_prompt"],
            &["model_provider"],
            &["model_providers"],
            &["openai_base_url"],
            &["chatgpt_base_url"],
            &["projects"],
            &["profile"],
            &["tui", "alternate_screen"],
            &["features", "responses_websockets"],
            &["features", "responses_websockets_v2"],
        ],
    ),
    (
        "gemini",
        &[
            &["general", "disableAutoUpdate"],
            &["general", "enableAutoUpdate"],
            &["general", "disableUpdateNag"],
            &["ide"],
            &["security", "auth"],
            &["security", "folderTrust"],
        ],
    ),
    ("qwen", &[&["ide"], &["security", "folderTrust"]]),
    (
        "copilot",
        &[&["trustedFolders"], &["autoUpdate"], &["stream"]],
    ),
    ("cursor-cli", &[&["version"], &["privacyCache"]]),
    (
        "opencode",
        &[
            &["provider", "local"],
            &["providers", "local"],
            &["autoupdate"],
            &["update"],
        ],
    ),
    ("amp", &[&["amp.url"], &["amp.updates.mode"]]),
    (
        "goose",
        &[
            &["GOOSE_PROVIDER"],
            &["GOOSE_MODEL"],
            &["active_provider"],
            &["providers"],
            &["GOOSE_PATH_ROOT"],
            &["GOOSE_WORKING_DIR"],
            &["GOOSE_DISABLE_KEYRING"],
        ],
    ),
    (
        // `ah grok` rewrites `$GROK_HOME/config.toml` with these
        // (crates/ah-agents/src/grok.rs), and one `[model.<id>]` table per
        // model it routes through the proxy, which is `model` here.
        "grok",
        &[
            &["ui", "permission_mode"],
            &["ui", "yolo"],
            &["hints", "project_picker_disabled"],
            &["endpoints"],
            &["model"],
            &["folder_trust"],
            &["cli", "auto_update"],
        ],
    ),
    (
        "antigravity-cli",
        &[
            &["trustedWorkspaces"],
            &["model"],
            &["enableTelemetry"],
            &["agentMode"],
        ],
    ),
    ("muse", &[&["schema_version"], &["endpoint_transport"]]),
    ("zcode", &[&["features", "mcp"], &["hooks", "enabled"]]),
    // `ah minimax-code` writes the `custom_provider` it routes through
    // (`minimax_code::AH_PROVIDER_ID`).
    ("minimax-code", &[&["custom_provider"]]),
];

/// The launcher-owned path of `agent` that `path` is equal to, under or
/// above, if any.
pub fn launcher_owned_path(agent: &str, path: &[String]) -> Option<&'static [&'static str]> {
    let owned = LAUNCHER_OWNED_NATIVE
        .iter()
        .find(|(owner, _)| *owner == agent)
        .map(|(_, paths)| *paths)
        .unwrap_or_default();
    owned.iter().copied().find(|owned| {
        let common = owned.len().min(path.len());
        owned[..common].iter().zip(&path[..common]).all(|(a, b)| a == b)
    })
}

/// A native path as the report and the consent key spell it: segments joined
/// with `.`, a segment holding a `.` (an Amp key) quoted.
pub fn dotted_native_path(path: &[String]) -> String {
    path.iter()
        .map(|segment| {
            if segment.contains('.') || segment.is_empty() {
                format!("\"{segment}\"")
            } else {
                segment.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(segments: &[&str]) -> Vec<String> {
        segments.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn equal_under_and_above_a_launcher_path_are_owned() {
        assert!(launcher_owned_path("claude", &path(&["apiKeyHelper"])).is_some());
        assert!(
            launcher_owned_path("codex", &path(&["model_providers", "x", "base_url"])).is_some()
        );
        // Above: a leaf replacing the whole `permissions` table.
        assert!(launcher_owned_path("claude", &path(&["permissions"])).is_some());
        assert!(launcher_owned_path("claude", &path(&["permissions", "allow"])).is_none());
        assert!(launcher_owned_path("claude", &path(&["language"])).is_none());
        assert!(launcher_owned_path("amp", &path(&["amp.url"])).is_some());
        assert!(launcher_owned_path("amp", &path(&["amp.showCosts"])).is_none());
        assert!(launcher_owned_path("nobody", &path(&["x"])).is_none());
    }

    #[test]
    fn dotted_paths_quote_flat_keys() {
        assert_eq!(dotted_native_path(&path(&["a", "b"])), "a.b");
        assert_eq!(
            dotted_native_path(&path(&["amp.showCosts"])),
            "\"amp.showCosts\""
        );
    }
}
