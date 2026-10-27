// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials add` / `import` for Goose, Qwen Code and GitHub Copilot
//! CLI (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`, decisions Q53-Q55;
//! `specs/CLI/credentials.md`).
//!
//! Every account these store is static and shareable (sealed for sync like
//! any static key) and is served by the remote LLM proxy on its endpoint's
//! host only:
//!
//! - **Goose** ([`ah_credentials::endpoint_keys::GooseKey`]): `add goose`
//!   reads the provider's key from the environment (`GOOSE_PROVIDER` names
//!   the provider, else exactly one of the served providers' key variables
//!   must be set; `GOOSE_MODEL` is recorded when set). `import goose` reads
//!   Goose's own configuration: the provider and model of `config.yaml` and
//!   the provider's key from the environment, `secrets.yaml`, or Goose's
//!   OS keyring entry (service `goose`, user `secrets`), as Goose does.
//! - **Qwen Code** ([`ah_credentials::endpoint_keys::QwenKey`]): `add qwen`
//!   reads `OPENAI_API_KEY`, `OPENAI_BASE_URL` (default: DashScope's) and
//!   `OPENAI_MODEL`; `import qwen` reads `security.auth` and `model.name` of
//!   Qwen Code's `settings.json`. Qwen OAuth logins are refused: Qwen
//!   discontinued its free OAuth tier on 2026-04-15 and Qwen Code 0.23.4
//!   refuses the auth type itself.
//! - **Copilot** ([`ah_credentials::copilot_login`]): `add copilot` reads
//!   `COPILOT_GITHUB_TOKEN`, `GH_TOKEN` or `GITHUB_TOKEN`; `import copilot`
//!   reads Copilot's plaintext `config.json` (`$COPILOT_HOME`, default
//!   `~/.copilot`). Only `gho_` and `github_pat_` tokens are stored.
//!
//! Nothing here prints a key or a token.

use std::path::{Path, PathBuf};

use ah_credentials::copilot_login;
use ah_credentials::endpoint_keys::{
    GOOSE_MODEL_KEY, GOOSE_PROVIDER_KEY, GooseKey, GooseProvider, QWEN_BASE_URL_KEY,
    QWEN_DEFAULT_BASE_URL, QWEN_ENDPOINTS, QWEN_MODEL_KEY, QwenKey, is_model_id, qwen_endpoint,
};
use ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN;
use anyhow::{Context as _, Result, bail};
use serde_json::Value;

/// A lookup of an environment variable (`std::env::var`, or a test's map).
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The process environment, with empty values treated as unset.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Refuse the remote proxy's placeholder where a key belongs.
fn refuse_placeholder(source: &str, key: &str) -> Result<()> {
    if key == PLACEHOLDER_REFRESH_TOKEN || key.starts_with(copilot_login::PLACEHOLDER_TOKEN_PREFIX)
    {
        bail!(
            "{source} holds the remote LLM proxy's placeholder, not a key: the proxy host holds \
             the real one"
        );
    }
    Ok(())
}

/// A model name read from a setting, when it can be recorded.
fn model_of(value: Option<String>) -> Option<String> {
    value.filter(|model| is_model_id(model))
}

// ---------------------------------------------------------------------------
// Goose
// ---------------------------------------------------------------------------

/// The provider ids `add goose` / `import goose` accept, for messages.
fn goose_provider_list() -> String {
    GooseProvider::ALL
        .iter()
        .map(|provider| provider.id())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The provider `name` names, or the refusal of one the proxy does not
/// serve.
fn goose_provider(name: &str, source: &str) -> Result<GooseProvider> {
    GooseProvider::from_id(name).ok_or_else(|| {
        anyhow::anyhow!(
            "{source} names the Goose provider {name:?}, which the remote LLM proxy does not \
             serve as a key (it serves the API-key providers {}, and imports the \
             `chatgpt_codex` and `xai_oauth` logins on the remote LLM proxy host); \
             `github_copilot`, `gemini_oauth`, Databricks and self-hosted endpoints are not \
             stored",
            goose_provider_list()
        )
    })
}

/// The payload `add goose` stores, from `env`.
pub fn goose_add_payload(env: EnvLookup<'_>) -> Result<Value> {
    let provider = match env(GOOSE_PROVIDER_KEY) {
        Some(name) => goose_provider(&name, GOOSE_PROVIDER_KEY)?,
        None => {
            let set: Vec<GooseProvider> = GooseProvider::ALL
                .into_iter()
                .filter(|provider| env(provider.key_env()).is_some())
                .collect();
            match set.as_slice() {
                [provider] => *provider,
                [] => bail!(
                    "set the Goose provider's API key ({}) and, optionally, GOOSE_PROVIDER and \
                     GOOSE_MODEL, then run `ah credentials add goose` again",
                    GooseProvider::ALL
                        .iter()
                        .map(|provider| provider.key_env())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => bail!(
                    "several Goose provider keys are set ({}); set GOOSE_PROVIDER to the one to \
                     store",
                    set.iter().map(|provider| provider.key_env()).collect::<Vec<_>>().join(", ")
                ),
            }
        }
    };
    let key = env(provider.key_env()).ok_or_else(|| {
        anyhow::anyhow!(
            "GOOSE_PROVIDER is {} but {} is not set",
            provider.id(),
            provider.key_env()
        )
    })?;
    refuse_placeholder(provider.key_env(), &key)?;
    Ok(GooseKey {
        provider,
        key,
        model: model_of(env(GOOSE_MODEL_KEY)),
    }
    .payload())
}

/// Goose's configuration directory: `<GOOSE_PATH_ROOT>/config` when that is
/// absolute, else `$XDG_CONFIG_HOME/goose` (default `~/.config/goose`), as
/// Goose 1.50.1 resolves it on Linux and macOS (`config/paths.rs`).
pub fn goose_config_dir(env: EnvLookup<'_>, home: &Path) -> PathBuf {
    if let Some(root) = env("GOOSE_PATH_ROOT").map(PathBuf::from).filter(|root| root.is_absolute())
    {
        return root.join("config");
    }
    env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("goose")
}

/// Read a YAML mapping file as JSON; `None` when the file does not exist.
/// The parse error is dropped: it can quote the file.
fn read_yaml(path: &Path) -> Result<Option<Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let value: serde_yaml::Value = serde_yaml::from_str(&text)
        .map_err(|_| anyhow::anyhow!("{} is not valid YAML", path.display()))?;
    let json = serde_json::to_value(value)
        .map_err(|_| anyhow::anyhow!("{} is not a YAML mapping", path.display()))?;
    Ok(Some(json))
}

/// The string `key` of a JSON object, trimmed and non-empty.
fn string_at(value: Option<&Value>, key: &str) -> Option<String> {
    value?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Where `import goose` found the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GooseKeySource {
    /// The environment variable.
    Environment,
    /// Goose's `secrets.yaml`.
    SecretsFile(PathBuf),
    /// Goose's OS keyring entry.
    Keyring,
}

/// The payload `import goose` stores, read from Goose's configuration
/// directory `config_dir`, `env`, and `keyring` (Goose's keyring JSON blob,
/// when Goose keeps its secrets there and the keyring could be read).
/// Goose's own precedence: an environment variable before its secret store;
/// `GOOSE_PROVIDER` / `GOOSE_MODEL` from the environment before
/// `config.yaml`.
pub fn goose_import_payload(
    config_dir: &Path,
    env: EnvLookup<'_>,
    keyring: Option<&Value>,
) -> Result<(Value, GooseKeySource)> {
    let config_file = config_dir.join("config.yaml");
    let config = read_yaml(&config_file)?;
    let provider_name = env(GOOSE_PROVIDER_KEY)
        .or_else(|| string_at(config.as_ref(), GOOSE_PROVIDER_KEY))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no Goose provider is configured: neither GOOSE_PROVIDER nor {} names one. Run \
                 `goose configure`, or store a key with `ah credentials add goose`",
                config_file.display()
            )
        })?;
    let provider = goose_provider(&provider_name, "Goose's configuration")?;
    let model =
        model_of(env(GOOSE_MODEL_KEY).or_else(|| string_at(config.as_ref(), GOOSE_MODEL_KEY)));
    let secrets_file = config_dir.join("secrets.yaml");
    let (key, source) = if let Some(key) = env(provider.key_env()) {
        (key, GooseKeySource::Environment)
    } else if let Some(key) = read_yaml(&secrets_file)?
        .as_ref()
        .and_then(|secrets| string_at(Some(secrets), provider.key_env()))
    {
        (key, GooseKeySource::SecretsFile(secrets_file.clone()))
    } else if let Some(key) = string_at(keyring, provider.key_env()) {
        (key, GooseKeySource::Keyring)
    } else {
        bail!(
            "Goose is configured for {} but its key ({}) is in none of: the environment, {}, \
             Goose's OS keyring entry (service `goose`, user `secrets`). Store it with \
             `{}=… ah credentials add goose`",
            provider.id(),
            provider.key_env(),
            secrets_file.display(),
            provider.key_env()
        );
    };
    refuse_placeholder(provider.key_env(), &key)?;
    Ok((
        GooseKey {
            provider,
            key,
            model,
        }
        .payload(),
        source,
    ))
}

/// Goose's OS keyring entry: one JSON object of every secret (keyring-rs,
/// service `goose`, user `secrets`; Goose 1.50.1 `config/base.rs`).
pub const GOOSE_KEYRING_ENTRY: ah_agents::os_keyring::KeyringEntry =
    ah_agents::os_keyring::KeyringEntry {
        service: "goose",
        account: Some("secrets"),
    };

/// The provider Goose is configured for: `GOOSE_PROVIDER` from `env`, else
/// `config.yaml` in `config_dir`.
fn goose_configured_provider(config_dir: &Path, env: EnvLookup<'_>) -> Result<Option<String>> {
    if let Some(provider) = env(GOOSE_PROVIDER_KEY) {
        return Ok(Some(provider));
    }
    Ok(string_at(
        read_yaml(&config_dir.join("config.yaml"))?.as_ref(),
        GOOSE_PROVIDER_KEY,
    ))
}

/// The held login `import goose` stores for Goose's `chatgpt_codex` or
/// `xai_oauth` provider (decision Q57), read from its `tokens.json` in
/// `config_dir`: a Codex ChatGPT or grok OIDC login, with its agent. These
/// rotate, so they are imported only on the remote LLM proxy's credential
/// store (`proxy_store`), which takes them into custody (retiring Goose's
/// `tokens.json`); elsewhere a second copy beside Goose's own would be
/// revoked by the provider's reuse detection.
pub fn goose_login_import(
    config_dir: &Path,
    provider: &str,
    proxy_store: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Value, ah_credentials::AgentSoftware)> {
    use ah_credentials::goose_login::{GooseLogin, tokens_file};
    let file = tokens_file(config_dir, provider);
    let tokens: Value = match std::fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("{} is not valid JSON", file.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => bail!(
            "Goose is configured for {provider} but holds no login in {}; sign in with `goose \
             configure` first",
            file.display()
        ),
        Err(error) => return Err(error).with_context(|| format!("read {}", file.display())),
    };
    let login = GooseLogin::of_tokens(provider, &tokens)
        .ok_or_else(|| anyhow::anyhow!("{} holds no {provider} login", file.display()))?;
    if login.refresh_token() == PLACEHOLDER_REFRESH_TOKEN {
        bail!(
            "the Goose login in {} is a remote LLM proxy placeholder, not a credential: the proxy \
             host holds the real login",
            file.display()
        );
    }
    if !proxy_store {
        bail!(
            "Goose's {provider} login in {} rotates its refresh token, so it is imported only on \
             the remote LLM proxy host, which takes it into custody and retires Goose's copy; a \
             second copy next to Goose's own would be revoked when either refreshes. Store an API \
             key instead (`ah credentials add goose`), or import the login on the proxy host",
            file.display()
        );
    }
    Ok((login.stored_payload(now), login.account_agent()))
}

/// `import goose` on this host: Goose's configuration directory under the
/// real home and the process environment. An API-key provider's key comes
/// from the environment, `secrets.yaml` or Goose's keyring entry (read
/// unless Goose keeps its secrets in the file, `GOOSE_DISABLE_KEYRING`, or
/// Agent Harbor's keyring reads are disabled); the `chatgpt_codex` and
/// `xai_oauth` logins from their `tokens.json`, on the proxy's store only
/// ([`goose_login_import`]). Returns the payload and the agent of the
/// account it becomes.
pub async fn goose_import_payload_here(
    proxy_store: bool,
) -> Result<(Value, ah_credentials::AgentSoftware)> {
    use ah_agents::os_keyring::{KeyringLookup, KeyringReader as _, SystemKeyring};
    use ah_credentials::goose_login::{CHATGPT_PROVIDER, XAI_PROVIDER};
    let home = dirs::home_dir().context("the home directory is unknown")?;
    let dir = goose_config_dir(&process_env, &home);
    if let Some(provider) = goose_configured_provider(&dir, &process_env)?
        .filter(|provider| [CHATGPT_PROVIDER, XAI_PROVIDER].contains(&provider.as_str()))
    {
        return goose_login_import(&dir, &provider, proxy_store, chrono::Utc::now());
    }
    let goose = ah_credentials::AgentSoftware::Goose;
    // The keyring is read only when the file and the environment hold no
    // key: a read can show a prompt on macOS.
    match goose_import_payload(&dir, &process_env, None) {
        Ok((payload, _)) => return Ok((payload, goose)),
        Err(error) if process_env("GOOSE_DISABLE_KEYRING").is_some() => return Err(error),
        Err(_) => {}
    }
    let keyring = match SystemKeyring.read_secret(&GOOSE_KEYRING_ENTRY).await {
        KeyringLookup::Found(secret) => serde_json::from_str::<Value>(secret.expose()).ok(),
        KeyringLookup::NotFound | KeyringLookup::Unavailable(_) => None,
    };
    goose_import_payload(&dir, &process_env, keyring.as_ref()).map(|(payload, _)| (payload, goose))
}

// ---------------------------------------------------------------------------
// Qwen Code
// ---------------------------------------------------------------------------

/// The refusal of a base URL the proxy does not serve.
fn unserved_qwen_endpoint(source: &str, base_url: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{source} names the base URL {base_url:?}, which the remote LLM proxy does not serve for \
         Qwen Code; it serves {}",
        QWEN_ENDPOINTS.join(", ")
    )
}

/// The payload `add qwen` stores, from `env`: `OPENAI_API_KEY`,
/// `OPENAI_BASE_URL` (default DashScope's) and `OPENAI_MODEL`.
pub fn qwen_add_payload(env: EnvLookup<'_>) -> Result<Value> {
    let key = env("OPENAI_API_KEY").ok_or_else(|| {
        anyhow::anyhow!(
            "set OPENAI_API_KEY to the Qwen Code API key (an Alibaba Model Studio / DashScope, \
             Coding Plan or OpenAI key) and, for an endpoint other than {QWEN_DEFAULT_BASE_URL}, \
             OPENAI_BASE_URL"
        )
    })?;
    refuse_placeholder("OPENAI_API_KEY", &key)?;
    let base_url = match env(QWEN_BASE_URL_KEY) {
        Some(named) => qwen_endpoint(&named)
            .ok_or_else(|| unserved_qwen_endpoint(QWEN_BASE_URL_KEY, &named))?,
        None => QWEN_DEFAULT_BASE_URL,
    };
    Ok(QwenKey {
        key,
        base_url,
        model: model_of(env(QWEN_MODEL_KEY)),
    }
    .payload())
}

/// Qwen Code's home: `$QWEN_HOME`, else `~/.qwen`.
pub fn qwen_home(env: EnvLookup<'_>, home: &Path) -> PathBuf {
    env("QWEN_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".qwen"))
}

/// The payload `import qwen` stores, from Qwen Code's home `qwen_home`:
/// `settings.json` `security.auth.apiKey` and `.baseUrl`, and `model.name`.
pub fn qwen_import_payload(qwen_home: &Path) -> Result<Value> {
    let settings_file = qwen_home.join("settings.json");
    let settings: Option<Value> = match std::fs::read(&settings_file) {
        Ok(bytes) => Some(
            serde_json::from_slice(&bytes)
                .map_err(|_| anyhow::anyhow!("{} is not valid JSON", settings_file.display()))?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", settings_file.display()));
        }
    };
    let auth = settings.as_ref().and_then(|settings| settings.get("security")?.get("auth"));
    let Some(key) = string_at(auth, "apiKey") else {
        let oauth = qwen_home.join("oauth_creds.json");
        if oauth.exists() {
            bail!(
                "Qwen Code's login in {} is a Qwen OAuth login, which is not stored: Qwen \
                 discontinued its free OAuth tier on 2026-04-15 and Qwen Code 0.23.4 refuses it. \
                 Store an API key with `OPENAI_API_KEY=… [OPENAI_BASE_URL=…] ah credentials add \
                 qwen`",
                qwen_home.display()
            );
        }
        bail!(
            "{} holds no Qwen Code API key (`security.auth.apiKey`); store one with \
             `OPENAI_API_KEY=… [OPENAI_BASE_URL=…] ah credentials add qwen`",
            settings_file.display()
        );
    };
    refuse_placeholder(&settings_file.display().to_string(), &key)?;
    let base_url = match string_at(auth, "baseUrl") {
        Some(named) => qwen_endpoint(&named)
            .ok_or_else(|| unserved_qwen_endpoint(&settings_file.display().to_string(), &named))?,
        None => QWEN_DEFAULT_BASE_URL,
    };
    let model = model_of(
        settings
            .as_ref()
            .and_then(|settings| settings.get("model"))
            .and_then(|model| string_at(Some(model), "name")),
    );
    Ok(QwenKey {
        key,
        base_url,
        model,
    }
    .payload())
}

/// `import qwen` on this host: Qwen Code's home under the real home.
pub fn qwen_import_payload_here() -> Result<Value> {
    let home = dirs::home_dir().context("the home directory is unknown")?;
    qwen_import_payload(&qwen_home(&process_env, &home))
}

// ---------------------------------------------------------------------------
// GitHub Copilot CLI
// ---------------------------------------------------------------------------

/// The payload `add copilot` stores: the first of `COPILOT_GITHUB_TOKEN`,
/// `GH_TOKEN`, `GITHUB_TOKEN` (Copilot's own order) that is set, when it is a
/// token the proxy serves.
pub fn copilot_add_payload(env: EnvLookup<'_>) -> Result<Value> {
    let (name, token) = copilot_login::TOKEN_ENVS
        .iter()
        .find_map(|name| env(name).map(|token| (*name, token)))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "set COPILOT_GITHUB_TOKEN to the GitHub token Copilot CLI uses (a `gho_` token \
                 from `copilot /login`, or a fine-grained `github_pat_` token with the Copilot \
                 Requests permission)"
            )
        })?;
    let token = copilot_login::servable_token(&token)
        .map_err(|error| anyhow::anyhow!("{name}: {error}"))?;
    Ok(copilot_login::token_payload(&token))
}

/// Copilot CLI's home: `$COPILOT_HOME`, else `~/.copilot`.
pub fn copilot_home(env: EnvLookup<'_>, home: &Path) -> PathBuf {
    env("COPILOT_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".copilot"))
}

/// The payload `import copilot` stores, from Copilot CLI's plaintext
/// `config.json` in `copilot_home`. A login kept in the OS keychain (Copilot's
/// default) is not read: it is stored with `add copilot` instead.
pub fn copilot_import_payload(copilot_home: &Path) -> Result<Value> {
    let config_file = copilot_home.join("config.json");
    let config: Value = match std::fs::read(&config_file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("{} is not valid JSON", config_file.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => bail!(
            "{} does not exist; store Copilot's GitHub token with `COPILOT_GITHUB_TOKEN=… ah \
             credentials add copilot`",
            config_file.display()
        ),
        Err(error) => return Err(error).with_context(|| format!("read {}", config_file.display())),
    };
    let token = copilot_login::config_token(&config).ok_or_else(|| {
        anyhow::anyhow!(
            "{} holds no github.com login in plain text (Copilot keeps it in the OS keychain \
             unless `storeTokenPlaintext` is set); store the token with \
             `COPILOT_GITHUB_TOKEN=… ah credentials add copilot`",
            config_file.display()
        )
    })?;
    let token = copilot_login::servable_token(&token)
        .map_err(|error| anyhow::anyhow!("{}: {error}", config_file.display()))?;
    Ok(copilot_login::token_payload(&token))
}

/// `import copilot` on this host: Copilot's home under the real home.
pub fn copilot_import_payload_here() -> Result<Value> {
    let home = dirs::home_dir().context("the home directory is unknown")?;
    copilot_import_payload(&copilot_home(&process_env, &home))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name: &str| map.get(name).cloned()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn add_goose_stores_one_provider_key_with_its_model() {
        let payload = goose_add_payload(&env(&[
            ("ANTHROPIC_API_KEY", "fake-anthropic"),
            ("GOOSE_MODEL", "claude-sonnet-4-5"),
        ]))
        .expect("anthropic");
        assert_eq!(
            payload,
            serde_json::json!({
                "GOOSE_PROVIDER": "anthropic",
                "ANTHROPIC_API_KEY": "fake-anthropic",
                "GOOSE_MODEL": "claude-sonnet-4-5",
            })
        );
        let named = goose_add_payload(&env(&[
            ("GOOSE_PROVIDER", "openrouter"),
            ("OPENAI_API_KEY", "fake-openai"),
            ("OPENROUTER_API_KEY", "fake-or"),
        ]))
        .expect("named");
        assert_eq!(named["OPENROUTER_API_KEY"], "fake-or");
        assert!(named.get("OPENAI_API_KEY").is_none());
        for (pairs, needle) in [
            (&[][..], "set the Goose provider"),
            (
                &[("OPENAI_API_KEY", "a"), ("XAI_API_KEY", "b")][..],
                "set GOOSE_PROVIDER",
            ),
            (&[("GOOSE_PROVIDER", "databricks")][..], "does not serve"),
            (&[("GOOSE_PROVIDER", "xai")][..], "XAI_API_KEY is not set"),
            (&[("OPENAI_API_KEY", "ah-proxy-managed")][..], "placeholder"),
        ] {
            let error = goose_add_payload(&env(pairs)).expect_err(needle).to_string();
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn import_goose_follows_goose_precedence() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("config.yaml"),
            "GOOSE_PROVIDER: google\nGOOSE_MODEL: gemini-2.5-pro\n",
        )
        .expect("config");
        // The keyring blob only.
        let keyring = serde_json::json!({ "GOOGLE_API_KEY": "fake-from-keyring" });
        let (payload, source) =
            goose_import_payload(dir.path(), &env(&[]), Some(&keyring)).expect("keyring");
        assert_eq!(source, GooseKeySource::Keyring);
        assert_eq!(payload["GOOGLE_API_KEY"], "fake-from-keyring");
        assert_eq!(payload["GOOSE_MODEL"], "gemini-2.5-pro");
        // `secrets.yaml` before the keyring, the environment before both.
        std::fs::write(
            dir.path().join("secrets.yaml"),
            "GOOGLE_API_KEY: fake-from-file\n",
        )
        .expect("secrets");
        let (payload, source) =
            goose_import_payload(dir.path(), &env(&[]), Some(&keyring)).expect("file");
        assert!(matches!(source, GooseKeySource::SecretsFile(_)));
        assert_eq!(payload["GOOGLE_API_KEY"], "fake-from-file");
        let (payload, source) = goose_import_payload(
            dir.path(),
            &env(&[
                ("GOOGLE_API_KEY", "fake-from-env"),
                ("GOOSE_PROVIDER", "google"),
            ]),
            None,
        )
        .expect("env");
        assert_eq!(source, GooseKeySource::Environment);
        assert_eq!(payload["GOOGLE_API_KEY"], "fake-from-env");
        // An OAuth provider is refused, naming it.
        std::fs::write(
            dir.path().join("config.yaml"),
            "GOOSE_PROVIDER: chatgpt_codex\n",
        )
        .expect("config");
        let error = goose_import_payload(dir.path(), &env(&[]), None).expect_err("oauth");
        assert!(error.to_string().contains("chatgpt_codex"), "{error}");
        // The configuration directory follows GOOSE_PATH_ROOT, then XDG.
        let home = Path::new("/home/test-user");
        assert_eq!(
            goose_config_dir(&env(&[("GOOSE_PATH_ROOT", "/srv/goose")]), home),
            PathBuf::from("/srv/goose/config")
        );
        assert_eq!(
            goose_config_dir(&env(&[("XDG_CONFIG_HOME", "/xdg")]), home),
            PathBuf::from("/xdg/goose")
        );
        assert_eq!(
            goose_config_dir(&env(&[]), home),
            PathBuf::from("/home/test-user/.config/goose")
        );
    }

    /// Decision Q57: Goose's rotating logins are stored as held Codex and
    /// grok logins, on the proxy's store only; a placeholder is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn goose_logins_are_imported_as_held_logins_on_the_proxy_store_only() {
        let dir = tempfile::tempdir().expect("dir");
        let tokens = |provider: &str, refresh: &str| {
            let file = dir.path().join(provider).join("tokens.json");
            std::fs::create_dir_all(file.parent().expect("parent")).expect("dir");
            std::fs::write(
                &file,
                serde_json::json!({
                    "access_token": "fake-access",
                    "refresh_token": refresh,
                    "expires_at": "2026-10-25T10:00:00Z",
                    "account_id": "fake-account",
                })
                .to_string(),
            )
            .expect("tokens");
        };
        let now = chrono::Utc::now();
        tokens("chatgpt_codex", "fake-refresh");
        let error = goose_login_import(dir.path(), "chatgpt_codex", false, now)
            .expect_err("a device")
            .to_string();
        assert!(
            error.contains("only on the remote LLM proxy host"),
            "{error}"
        );
        assert!(!error.contains("fake-refresh"));
        let (payload, agent) =
            goose_login_import(dir.path(), "chatgpt_codex", true, now).expect("proxy store");
        assert_eq!(agent, ah_credentials::AgentSoftware::Codex);
        assert_eq!(payload["tokens"]["refresh_token"], "fake-refresh");
        tokens("xai_oauth", "fake-xai-refresh");
        let (_, agent) = goose_login_import(dir.path(), "xai_oauth", true, now).expect("xai");
        assert_eq!(agent, ah_credentials::AgentSoftware::Grok);
        tokens("chatgpt_codex", PLACEHOLDER_REFRESH_TOKEN);
        let error = goose_login_import(dir.path(), "chatgpt_codex", true, now)
            .expect_err("placeholder")
            .to_string();
        assert!(error.contains("placeholder"), "{error}");
        let missing = tempfile::tempdir().expect("dir");
        assert!(goose_login_import(missing.path(), "chatgpt_codex", true, now).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn qwen_keys_are_stored_with_a_served_endpoint() {
        let payload = qwen_add_payload(&env(&[("OPENAI_API_KEY", "fake-qwen")])).expect("add");
        assert_eq!(payload["OPENAI_BASE_URL"], QWEN_DEFAULT_BASE_URL);
        let error = qwen_add_payload(&env(&[
            ("OPENAI_API_KEY", "fake-qwen"),
            ("OPENAI_BASE_URL", "https://example.com/v1"),
        ]))
        .expect_err("unserved");
        assert!(error.to_string().contains("does not serve"), "{error}");

        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("settings.json"),
            serde_json::json!({
                "security": {"auth": {
                    "selectedType": "openai",
                    "apiKey": "fake-qwen",
                    "baseUrl": "https://coding.dashscope.aliyuncs.com/v1"
                }},
                "model": {"name": "qwen3-coder-plus"},
            })
            .to_string(),
        )
        .expect("settings");
        let payload = qwen_import_payload(dir.path()).expect("import");
        assert_eq!(
            payload["OPENAI_BASE_URL"],
            "https://coding.dashscope.aliyuncs.com/v1"
        );
        assert_eq!(payload["OPENAI_MODEL"], "qwen3-coder-plus");

        // A Qwen OAuth login is refused, naming why.
        let oauth = tempfile::tempdir().expect("dir");
        std::fs::write(oauth.path().join("oauth_creds.json"), "{}").expect("oauth");
        let error = qwen_import_payload(oauth.path()).expect_err("oauth").to_string();
        assert!(error.contains("discontinued"), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn copilot_tokens_are_stored_only_when_served() {
        let token = format!("gho_{}", "Fake0Token1".repeat(3));
        let payload = copilot_add_payload(&env(&[("GH_TOKEN", &token)])).expect("add");
        assert_eq!(payload["COPILOT_GITHUB_TOKEN"], token.as_str());
        let classic = format!("ghp_{}", "Fake0Token1".repeat(3));
        let error = copilot_add_payload(&env(&[("COPILOT_GITHUB_TOKEN", &classic)]))
            .expect_err("classic")
            .to_string();
        assert!(
            error.contains("COPILOT_GITHUB_TOKEN") && error.contains("classic"),
            "{error}"
        );
        assert!(!error.contains(&classic), "the token is never printed");

        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(
            dir.path().join("config.json"),
            serde_json::json!({
                "copilotTokens": {"https://github.com:octo": token},
                "lastLoggedInUser": {"host": "https://github.com", "login": "octo"},
            })
            .to_string(),
        )
        .expect("config");
        assert_eq!(
            copilot_import_payload(dir.path()).expect("import")["COPILOT_GITHUB_TOKEN"],
            token.as_str()
        );
        let empty = tempfile::tempdir().expect("dir");
        std::fs::write(empty.path().join("config.json"), "{}").expect("config");
        let error = copilot_import_payload(empty.path()).expect_err("keychain").to_string();
        assert!(error.contains("add copilot"), "{error}");
    }
}
