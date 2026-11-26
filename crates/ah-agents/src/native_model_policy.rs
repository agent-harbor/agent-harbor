// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one launch where Agent Harbor still names an OpenCode model itself:
//! a remote-proxy session whose selected account serves a specific provider.
//! Every other launch leaves the model to the agent (specs/Model-Selection.md).

use crate::AgentLaunchConfig;
use std::path::PathBuf;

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
///
/// The Z.ai providers (`zai-coding-plan`, the member a sealed GLM Coding Plan
/// key is filed under, and the pay-as-you-go `zai`) take the GLM default of
/// the `zai` family, which both serve on models.dev
/// (specs/3rd-Party-Agents/Zai-ZCode.md § "OpenCode provider-mapping path").
/// The MiniMax providers (`minimax`, the member a sealed Token Plan key is
/// filed under, its `-coding-plan` and China `-cn` variants) take the
/// `minimax` family's default, which all four serve on models.dev
/// (specs/3rd-Party-Agents/MiniMax-Code.md § "OpenCode provider-mapping path").
fn opencode_policy_model_for_provider(provider: &str) -> Option<String> {
    let family = match provider {
        "openai" | "anthropic" | "google" | "xai" => provider,
        "zai-coding-plan" | "zai" => "zai",
        "minimax" | "minimax-coding-plan" | "minimax-cn" | "minimax-cn-coding-plan" => "minimax",
        _ => return None,
    };
    Some(format!(
        "{provider}/{}",
        ah_domain_types::model_defaults::provider_model(family)
    ))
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
    /// Fails with the env-keyed choice in its place:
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
