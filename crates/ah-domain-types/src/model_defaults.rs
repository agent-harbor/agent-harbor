// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Built-in model names for the places where Agent Harbor itself calls a
//! provider or must display a name (proxy translation fallbacks, REST and voice
//! fallbacks, catalog labels). They are never injected into a native agent
//! launch: without a user request the agent chooses its own model. Environment
//! overrides are inherited by detached children and remote execution wrappers.
//!
//! Rule and scope: `specs/Model-Selection.md`.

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
/// Z.ai's current GLM coding model, the default family ZCode 4.0.0 ships
/// (`GLM-5.3`). ZCode has no `--model` flag, so Agent Harbor selects this in
/// the provider file it writes only when it must name a model for an
/// endpoint it routes ZCode to (specs/3rd-Party-Agents/Zai-ZCode.md).
pub const ZAI: &str = "glm-5.3";
/// MiniMax's current flagship coding model, MiniMax Code 0.7.x's default
/// (`MiniMax-M3`). Agent Harbor names it only in the `config.yaml` custom
/// provider it writes when it routes MiniMax Code to an endpoint without a
/// requested model (specs/3rd-Party-Agents/MiniMax-Code.md).
pub const MINIMAX: &str = identifiers::MINIMAX_M3;

/// The smallest current Claude model, for the one-token requests Agent
/// Harbor sends only to learn something about a Claude credential: the
/// account-limits quota probe of a setup-token account
/// (`ah_account_limits::probe`) and the organization probe of a minted token
/// (`ah_credentials::cdp_mint::probe_organization`). A probe spends the
/// account's quota and its answer is discarded, so it asks for the cheapest
/// model. It is never an agent's model and has no override
/// (`specs/Configuration.md`, Model defaults).
pub const ANTHROPIC_PROBE: &str = "claude-haiku-4-5";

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
        "zai" | "zcode" => ("ZAI", ZAI),
        "minimax" | "minimax-code" => ("MINIMAX", MINIMAX),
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

/// The built-in model name for an agent, for display and for AH-owned provider
/// calls. Not applied to native agent launches (specs/Model-Selection.md).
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
        AgentSoftware::Zcode => "zai",
        AgentSoftware::MinimaxCode => "minimax",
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
        "mcode" => AgentSoftware::MinimaxCode,
        "qwen" => AgentSoftware::Qwen,
        "copilot" => AgentSoftware::Copilot,
        "cursor-cli" => AgentSoftware::CursorCli,
        "agy" => AgentSoftware::AntiGravity,
        _ => return None,
    };
    Some(agent)
}

/// Historical IDs used only to render existing selections, emulate native
/// protocol enums, name the model family a provider's limit window is
/// scoped to (Claude's weekly `opus` and `sonnet` windows) and record what an
/// agent version's own built-in model catalog offers (the configuration
/// facet's `MODEL_CATALOGS` and `MODEL_CONTEXT_WINDOWS` in
/// `ah-scenario-format`, which transcribe each agent's code). Launch
/// fallbacks must use `provider_model` instead.
pub mod identifiers {
    pub const CLAUDE_3_5_HAIKU_20241022: &str = "claude-3-5-haiku-20241022";
    pub const CLAUDE_3_5_SONNET_20241022: &str = "claude-3-5-sonnet-20241022";
    pub const CLAUDE_FABLE_5_2: &str = "claude-fable-5-2";
    pub const CLAUDE_HAIKU_4_5: &str = "claude-haiku-4.5";
    pub const CLAUDE_HAIKU_5_5: &str = "claude-haiku-5-5";
    pub const CLAUDE_OPUS_5_5: &str = "claude-opus-5-5";
    pub const CLAUDE_OPUS_5_5_HIGH: &str = "claude-opus-5-5-high";
    pub const CLAUDE_OPUS_5_5_LOW: &str = "claude-opus-5-5-low";
    pub const CLAUDE_OPUS_5_5_MAX: &str = "claude-opus-5-5-max";
    pub const CLAUDE_OPUS_5_5_MEDIUM: &str = "claude-opus-5-5-medium";
    pub const CLAUDE_SONNET_4: &str = "claude-sonnet-4";
    pub const CLAUDE_SONNET_4_5: &str = "claude-sonnet-4.5";
    pub const CLAUDE_SONNET_5_5: &str = "claude-sonnet-5-5";
    pub const CLAUDE_SONNET_5_5_HIGH: &str = "claude-sonnet-5-5-high";
    pub const CLAUDE_SONNET_5_5_LOW: &str = "claude-sonnet-5-5-low";
    pub const CLAUDE_SONNET_5_5_MAX: &str = "claude-sonnet-5-5-max";
    pub const CLAUDE_SONNET_5_5_MEDIUM: &str = "claude-sonnet-5-5-medium";
    pub const CODEX_AUTO_REVIEW: &str = "codex-auto-review";
    pub const FABLE: &str = "fable";
    pub const GEMINI_2_5_FLASH: &str = "gemini-2.5-flash";
    pub const GEMINI_2_5_FLASH_LITE: &str = "gemini-2.5-flash-lite";
    pub const GEMINI_2_5_PRO: &str = "gemini-2.5-pro";
    pub const GEMINI_3_1_FLASH_LITE: &str = "gemini-3.1-flash-lite";
    pub const GEMINI_3_1_PRO_HIGH: &str = "gemini-3.1-pro-high";
    pub const GEMINI_3_1_PRO_LOW: &str = "gemini-3.1-pro-low";
    pub const GEMINI_3_1_PRO_PREVIEW: &str = "gemini-3.1-pro-preview";
    pub const GEMINI_3_1_PRO_PREVIEW_CUSTOMTOOLS: &str = "gemini-3.1-pro-preview-customtools";
    pub const GEMINI_3_5_FLASH: &str = "gemini-3.5-flash";
    pub const GEMINI_3_5_FLASH_LITE: &str = "gemini-3.5-flash-lite";
    pub const GEMINI_3_5_FLASH_LOW: &str = "gemini-3.5-flash-low";
    pub const GEMINI_3_6_FLASH_HIGH: &str = "gemini-3.6-flash-high";
    pub const GEMINI_3_6_FLASH_LOW: &str = "gemini-3.6-flash-low";
    pub const GEMINI_3_6_FLASH_MEDIUM: &str = "gemini-3.6-flash-medium";
    pub const GEMINI_3_7_FLASH_HIGH: &str = "gemini-3.7-flash-high";
    pub const GEMINI_3_7_FLASH_LOW: &str = "gemini-3.7-flash-low";
    pub const GEMINI_3_7_FLASH_MEDIUM: &str = "gemini-3.7-flash-medium";
    pub const GEMINI_3_8_FLASH: &str = "gemini-3.8-flash";
    pub const GEMINI_3_8_FLASH_HIGH: &str = "gemini-3.8-flash-high";
    pub const GEMINI_3_8_FLASH_LOW: &str = "gemini-3.8-flash-low";
    pub const GEMINI_3_8_FLASH_MEDIUM: &str = "gemini-3.8-flash-medium";
    pub const GEMINI_3_FLASH: &str = "gemini-3-flash";
    pub const GEMINI_3_FLASH_PREVIEW: &str = "gemini-3-flash-preview";
    pub const GEMINI_3_PRO_PREVIEW: &str = "gemini-3-pro-preview";
    pub const GEMINI_4_ARGON_HIGH: &str = "gemini-4-argon-high";
    pub const GEMINI_4_ARGON_LOW: &str = "gemini-4-argon-low";
    pub const GEMINI_4_ARGON_MEDIUM: &str = "gemini-4-argon-medium";
    pub const GEMINI_4_CARBON_HIGH: &str = "gemini-4-carbon-high";
    pub const GEMINI_4_CARBON_LOW: &str = "gemini-4-carbon-low";
    pub const GEMINI_4_CARBON_MEDIUM: &str = "gemini-4-carbon-medium";
    pub const GEMINI_4_HYDROGEN_HIGH: &str = "gemini-4-hydrogen-high";
    pub const GEMINI_4_HYDROGEN_LOW: &str = "gemini-4-hydrogen-low";
    pub const GEMINI_4_HYDROGEN_MEDIUM: &str = "gemini-4-hydrogen-medium";
    pub const GEMINI_4_HYDROGEN_XHIGH: &str = "gemini-4-hydrogen-xhigh";
    pub const GEMINI_4_NEON_HIGH: &str = "gemini-4-neon-high";
    pub const GEMINI_4_NEON_LOW: &str = "gemini-4-neon-low";
    pub const GEMINI_4_NEON_MEDIUM: &str = "gemini-4-neon-medium";
    pub const GEMINI_4_NEON_XHIGH: &str = "gemini-4-neon-xhigh";
    pub const GEMMA_4_26B_A4B_IT: &str = "gemma-4-26b-a4b-it";
    pub const GEMMA_4_31B_IT: &str = "gemma-4-31b-it";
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
    pub const GPT_5_4_MINI: &str = "gpt-5.4-mini";
    pub const GPT_5_5: &str = "gpt-5.5";
    pub const GPT_5_6_LUNA: &str = "gpt-5.6-luna";
    pub const GPT_5_6_SOL: &str = "gpt-5.6-sol";
    pub const GPT_5_6_TERRA: &str = "gpt-5.6-terra";
    pub const GPT_6_1_SOL: &str = "gpt-6.1-sol";
    pub const GPT_6_1_TERRA: &str = "gpt-6.1-terra";
    pub const GPT_6_2_ASTRA: &str = "gpt-6.2-astra";
    pub const GPT_6_2_SOL: &str = "gpt-6.2-sol";
    pub const GPT_6_ASTRA: &str = "gpt-6-astra";
    pub const GPT_6_LUNA: &str = "gpt-6-luna";
    pub const GPT_6_SOL: &str = "gpt-6-sol";
    pub const GPT_DAYBREAK_BLUE_LATEST: &str = "gpt-daybreak-blue-latest";
    pub const GPT_DAYBREAK_RED_LATEST: &str = "gpt-daybreak-red-latest";
    pub const GROK_BUILD: &str = "grok-build";
    pub const GROK_COMPOSER_2_5_FAST: &str = "grok-composer-2.5-fast";
    pub const HAIKU: &str = "haiku";
    /// MiniMax Code 0.7.6 offers these two over ACP (`session/new` model
    /// option), each also in a `#thinking` variant.
    pub const MINIMAX_M3: &str = "MiniMax-M3";
    pub const MINIMAX_M3_1_FLASH: &str = "MiniMax-M3.1-Flash";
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
        /// Whether a `cfg` predicate holds only when `test` does, so that
        /// what it gates is test code: `test` itself, an `all(..)` with such
        /// a member, an `any(..)` of such members only. `not(test)` and
        /// `feature = "test-support"` gate code that builds without `test`,
        /// so they are not
        /// (<https://doc.rust-lang.org/reference/conditional-compilation.html>).
        fn requires_test(predicate: &syn::Meta) -> bool {
            use syn::punctuated::Punctuated;
            match predicate {
                syn::Meta::Path(path) => path.is_ident("test"),
                syn::Meta::List(list) => {
                    let Ok(members) = list
                        .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
                    else {
                        return false;
                    };
                    if list.path.is_ident("all") {
                        members.iter().any(requires_test)
                    } else if list.path.is_ident("any") {
                        !members.is_empty() && members.iter().all(requires_test)
                    } else {
                        false
                    }
                }
                syn::Meta::NameValue(_) => false,
            }
        }
        /// Whether `attrs` mark their item as test code: a test function
        /// (`#[test]`, `#[tokio::test]`) or an item under a `cfg` that
        /// [`requires_test`].
        fn test_only(attrs: &[syn::Attribute]) -> bool {
            attrs.iter().any(|attr| {
                attr.path().segments.last().is_some_and(|segment| segment.ident == "test")
                    || (attr.path().is_ident("cfg")
                        && attr.parse_args::<syn::Meta>().is_ok_and(|cfg| requires_test(&cfg)))
            })
        }
        fn production_items(items: &mut Vec<syn::Item>) {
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
                !test_only(attrs)
            });
            for item in items {
                if let syn::Item::Mod(module) = item {
                    if let Some((_, items)) = &mut module.content {
                        production_items(items);
                    }
                }
            }
        }
        /// Every `.rs` file under `path` that `visit` inspects.
        fn source_files(path: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(path).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|name| name == "tests" || name == "target") {
                        continue;
                    }
                    source_files(&path, files);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    files.push(path);
                }
            }
        }
        /// The files of the out-of-line modules `files` declare under a
        /// `test` cfg (`#[cfg(test)] #[path = "x_tests.rs"] mod tests;`, or
        /// `#[cfg(test)] mod tests;` and its `tests.rs`): test code, like the
        /// inline test items `production_items` drops, although nothing in
        /// the file itself says so.
        /// The out-of-line test modules, and the files whose text contains
        /// `literal` at all.
        ///
        /// Both come out of ONE read per file, which is the point. This used
        /// to be two functions reading the tree independently: this one to
        /// find the test modules, then `visit` to re-read every file and
        /// regex it. The tree is 4946 `.rs` files and 145 MB, so the second
        /// read was 145 MB of pure waste plus a `canonicalize` per file, and
        /// on 2026-10-30's `Rust tests | x86_64-linux` the test went
        /// `SLOW [> 30s]` and then out at nextest's 60s having printed
        /// nothing. `586a77cf83` introduced that when it split the single
        /// pass in two; the split was right (the test-module set has to be
        /// complete before any file is judged) and doing the reading twice
        /// was not.
        ///
        /// Only the paths are kept, never the sources: 145 MB of cached text
        /// would trade the time back for memory. The few files that match
        /// `literal` are re-read in the second pass, and there are a handful.
        fn test_module_files(
            files: &[std::path::PathBuf],
            literal: &regex::Regex,
            candidates: &mut Vec<std::path::PathBuf>,
        ) -> std::collections::HashSet<std::path::PathBuf> {
            // An attributed out-of-line declaration; `syn` then reads it.
            let declaration = regex::Regex::new(
                r#"(?:#\s*\[[^\]]*\]\s*)+(?:pub(?:\([^)]*\))?\s+)?mod\s+[A-Za-z_][A-Za-z0-9_]*\s*;"#,
            )
            .unwrap();
            let mut modules = Vec::new();
            for file in files {
                let source = std::fs::read_to_string(file).unwrap();
                // Decided here, while the source is in hand, so the second
                // pass reads only what it can possibly report on.
                if literal.is_match(&source) {
                    candidates.push(file.clone());
                }
                if !source.contains("cfg(") {
                    continue;
                }
                let dir = file.parent().unwrap();
                let stem = file.file_stem().unwrap().to_string_lossy();
                for found in declaration.find_iter(&source) {
                    let Ok(module) = syn::parse_str::<syn::ItemMod>(found.as_str()) else {
                        continue;
                    };
                    if !test_only(&module.attrs) {
                        continue;
                    }
                    let name = module.ident.to_string();
                    let path = module.attrs.iter().find_map(|attr| match &attr.meta {
                        syn::Meta::NameValue(pair) if pair.path.is_ident("path") => {
                            match &pair.value {
                                syn::Expr::Lit(syn::ExprLit {
                                    lit: syn::Lit::Str(path),
                                    ..
                                }) => Some(path.value()),
                                _ => None,
                            }
                        }
                        _ => None,
                    });
                    if let Some(path) = path {
                        // Relative to the declaring file's directory.
                        modules.push(dir.join(path));
                    } else {
                        // A `mod.rs`, `lib.rs` or `main.rs` owns its
                        // directory; any other file a directory of its name.
                        let owner = if matches!(stem.as_ref(), "mod" | "lib" | "main") {
                            dir.to_path_buf()
                        } else {
                            dir.join(stem.as_ref())
                        };
                        modules.push(owner.join(format!("{name}.rs")));
                        modules.push(owner.join(&name).join("mod.rs"));
                    }
                }
            }
            modules.into_iter().filter_map(|module| module.canonicalize().ok()).collect()
        }
        fn visit(
            files: &[std::path::PathBuf],
            test_modules: &std::collections::HashSet<std::path::PathBuf>,
            literal: &regex::Regex,
            violations: &mut Vec<String>,
        ) {
            use quote::ToTokens;
            let attributes = regex::Regex::new(r#"#\s*!?\s*\[[^\]]*\]"#).unwrap();
            for path in files {
                if path
                    == &std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("src/model_defaults.rs")
                    || path.canonicalize().is_ok_and(|path| test_modules.contains(&path))
                {
                    continue;
                }
                // Read once more, for the few files `literal` matched. The
                // match itself was decided in `test_module_files`.
                let source = std::fs::read_to_string(path).unwrap();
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
                        // The hermetic stand-in of the providers' usage
                        // APIs and pages, whose bodies name the models
                        // the real ones report on.
                        "ah-cred-test-server/src/",
                        // The stand-in agent's warm-up requests, which
                        // name placeholder models a test server reads.
                        "mock-agent/src/bin/mock-agent-usage.rs",
                        // The capture tests' stand-in agent client, whose one
                        // request names a placeholder model a test server reads.
                        "ah-command-trace-e2e-tests/src/bin/proxied_http_client.rs",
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
                            // Plan names of the plan-cost priors (`PLAN_MAPPINGS`' `plan`).
                            | (
                                "ah-llm-cost/src/plan_priors.rs",
                                "claude-pro" | "claude-max" | "claude-ultra"
                            )
                            // `model_class`'s class keys, which it also matches model ids by.
                            | (
                                "ah-llm-cost/src/plan_worth.rs",
                                "opus" | "sonnet" | "gemini-pro" | "grok-build"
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
                                // `StateSource::ClaudeTaskLedger`'s name
                                // on the wire (`ah-agent-activity`), beside
                                // `turn-end-hook`: a state source, not a model.
                                | "claude-task-ledger"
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
                                // The manager agent's default model. It is a
                                // literal here and not
                                // `identifiers::OPUS` -- the same string --
                                // because `config-core/build.rs` includes this
                                // very file with
                                // `#[path = "../ah-config-types/src/manager.rs"]`,
                                // and a build script resolves only
                                // `[build-dependencies]`, which for `config-core`
                                // is schemars + serde + serde_json by design.
                                // Referring to `ah-domain-types` there fails to
                                // compile (E0433), and adding it as a build
                                // dependency would pull a crate with its own
                                // build script and clap/regex/schemars/semver
                                // into every build-script compile of
                                // `config-core`. The literal is load-bearing.
                                | ("ah-config-types/src/manager.rs", "opus")
                                // The name prefix of the secure-storage
                                // directories a held Claude Code login runs
                                // with.
                                | (
                                    "ah-cli/src/agent/remote_llm_proxy/held_placeholder.rs",
                                    "claude-login-"
                                )
                                // The Gemini CLI Google-login and Qwen Code
                                // API-key shapes of a held placeholder
                                // descriptor: credential shapes, not models.
                                | ("ah-credentials/src/held_placeholder.rs", "gemini-google")
                                | ("ah-credentials/src/held_placeholder.rs", "qwen-key")
                                // The Claude subscription-token shape of a held
                                // placeholder descriptor, beside the two above:
                                // a `#[serde(rename)]` discriminant naming how
                                // the credential was obtained, not a model.
                                | (
                                    "ah-credentials/src/held_placeholder.rs",
                                    "claude-oauth-token"
                                )
                                // `--remote-proxy-credential-shim-layout`
                                // values, parsed and printed by `parse_layout`
                                // and `layout_arg`: they name where on a device
                                // the shim lays an agent's config out, one
                                // layout per agent, and this regex matches them
                                // only on the provider prefix.
                                | ("llm-api-proxy/src/remote/shim_link.rs", "grok-home")
                                | (
                                    "llm-api-proxy/src/remote/shim_link.rs",
                                    "claude-secure-storage"
                                )
                                // The provider name its ACP `initialize` advertises.
                                | ("ah-provider-acp/src/claude_web.rs", "claude-web")
                                // The session commands directory Claude Code reads (`--add-dir`).
                                | ("ah-agents/src/agent_config/commands.rs", "claude-add-dir")
                                // The session language-server plugin directory (`--plugin-dir`).
                                | ("ah-agents/src/agent_config/lsp.rs", "claude-lsp-plugin")
                                // The session policy directories Gemini CLI reads (`--policy`).
                                | (
                                    "ah-agents/src/agent_config/permissions.rs",
                                    "gemini-policies" | "gemini-allow-policies"
                                )
                                // The session file `GEMINI_CLI_SYSTEM_SETTINGS_PATH` names.
                                | (
                                    "ah-agents/src/agent_config/session_settings.rs",
                                    "gemini-system-settings.json"
                                )
                    );
                    if !fixture && !non_model && !protocol_identifier {
                        violations.push(format!("{}: {}", path.display(), &found[1]));
                    }
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut violations = Vec::new();
        let mut files = Vec::new();
        source_files(root, &mut files);
        let literal = regex::Regex::new(r#""((?:(?:(?:openai|anthropic|google|xai|openrouter|opencode)/)?(?:gpt-|claude-|gemini-|grok-|qwen(?:[0-9]|-)|o[1-9])[a-zA-Z0-9.\-]+|fable|sonnet|haiku|opus))""#).unwrap();
        let mut candidates = Vec::new();
        let test_modules = test_module_files(&files, &literal, &mut candidates);
        visit(&candidates, &test_modules, &literal, &mut violations);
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
