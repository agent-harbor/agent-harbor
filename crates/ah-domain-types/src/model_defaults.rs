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
/// Google's most capable general coding model (preview is intentional).
pub const GOOGLE: &str = "gemini-3.1-pro-preview";
/// AntiGravity CLI IDs include reasoning effort; API IDs are not interchangeable.
pub const ANTIGRAVITY: &str = "gemini-3.1-pro-high";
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
        "antigravity" => ("ANTIGRAVITY", ANTIGRAVITY),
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
        AgentSoftware::Codex => "openai",
        AgentSoftware::Goose => return None,
        AgentSoftware::Qwen => "qwen",
        AgentSoftware::Gemini => "google",
        AgentSoftware::AntiGravity => "antigravity",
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
    agent_model(acp_agent(command)?)
}

/// Identify a known bridge without assigning a model or provider override.
pub fn acp_agent(command: &crate::AcpLaunchCommand) -> Option<AgentSoftware> {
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
    Some(agent)
}

/// Historical IDs used only to render existing selections and emulate native
/// protocol enums. Launch fallbacks must use `provider_model` instead.
pub mod identifiers {
    pub const CLAUDE_3_5_HAIKU_20241022: &str = "claude-3-5-haiku-20241022";
    pub const CLAUDE_3_5_SONNET_20241022: &str = "claude-3-5-sonnet-20241022";
    pub const CLAUDE_HAIKU_4_5: &str = "claude-haiku-4.5";
    pub const CLAUDE_SONNET_4: &str = "claude-sonnet-4";
    pub const CLAUDE_SONNET_4_5: &str = "claude-sonnet-4.5";
    pub const FABLE: &str = "fable";
    pub const GEMINI_2_5_FLASH: &str = "gemini-2.5-flash";
    pub const GEMINI_2_5_FLASH_LITE: &str = "gemini-2.5-flash-lite";
    pub const GEMINI_2_5_PRO: &str = "gemini-2.5-pro";
    pub const GEMINI_3_PRO_PREVIEW: &str = "gemini-3-pro-preview";
    pub const GPT_5: &str = "gpt-5";
    pub const GPT_5_1: &str = "gpt-5.1";
    pub const GPT_5_1_CODEX: &str = "gpt-5.1-codex";
    pub const GPT_5_1_CODEX_HIGH: &str = "gpt-5.1-codex-high";
    pub const GPT_5_1_CODEX_LOW: &str = "gpt-5.1-codex-low";
    pub const GPT_5_1_CODEX_MAX: &str = "gpt-5.1-codex-max";
    pub const GPT_5_1_CODEX_MEDIUM: &str = "gpt-5.1-codex-medium";
    pub const GPT_5_1_CODEX_MINI: &str = "gpt-5.1-codex-mini";
    pub const GPT_5_2: &str = "gpt-5.2";
    pub const GPT_5_2_CODEX: &str = "gpt-5.2-codex";
    pub const GPT_5_3_CODEX: &str = "gpt-5.3-codex";
    pub const GPT_5_4: &str = "gpt-5.4";
    pub const GROK_BUILD: &str = "grok-build";
    pub const GROK_COMPOSER_2_5_FAST: &str = "grok-composer-2.5-fast";
    pub const HAIKU: &str = "haiku";
    pub const OPUS: &str = "opus";
    pub const SONNET: &str = "sonnet";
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
                    attr.path().segments.last().is_some_and(|segment| segment.ident == "test")
                        || (attr.path().is_ident("cfg")
                            && attr
                                .meta
                                .to_token_stream()
                                .to_string()
                                .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                                .any(|word| word == "test"))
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
            let attributes = regex::Regex::new(r#"#\s*!?\s*\[[^\]]*\]"#).unwrap();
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
                    // Attribute strings describe Cargo features and documentation,
                    // never model selections. Strip them before inspecting code.
                    let production = attributes.replace_all(&production, "");
                    for found in literal.captures_iter(&production) {
                        let relative = path
                            .strip_prefix(
                                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap(),
                            )
                            .unwrap();
                        // Explicit non-model/fixture exceptions; no launcher or
                        // provider defaults are exempted from the source audit.
                        let fixture = [
                            "ah-rest-server/src/test_harness/",
                            "ah-rest-mock-client/src/",
                            "ah-credentials-tests/src/",
                        ]
                        .iter()
                        .any(|prefix| relative.to_string_lossy().starts_with(prefix));
                        let non_model = matches!(
                            (relative.to_str().unwrap(), &found[1]),
                            ("ah-vault/src/device.rs", "fable")
                                | ("ah-config-types/src/command_execution.rs", "haiku")
                                | (
                                    "ah-scenario-format/src/agent_question/capabilities.rs",
                                    "grok-build"
                                )
                        );
                        // Executable, protocol capability, credential-kind and
                        // archive names share provider prefixes but are not models.
                        let protocol_identifier = matches!(
                            &found[1],
                            "claude-code"
                                | "claude-code-acp"
                                | "claude-agent-acp"
                                | "claude-code-20250219"
                                | "claude-session.tar.gz"
                                | "gemini-cli"
                                | "gemini-api-key"
                                | "gemini-session.tar.gz"
                                | "qwen-code"
                                | "qwen-session.tar.gz"
                                | "gpt-engineer"
                                | "grok-model"
                                | "claude-acp"
                                | "grok-session.tar.gz"
                                | "claude-stop-hook"
                                // Claude Code's `User-Agent` product token
                                // (`claude-cli/<version>`), which the monitor
                                // bootstrap reads the requesting agent's
                                // version from.
                                | "claude-cli"
                                // The `grok login` OIDC login shape a remote LLM
                                // proxy holds (`ah_credentials::held`), and the
                                // `shape` of its placeholder descriptor.
                                | "grok-oidc"
                                // Claude Code's claude.ai login shape a remote
                                // LLM proxy holds (decision Q40), and its
                                // placeholder descriptor's `shape`.
                                | "claude-ai-oauth"
                        ) || matches!(
                            (relative.to_str().unwrap(), &found[1]),
                            // Credential KINDS, one per provider, named for how
                            // the credential was obtained rather than for any
                            // model: the provider half merely matches a prefix
                            // this regex looks for.
                            ("ah-rest-server/src/credentials_provider.rs", "claude-minted")
                                | ("ah-rest-server/src/credentials_provider.rs", "gemini-minted")
                                | ("ah-rest-server/src/credentials_provider.rs", "grok-minted")
                                // The name of a config file Claude Code writes,
                                // which the session verifier reads.
                                | ("ah-agents/src/claude_code/session_verify.rs", "claude-config")
                                // The `model` field of a SYNTHETIC upstream
                                // response the scenario engine returns
                                // (`"object": "response"`): it echoes what a
                                // recorded OpenAI reply carried, not a default
                                // this product picks for anyone.
                                | ("llm-api-proxy/src/scenario/mod.rs", "gpt-4o")
                        );
                        if !fixture && !non_model && !protocol_identifier {
                            violations.push(format!("{}: {}", path.display(), &found[1]));
                        }
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut violations = Vec::new();
        let literal = regex::Regex::new(r#""((?:(?:(?:openai|anthropic|google|xai|openrouter|opencode)/)?(?:gpt-|claude-|gemini-|grok-|qwen(?:[0-9]|-)|o[1-9])[a-zA-Z0-9.\-]+|fable|sonnet|haiku|opus))""#).unwrap();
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
