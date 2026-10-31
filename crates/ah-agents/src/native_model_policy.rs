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
        // agy reads `settings.json` from its app data directory, which the
        // last `--app_data_dir` of the launch selects (`.gemini/<value>`;
        // `.gemini/antigravity-cli` without one). The dotfiles `ai` passes
        // `--app_data_dir=antigravity`, so a model chosen only in
        // `~/.gemini/antigravity/settings.json` is agy's native choice and
        // must not be displaced (specs/Configuration.md §"Quality-first model
        // defaults"). A value agy refuses (absolute, or leaving `HOME`) names
        // no settings: agy does not start, so no native choice exists.
        AgentSoftware::AntiGravity => (
            &["AGY_MODEL"],
            match crate::antigravity::selected_data_root(&config.passthrough_args) {
                crate::antigravity::AgyAppDataDir::UnderHome(dir) => {
                    vec![config.home_dir.join(dir).join("settings.json")]
                }
                crate::antigravity::AgyAppDataDir::Absolute
                | crate::antigravity::AgyAppDataDir::OutsideHome => vec![],
            },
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
    if agent == AgentSoftware::Opencode {
        // `OPENCODE_AUTH_CONTENT` is OpenCode's whole `auth.json` when set (a
        // host-home launch of a stored account carries it), so its providers
        // replace those of the file.
        if let Some(content) = native_env(crate::opencode::AUTH_CONTENT_ENV) {
            let value: serde_json::Value = serde_json::from_str(&content).ok()?;
            opencode_providers.extend(value.as_object()?.keys().cloned());
            paths.retain(|path| path.file_name().is_none_or(|name| name != "auth.json"));
        }
    }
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
            crate::opencode::provider_env_keys(provider)
                .iter()
                .any(|key| native_env(key).is_some())
        });
    }
    policy
}

/// The model a launch of OpenCode passes when the remote LLM proxy has
/// already selected the session's account and that account serves OpenCode
/// through `provider` (an OpenCode provider id: `openai` for a held ChatGPT
/// login, `xai` for a held SuperGrok login, `opencode` for a Zen key, …;
/// decision Q106 of `specs/Remote-LLM-Proxy-Held-Logins.md`).
///
/// The proxy presents the account only on its own provider's hosts, so a
/// model of any other provider is refused. OpenCode's own choice does not
/// follow the account: it takes its configured `model`, else the first entry
/// of its `model.json` recents that has a usable provider, else a model of
/// the first usable provider in its catalogue order, and the OpenCode Zen
/// provider is usable without a key (its free models). A configured or
/// remembered Zen model, or a catalogue listing Zen first, sends the turn to
/// `opencode.ai`. Hence:
///
/// - `None` (OpenCode's own choice stands) when the model OpenCode would
///   choose already belongs to `provider`: the effective `model` of its
///   configuration (`OPENCODE_CONFIG_CONTENT`, the working directory's
///   `opencode.json(c)`, `OPENCODE_CONFIG`, the global files), else the
///   first `model.json` recent whose provider is `provider` or the always
///   usable Zen;
/// - `None` too when Agent Harbor has no policy model for `provider` (the
///   OpenCode Zen and Go gateways, Copilot), whose choice stays OpenCode's;
/// - otherwise `<provider>/<policy model>`
///   ([`ah_domain_types::model_defaults::provider_model`]).
///
/// The caller handles an explicit model first (Agent Harbor's `--model`, or
/// `--model` / `-m` after `--`): those are the operator's word and are never
/// replaced. Platform-independent: OpenCode resolves the same XDG paths
/// (`~/.config`, `~/.local/state`) on macOS as on Linux.
pub fn opencode_model_for_provider(config: &AgentLaunchConfig, provider: &str) -> Option<String> {
    let pinned = opencode_policy_model_for_provider(provider)?;
    match opencode_native_choice(config, provider) {
        Some(native) if model_provider(&native) == provider => None,
        _ => Some(pinned),
    }
}

/// `<provider>/<policy model>` for the OpenCode providers Agent Harbor has a
/// policy model for; `None` for the gateways and Copilot.
fn opencode_policy_model_for_provider(provider: &str) -> Option<String> {
    matches!(provider, "openai" | "anthropic" | "google" | "xai").then(|| {
        format!(
            "{provider}/{}",
            ah_domain_types::model_defaults::provider_model(provider)
        )
    })
}

/// The provider part of an OpenCode `provider/model` id.
fn model_provider(model: &str) -> &str {
    model.split_once('/').map_or(model, |(provider, _)| provider)
}

/// The model OpenCode would choose on its own for a session whose account
/// serves `provider` (see [`opencode_model_for_provider`]), as far as its
/// files say: the effective configured `model`, else the first usable
/// recent. `None` when neither names one.
fn opencode_native_choice(config: &AgentLaunchConfig, provider: &str) -> Option<String> {
    let env = |key: &str| {
        config
            .env_vars
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(key).ok())
            .filter(|v| !v.trim().is_empty())
    };
    // OpenCode's XDG directories: the launch's home for an isolated home
    // (the adapter sets them there), else the caller's XDG variables.
    let xdg = |var: &str, default: &str| -> PathBuf {
        if config.uses_isolated_home() {
            config.home_dir.join(default)
        } else {
            env(var).map(PathBuf::from).unwrap_or_else(|| config.home_dir.join(default))
        }
    };
    let model_of = |value: &serde_json::Value| {
        value
            .get("model")
            .and_then(serde_json::Value::as_str)
            .filter(|model| !model.trim().is_empty())
            .map(str::to_string)
    };
    // Highest precedence first (OpenCode merges these, later sources over
    // earlier ones: global, `OPENCODE_CONFIG`, project, inline content).
    if let Some(model) = env("OPENCODE_CONFIG_CONTENT")
        .and_then(|content| parse_jsonc(&content))
        .as_ref()
        .and_then(model_of)
    {
        return Some(model);
    }
    let config_dir = xdg("XDG_CONFIG_HOME", ".config").join("opencode");
    let mut files = vec![
        config.working_dir.join("opencode.jsonc"),
        config.working_dir.join("opencode.json"),
    ];
    files.extend(env("OPENCODE_CONFIG").map(PathBuf::from));
    files.extend(
        ["opencode.jsonc", "opencode.json", "config.json"].map(|name| config_dir.join(name)),
    );
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        if let Some(model) = parse_jsonc(&text).as_ref().and_then(model_of) {
            return Some(model);
        }
    }
    // The recents OpenCode falls back to; only entries whose provider the
    // session can use are candidates: the account's own and the keyless Zen.
    let state = xdg("XDG_STATE_HOME", ".local/state").join("opencode/model.json");
    let recent = std::fs::read_to_string(state).ok().and_then(|text| parse_jsonc(&text))?;
    recent.get("recent")?.as_array()?.iter().find_map(|entry| {
        let entry_provider = entry.get("providerID")?.as_str()?;
        let model = entry.get("modelID")?.as_str()?;
        (entry_provider == provider || entry_provider == "opencode")
            .then(|| format!("{entry_provider}/{model}"))
    })
}

/// Parse OpenCode's JSONC (JSON with `//` and `/* */` comments and trailing
/// commas, <https://opencode.ai/docs/config/>). `None` when it is not valid
/// even then.
fn parse_jsonc(text: &str) -> Option<serde_json::Value> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = '\0';
                for skipped in chars.by_ref() {
                    if previous == '*' && skipped == '/' {
                        break;
                    }
                    previous = skipped;
                }
                out.push(' ');
            }
            (',', _) => {
                // A trailing comma: the next significant character closes.
                let next = chars.clone().find(|next| !next.is_whitespace());
                if !matches!(next, Some('}' | ']')) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    serde_json::from_str(&out).ok()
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

    /// The variables the OpenCode provider-model tests control.
    fn opencode_provider_env_guards() -> Vec<EnvVarGuard> {
        [
            "OPENCODE_CONFIG_CONTENT",
            "OPENCODE_CONFIG",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "AH_MODEL_DEFAULT_OPENAI",
            "AH_MODEL_DEFAULT_XAI",
        ]
        .into_iter()
        .map(EnvVarGuard::remove)
        .collect()
    }

    /// Write `contents` to `path`, creating its parents.
    fn write(path: &std::path::Path, contents: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    /// UXFIX 8 / Q106: a remote-mode OpenCode whose account is a held ChatGPT
    /// login runs an `openai/` model on a fresh configuration, a held
    /// SuperGrok login an `xai/` one; the gateways and Copilot, which have no
    /// policy model, keep OpenCode's own choice. Not platform-gated: OpenCode
    /// resolves the same `~/.config` and `~/.local/state` paths on macOS as on
    /// Linux, and this runs on every platform's CI.
    ///
    /// Fails with the env-keyed policy (`native_policy_model`) in its place:
    /// with no `OPENAI_API_KEY` exported (the macOS host of UXFIX 8) it
    /// returns `None`, and the choice is left to OpenCode.
    #[test]
    #[serial_test::serial(env)]
    fn opencode_on_a_fresh_configuration_runs_the_selected_accounts_provider() {
        let _guards = opencode_provider_env_guards();
        let _key = EnvVarGuard::remove("OPENAI_API_KEY");
        let home = tempfile::tempdir().expect("agent home");
        let work = tempfile::tempdir().expect("working dir");
        let config = AgentLaunchConfig::new(home.path()).working_dir(work.path());

        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            Some(format!(
                "openai/{}",
                ah_domain_types::model_defaults::provider_model("openai")
            ))
        );
        assert_eq!(
            opencode_model_for_provider(&config, "xai"),
            Some(format!(
                "xai/{}",
                ah_domain_types::model_defaults::provider_model("xai")
            ))
        );
        for gateway in ["opencode", "opencode-go", "github-copilot"] {
            assert_eq!(
                opencode_model_for_provider(&config, gateway),
                None,
                "{gateway}"
            );
        }
        // The host-home case (`ai --ah-lite`): the caller's own, empty home.
        let _home = HomeGuard::new(home.path());
        assert!(
            !config.uses_isolated_home(),
            "the test home is the caller's own"
        );
        assert_eq!(
            opencode_model_for_provider(&config, "openai").as_deref(),
            Some(
                format!(
                    "openai/{}",
                    ah_domain_types::model_defaults::provider_model("openai")
                )
                .as_str()
            )
        );
    }

    /// Q106: a model OpenCode would choose on its own stands when it is on the
    /// selected account's provider, and is replaced otherwise: the effective
    /// configured `model` (inline content over the project's file over the
    /// global JSONC file), else the first recent whose provider the session
    /// can use (the account's own or the keyless Zen).
    #[test]
    #[serial_test::serial(env)]
    fn opencode_keeps_a_native_model_only_on_the_selected_provider() {
        let _guards = opencode_provider_env_guards();
        let home = tempfile::tempdir().expect("caller home");
        let work = tempfile::tempdir().expect("working dir");
        let _home = HomeGuard::new(home.path());
        let config = AgentLaunchConfig::new(home.path()).working_dir(work.path());
        let pinned = Some(format!(
            "openai/{}",
            ah_domain_types::model_defaults::provider_model("openai")
        ));
        let recents = home.path().join(".local/state/opencode/model.json");
        let global = home.path().join(".config/opencode/opencode.jsonc");

        // Recents: the first usable entry decides.
        write(
            &recents,
            r#"{"recent":[{"providerID":"opencode","modelID":"big-pickle"},{"providerID":"openai","modelID":"gpt-5.4"}]}"#,
        );
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            pinned,
            "Zen first"
        );
        write(
            &recents,
            r#"{"recent":[{"providerID":"anthropic","modelID":"x"},{"providerID":"openai","modelID":"gpt-5.4"}]}"#,
        );
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            None,
            "an unusable provider is skipped, as OpenCode skips it"
        );

        // A configured model outranks the recents.
        write(
            &global,
            "{\n  // the operator's choice\n  \"model\": \"opencode/big-pickle\",\n}\n",
        );
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            pinned,
            "Zen configured"
        );
        write(
            &global,
            "{\n  /* the operator's choice */ \"model\": \"openai/gpt-5.4\", \"x\": \"a//b\",\n}\n",
        );
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            None,
            "OpenAI configured"
        );

        // The project's file outranks the global one.
        write(
            &work.path().join("opencode.json"),
            r#"{"model":"anthropic/x"}"#,
        );
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            pinned,
            "project file"
        );
        // Inline content outranks every file.
        let _content = EnvVarGuard::set("OPENCODE_CONFIG_CONTENT", r#"{"model":"openai/gpt-5.4"}"#);
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            None,
            "inline content"
        );
        let inline = config.clone().env("OPENCODE_CONFIG_CONTENT", r#"{"model":"opencode/x"}"#);
        assert_eq!(
            opencode_model_for_provider(&inline, "openai"),
            pinned,
            "the launch's own content wins over the process's"
        );

        // `XDG_STATE_HOME` and `XDG_CONFIG_HOME` move OpenCode's files for a
        // host-home launch.
        drop(_content);
        std::fs::remove_file(work.path().join("opencode.json")).expect("rm");
        let xdg = tempfile::tempdir().expect("xdg");
        let _config_home = EnvVarGuard::set("XDG_CONFIG_HOME", xdg.path().join("config"));
        let _state_home = EnvVarGuard::set("XDG_STATE_HOME", xdg.path().join("state"));
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            pinned,
            "the files under HOME are not the ones OpenCode reads"
        );
        write(
            &xdg.path().join("state/opencode/model.json"),
            r#"{"recent":[{"providerID":"openai","modelID":"gpt-5.4"}]}"#,
        );
        assert_eq!(
            opencode_model_for_provider(&config, "openai"),
            None,
            "XDG state"
        );
    }

    /// FC4: agy reads `settings.json` from the app data directory the last
    /// `--app_data_dir` selects, so a model set only there is agy's native
    /// choice and the policy `--model` is withheld; with no model anywhere the
    /// policy applies; and only the last `--app_data_dir` counts, as for agy.
    /// Every home here is a temporary directory and `copy_credentials` is off,
    /// so the developer's own `~/.gemini` is never read.
    ///
    /// Fails with the check reading only `.gemini/antigravity-cli` (the first
    /// assertion gets the policy model).
    #[test]
    #[serial_test::serial(env)]
    fn antigravity_reads_the_settings_of_the_selected_app_data_dir() {
        let _guards: Vec<EnvVarGuard> = ["AGY_MODEL", "AH_MODEL_DEFAULT_ANTIGRAVITY"]
            .into_iter()
            .map(EnvVarGuard::remove)
            .collect();
        let policy = ah_domain_types::model_defaults::agent_model(AgentSoftware::AntiGravity);
        assert!(policy.is_some(), "AntiGravity has a policy model");
        let launch = |home: &std::path::Path, args: &[&str]| {
            AgentLaunchConfig::new(home)
                .copy_credentials(false)
                .passthrough_args(args.iter().map(|arg| arg.to_string()).collect())
        };

        let home = tempfile::tempdir().expect("agent home");
        write(
            &home.path().join(".gemini/antigravity/settings.json"),
            r#"{"model":"fixture-model"}"#,
        );
        assert_eq!(
            native_policy_model(
                AgentSoftware::AntiGravity,
                &launch(home.path(), &["--app_data_dir=antigravity"])
            ),
            None,
            "a model in the selected data root is agy's choice"
        );
        assert_eq!(
            native_policy_model(
                AgentSoftware::AntiGravity,
                &launch(home.path(), &["-app_data_dir", "antigravity"])
            ),
            None,
            "the separate-value spelling selects the same root"
        );
        assert_eq!(
            native_policy_model(
                AgentSoftware::AntiGravity,
                &launch(
                    home.path(),
                    &[
                        "--app_data_dir=antigravity",
                        "--app_data_dir=antigravity-ide"
                    ]
                )
            ),
            policy,
            "the last --app_data_dir wins: its root names no model"
        );
        assert_eq!(
            native_policy_model(
                AgentSoftware::AntiGravity,
                &launch(
                    home.path(),
                    &[
                        "--app_data_dir=antigravity-ide",
                        "--app_data_dir=antigravity"
                    ]
                )
            ),
            None,
            "the last --app_data_dir wins: its root names the model"
        );
        assert_eq!(
            native_policy_model(AgentSoftware::AntiGravity, &launch(home.path(), &[])),
            policy,
            "without --app_data_dir agy reads the default root, which has no model"
        );

        let empty = tempfile::tempdir().expect("agent home without settings");
        assert_eq!(
            native_policy_model(
                AgentSoftware::AntiGravity,
                &launch(empty.path(), &["--app_data_dir=antigravity"])
            ),
            policy,
            "no model anywhere: the policy applies"
        );
        write(
            &empty.path().join(".gemini/antigravity-cli/settings.json"),
            r#"{"model":"fixture-model"}"#,
        );
        assert_eq!(
            native_policy_model(AgentSoftware::AntiGravity, &launch(empty.path(), &[])),
            None,
            "a model in the default root is agy's choice when no root is selected"
        );
    }

    /// OpenCode's JSONC: comments outside strings, trailing commas.
    #[test]
    fn opencode_jsonc_is_parsed() {
        let value = parse_jsonc(
            "{\n // a\n \"a\": \"x // not a comment\", /* b */ \"c\": [1, 2,],\n \"d\": \"\\\"/*\",\n}",
        )
        .expect("valid JSONC");
        assert_eq!(value["a"], "x // not a comment");
        assert_eq!(value["c"], serde_json::json!([1, 2]));
        assert_eq!(value["d"], "\"/*");
        assert_eq!(parse_jsonc("{\"a\": }"), None);
    }
}
