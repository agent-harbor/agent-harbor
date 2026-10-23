// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::AgentLaunchConfig;
use ah_domain_types::AgentSoftware;
use std::path::PathBuf;

/// Leave native model/provider selections to the owning CLI. Only inject the
/// shared policy when no native selection is present. Goose resolves its own
/// provider/model pair after credentials and environment have been assembled.
pub fn native_policy_model(agent: AgentSoftware, config: &AgentLaunchConfig) -> Option<String> {
    let native_env = |key: &str| {
        config
            .env_vars
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(key).ok())
            .filter(|v| !v.trim().is_empty())
    };
    if agent == AgentSoftware::Goose {
        if native_env("GOOSE_MODEL").is_some()
            || crate::goose::GooseAgent::native_setting(config, "GOOSE_MODEL").is_some()
        {
            return None;
        }
        let provider = crate::goose::GooseAgent::provider(config, false)?;
        return matches!(
            provider.as_str(),
            "openai" | "anthropic" | "google" | "gemini" | "xai" | "grok" | "openrouter"
        )
        .then(|| ah_domain_types::model_defaults::provider_model(&provider));
    }
    let (env_keys, paths): (&[&str], Vec<PathBuf>) = match agent {
        AgentSoftware::Codex => (
            &["CODEX_MODEL"],
            vec![
                native_env("CODEX_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| config.home_dir.join(".codex"))
                    .join("config.toml"),
            ],
        ),
        AgentSoftware::Claude => (
            &["ANTHROPIC_MODEL"],
            vec![config.home_dir.join(".claude/settings.json")],
        ),
        AgentSoftware::Gemini => (
            &["GEMINI_MODEL"],
            vec![config.home_dir.join(".gemini/settings.json")],
        ),
        AgentSoftware::Opencode => (
            &["OPENCODE_CONFIG_CONTENT", "OPENCODE_MODEL"],
            vec![
                config.working_dir.join("opencode.json"),
                config.working_dir.join("opencode.jsonc"),
                native_env("OPENCODE_CONFIG")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| config.home_dir.join(".config/opencode/opencode.json")),
                config.home_dir.join(".config/opencode/opencode.jsonc"),
                config
                    .home_dir
                    .join(ah_core::agent_paths::opencode_data_dir_relative())
                    .join("auth.json"),
            ]
            .into_iter()
            .chain(
                crate::opencode::config_paths()
                    .into_iter()
                    .chain(crate::opencode::state_paths())
                    .map(|path| config.home_dir.join(path)),
            )
            .collect(),
        ),
        AgentSoftware::Grok => (
            &["GROK_MODEL"],
            vec![
                native_env("GROK_HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| config.home_dir.join(".grok"))
                    .join("config.toml"),
            ],
        ),
        AgentSoftware::Qwen => (
            &["QWEN_MODEL", "OPENAI_MODEL"],
            vec![config.home_dir.join(".qwen/settings.json")],
        ),
        AgentSoftware::AntiGravity => (
            &["AGY_MODEL"],
            vec![config.home_dir.join(".gemini/antigravity-cli/settings.json")],
        ),
        AgentSoftware::Cursor | AgentSoftware::CursorCli => (
            &["CURSOR_MODEL"],
            vec![
                config.home_dir.join(".cursor/cli-config.json"),
                config.home_dir.join(".config/cursor/cli-config.json"),
            ],
        ),
        AgentSoftware::Copilot => (
            &["COPILOT_MODEL"],
            vec![config.home_dir.join(".copilot/config.json")],
        ),
        _ => (&[], vec![]),
    };
    if env_keys.iter().any(|key| native_env(key).is_some()) {
        return None;
    }
    let mut paths = paths;
    if config.copy_credentials {
        // The launcher's own home, whose configuration a launch that copies
        // credentials inherits. `resolve_effective_user_home`, not
        // `dirs::home_dir()`: on Windows the latter is the profile known
        // folder, which ignores `HOME` and `USERPROFILE`, so a launch (or a
        // test) that redirects its home would still have its model choice
        // decided by the real profile's configuration (see
        // `ah_core::user_home`).
        if let Some(home) = ah_core::resolve_effective_user_home() {
            let inherited: Vec<_> = paths
                .iter()
                .filter_map(|path| {
                    path.strip_prefix(&config.home_dir).ok().map(|relative| home.join(relative))
                })
                .collect();
            paths.extend(inherited);
        }
    }
    let mut opencode_providers = std::collections::BTreeSet::new();
    for path in paths {
        if path.exists() && std::fs::read_to_string(&path).is_err() {
            return None;
        }
        if let Ok(text) = std::fs::read_to_string(&path) {
            if agent == AgentSoftware::Opencode
                && path.file_name().is_some_and(|name| name == "auth.json")
            {
                // Credentials select a provider, not a model. Defer their policy
                // until every explicit config and remembered model was checked.
                let value: serde_json::Value = serde_json::from_str(&text).ok()?;
                opencode_providers.extend(value.as_object()?.keys().cloned());
                continue;
            }
            // Conservatively preserve custom provider/profile configuration as
            // well as models: AH cannot pair a policy model with an unknown API.
            let configured = if let Ok(value) = toml::from_str::<toml::Value>(&text) {
                ["model", "model_provider", "profile"]
                    .iter()
                    .any(|key| value.get(key).is_some())
            } else if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                ["model", "modelId", "provider"].iter().any(|key| value.get(key).is_some())
                    || (agent == AgentSoftware::Opencode
                        && ["recent", "favorite"].iter().any(|key| {
                            value
                                .get(key)
                                .and_then(serde_json::Value::as_array)
                                .is_some_and(|choices| !choices.is_empty())
                        }))
            } else {
                true
            };
            if configured {
                return None;
            }
        }
    }
    if !opencode_providers.is_empty() {
        if opencode_providers.len() == 1 {
            let provider = opencode_providers.first().unwrap();
            if matches!(provider.as_str(), "anthropic" | "openai" | "google" | "xai") {
                return Some(format!(
                    "{provider}/{}",
                    ah_domain_types::model_defaults::provider_model(provider)
                ));
            }
        }
        // A custom or ambiguous credential set belongs to native resolution.
        return None;
    }
    if agent == AgentSoftware::Opencode
        && native_env("ANTHROPIC_API_KEY").is_some()
        && native_env("OPENAI_API_KEY").is_none()
    {
        return Some(format!(
            "anthropic/{}",
            ah_domain_types::model_defaults::provider_model("anthropic")
        ));
    }
    let policy = ah_domain_types::model_defaults::agent_model(agent);
    if agent == AgentSoftware::Opencode {
        // OpenCode talks to many providers, and a `provider/model` it has no
        // credential for fails the launch ("Unexpected server error") where
        // OpenCode's own default would have run. So the policy model is passed
        // only when the provider it names has a credential OpenCode reads from
        // the environment; otherwise the choice stays native
        // (specs/Configuration.md §"Quality-first model defaults").
        return policy.filter(|model| {
            let provider = model.split_once('/').map_or(model.as_str(), |(provider, _)| provider);
            opencode_provider_env_keys(provider).iter().any(|key| native_env(key).is_some())
        });
    }
    policy
}

/// The environment variables OpenCode reads a provider's API key from.
///
/// OpenCode takes each provider's key variables from the models.dev catalog
/// (`env` of the provider entry, <https://models.dev/api.json>); these are
/// the providers Agent Harbor's policy can name for it. A provider not listed
/// here has no environment credential Agent Harbor can see, so its policy
/// model is never passed.
fn opencode_provider_env_keys(provider: &str) -> &'static [&'static str] {
    match provider {
        "openai" => &["OPENAI_API_KEY"],
        "anthropic" => &["ANTHROPIC_API_KEY"],
        "google" => &["GOOGLE_GENERATIVE_AI_API_KEY", "GEMINI_API_KEY"],
        "xai" => &["XAI_API_KEY"],
        "openrouter" => &["OPENROUTER_API_KEY"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{EnvVarGuard, HomeGuard};

    /// The launcher's native configuration that a credential-copying launch
    /// inherits is read from the home the launcher resolves (`HOME`, or the
    /// test override), on every platform: a Claude Code model chosen there
    /// is left to Claude Code, and an empty home gets the shared default.
    ///
    /// Fails on Windows if the home is resolved with `dirs::home_dir()`, which
    /// reads the real profile whatever `HOME` says: one of the two answers
    /// then comes from the developer's own `~/.claude/settings.json`.
    #[test]
    #[serial_test::serial(env)]
    fn the_inherited_configuration_is_read_from_the_launchers_resolved_home() {
        let _model = EnvVarGuard::remove("ANTHROPIC_MODEL");
        let agent_home = tempfile::tempdir().expect("agent home");
        let config = AgentLaunchConfig::new(agent_home.path()).copy_credentials(true);

        let configured = tempfile::tempdir().expect("launcher home with a model");
        let settings = configured.path().join(".claude/settings.json");
        std::fs::create_dir_all(settings.parent().expect("parent")).expect("mkdir");
        std::fs::write(&settings, r#"{"model":"fixture-model"}"#).expect("settings");
        {
            let _home = HomeGuard::new(configured.path());
            assert_eq!(
                native_policy_model(AgentSoftware::Claude, &config),
                None,
                "the model configured in the launcher's home is Claude Code's choice"
            );
        }

        let empty = tempfile::tempdir().expect("launcher home without configuration");
        let _home = HomeGuard::new(empty.path());
        assert_eq!(
            native_policy_model(AgentSoftware::Claude, &config),
            ah_domain_types::model_defaults::agent_model(AgentSoftware::Claude),
            "nothing configured in the launcher's home: the shared default applies"
        );
    }

    /// HL8: OpenCode with no native configuration gets the policy model only
    /// when it has a credential for the provider that model names. Without
    /// one, the launch carries no `--model` and OpenCode picks its own
    /// default; `openai/<model>` with no OpenAI key made the launch fail.
    ///
    /// Fails with the unconditional fallback restored (the first assertion
    /// gets `Some("openai/…")`).
    #[test]
    #[serial_test::serial(env)]
    fn opencode_policy_model_requires_matching_credential() {
        let _guards: Vec<EnvVarGuard> = [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GOOGLE_GENERATIVE_AI_API_KEY",
            "GEMINI_API_KEY",
            "XAI_API_KEY",
            "OPENROUTER_API_KEY",
            "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_CONTENT",
            "OPENCODE_MODEL",
            "AH_MODEL_DEFAULT_OPENROUTER",
            "AH_MODEL_DEFAULT_OPENAI",
        ]
        .into_iter()
        .map(EnvVarGuard::remove)
        .collect();
        let home = tempfile::tempdir().expect("agent home");
        let work = tempfile::tempdir().expect("working dir");
        let bare = AgentLaunchConfig::new(home.path())
            .working_dir(work.path())
            .copy_credentials(false);

        assert_eq!(
            native_policy_model(AgentSoftware::Opencode, &bare),
            None,
            "no native configuration and no provider credential: no policy model"
        );
        assert_eq!(
            native_policy_model(
                AgentSoftware::Opencode,
                &bare.clone().env("OPENAI_API_KEY", "   ")
            ),
            None,
            "a blank key is no credential"
        );
        assert_eq!(
            native_policy_model(
                AgentSoftware::Opencode,
                &bare.clone().env("XAI_API_KEY", "test-key-not-a-real-credential")
            ),
            None,
            "a credential for another provider does not license an `openai/` model"
        );

        let policy = ah_domain_types::model_defaults::agent_model(AgentSoftware::Opencode)
            .expect("OpenCode has a policy model");
        assert!(policy.starts_with("openai/"), "policy model: {policy}");
        assert_eq!(
            native_policy_model(
                AgentSoftware::Opencode,
                &bare.clone().env("OPENAI_API_KEY", "test-key-not-a-real-credential")
            ),
            Some(policy.clone()),
            "an OpenAI key in the launch environment admits the `openai/` policy model"
        );
        {
            let _process_key = EnvVarGuard::set("OPENAI_API_KEY", "test-key-not-a-real-credential");
            assert_eq!(
                native_policy_model(AgentSoftware::Opencode, &bare),
                Some(policy),
                "an inherited OpenAI key counts as well"
            );
        }

        // A deployment override that names another provider needs that
        // provider's key.
        let _override = EnvVarGuard::set("AH_MODEL_DEFAULT_OPENROUTER", "xai/fixture-model");
        assert_eq!(
            native_policy_model(
                AgentSoftware::Opencode,
                &bare.clone().env("OPENAI_API_KEY", "test-key-not-a-real-credential")
            ),
            None
        );
        assert_eq!(
            native_policy_model(
                AgentSoftware::Opencode,
                &bare.clone().env("XAI_API_KEY", "test-key-not-a-real-credential")
            ),
            Some("xai/fixture-model".to_string())
        );
    }
}
