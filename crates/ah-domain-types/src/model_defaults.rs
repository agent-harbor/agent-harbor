// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Quality-first model defaults. All launchers and orchestration fallbacks use
//! this policy; explicit user model selections always win. Environment overrides
//! are inherited by detached children and remote execution wrappers.
//!
//! Evidence and override instructions: `specs/Configuration.md`, Model defaults.

use crate::AgentSoftware;

/// Provider API defaults, verified against provider documentation 2026-10-12.
pub const OPENAI: &str = "gpt-6-astra";
/// Anthropic API model alias (the CLI also accepts the rolling `fable` alias).
pub const ANTHROPIC: &str = "claude-fable-5-1";
/// Native Claude Code rolling alias.
pub const CLAUDE: &str = "fable";
/// Google's current stable agentic coding model.
pub const GOOGLE: &str = "gemini-3.8-flash";
/// xAI's current flagship model.
pub const XAI: &str = "grok-4.7";
/// Qwen's flagship agent model.
pub const QWEN: &str = "qwen3.7-max";

/// Resolve a provider policy with a deployment/account override.
///
/// `AH_MODEL_DEFAULT_<PROVIDER>` overrides the built-in value. Empty variables
/// are treated as unset, consistent with the CLI's optional model flags.
pub fn provider_model(provider: &str) -> String {
    let (key, fallback) = match provider {
        "claude" => ("CLAUDE", CLAUDE),
        "anthropic" => ("ANTHROPIC", ANTHROPIC),
        "google" | "gemini" => ("GOOGLE", GOOGLE),
        "xai" | "grok" => ("XAI", XAI),
        "qwen" => ("QWEN", QWEN),
        "github" | "copilot" => ("GITHUB", OPENAI),
        "cursor" => ("CURSOR", OPENAI),
        "openrouter" => ("OPENROUTER", OPENAI),
        _ => ("OPENAI", OPENAI),
    };
    let configured = std::env::var(format!("AH_MODEL_DEFAULT_{key}"))
        .ok()
        .filter(|value| !value.trim().is_empty());
    configured.unwrap_or_else(|| {
        if provider == "openrouter" {
            format!("openai/{fallback}")
        } else {
            fallback.to_string()
        }
    })
}

/// The model an AH-owned launch selects when no model was explicitly requested.
/// Unknown/custom ACP commands require their own configured model.
pub fn agent_model(agent: AgentSoftware) -> Option<String> {
    let provider = match agent {
        AgentSoftware::Claude => "claude",
        AgentSoftware::Codex | AgentSoftware::Goose => "openai",
        AgentSoftware::Qwen => "qwen",
        AgentSoftware::Gemini | AgentSoftware::AntiGravity => "google",
        AgentSoftware::Grok => "xai",
        AgentSoftware::Copilot => "github",
        AgentSoftware::Cursor | AgentSoftware::CursorCli => "cursor",
        AgentSoftware::Opencode => "openrouter",
        _ => return None,
    };
    Some(provider_model(provider))
}

/// Resolve known ACP bridge executables without guessing the provider of a
/// custom command. Absolute executable paths are accepted.
pub fn acp_model(command: &crate::AcpLaunchCommand) -> Option<String> {
    let name = command.binary.file_stem()?.to_str()?;
    let agent = match name {
        "claude-code-acp" | "claude-agent-acp" => AgentSoftware::Claude,
        "codex-acp" | "codex" => AgentSoftware::Codex,
        "gemini" => AgentSoftware::Gemini,
        "opencode" | "opencode-local" => AgentSoftware::Opencode,
        "goose" => AgentSoftware::Goose,
        "grok" => AgentSoftware::Grok,
        "qwen" => AgentSoftware::Qwen,
        "copilot" => AgentSoftware::Copilot,
        "cursor-cli" => AgentSoftware::CursorCli,
        "agy" => AgentSoftware::AntiGravity,
        _ => return None,
    };
    agent_model(agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Inspect production default declarations, not historical fixtures or
    /// provider response examples. A new model default belongs in this module.
    #[test]
    fn default_model_ids_have_one_source_of_truth() {
        let log_path = std::env::temp_dir().join(format!(
            "default_model_ids_have_one_source_of_truth-{}.log",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(
            &log_path,
            "Running default_model_ids_have_one_source_of_truth\n",
        )
        .unwrap();
        fn production_items(items: &mut Vec<syn::Item>) {
            use quote::ToTokens;
            items.retain(|item| {
                let attrs = match item {
                    syn::Item::Fn(item) => &item.attrs,
                    syn::Item::Mod(item) => &item.attrs,
                    syn::Item::Impl(item) => &item.attrs,
                    syn::Item::Const(item) => &item.attrs,
                    syn::Item::Static(item) => &item.attrs,
                    syn::Item::Use(item) => &item.attrs,
                    syn::Item::Struct(item) => &item.attrs,
                    syn::Item::Enum(item) => &item.attrs,
                    syn::Item::Trait(item) => &item.attrs,
                    syn::Item::Type(item) => &item.attrs,
                    _ => return true,
                };
                !attrs.iter().any(|attr| {
                    attr.path().is_ident("test")
                        || (attr.path().is_ident("cfg")
                            && attr.meta.to_token_stream().to_string() == "cfg (test)")
                })
            });
            for item in items {
                if let syn::Item::Mod(module) = item {
                    if let Some((_, items)) = &mut module.content {
                        production_items(items);
                    }
                }
            }
        }
        fn visit(path: &std::path::Path, literal: &regex::Regex, violations: &mut Vec<String>) {
            use quote::ToTokens;
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|name| name == "tests" || name == "target") {
                        continue;
                    }
                    visit(&path, literal, violations);
                } else if path.extension().is_some_and(|extension| extension == "rs")
                    && path
                        != std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                            .join("src/model_defaults.rs")
                {
                    let source = std::fs::read_to_string(&path).unwrap();
                    if !literal.is_match(&source) {
                        continue;
                    }
                    let mut syntax = syn::parse_file(&source)
                        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                    production_items(&mut syntax.items);
                    let production = syntax.to_token_stream().to_string();
                    for found in literal.captures_iter(&production) {
                        violations.push(format!("{}: {}", path.display(), &found[1]));
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut violations = Vec::new();
        let literal = regex::Regex::new(r#"(?s)(?:default_model\s*:\s*|const\s+DEFAULT_\w*MODEL\w*\s*:\s*&\s*str\s*=\s*|\.\s*unwrap_or\s*\(\s*|\.\s*unwrap_or_else\s*\(\s*\|\s*\|\s*)"((?:gpt-|claude-|gemini-|grok-|qwen[0-9]|o[1-9]|fable|sonnet|haiku|opus)[^"]*)""#).unwrap();
        visit(root, &literal, &mut violations);
        // Reviewer templates are copied into user configurations. Omitting the
        // model there must retain this policy instead of installing a weak override.
        let template_literal = regex::Regex::new(r#"(?m)^model\s*=\s*"[^"]+""#).unwrap();
        let workspace = root.parent().unwrap();
        for dir in ["ah-lib/review-agents", "ah-lib/agents"] {
            for entry in std::fs::read_dir(workspace.join(dir)).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|ext| ext == "md") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    if template_literal.is_match(&source) {
                        violations.push(path.display().to_string());
                    }
                }
            }
        }
        assert!(
            violations.is_empty(),
            "scattered model defaults: {violations:#?}"
        );
    }

    #[test]
    fn known_acp_bridges_select_a_model_without_changing_custom_commands() {
        let log_path = std::env::temp_dir().join(format!(
            "known_acp_bridges_select_a_model_without_changing_custom_commands-{}.log",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(
            &log_path,
            "Running known_acp_bridges_select_a_model_without_changing_custom_commands\n",
        )
        .unwrap();
        for (command, provider) in [
            ("claude-code-acp", "claude"),
            ("claude-agent-acp", "claude"),
            ("codex-acp", "openai"),
        ] {
            let launch = crate::AcpLaunchCommand::from_command_string(command).unwrap();
            assert_eq!(acp_model(&launch), Some(provider_model(provider)));
        }
        assert_eq!(
            acp_model(&crate::AcpLaunchCommand::from_command_string("custom-bridge").unwrap()),
            None
        );
    }
}
