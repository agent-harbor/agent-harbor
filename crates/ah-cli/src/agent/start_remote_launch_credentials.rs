// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The credentials and model a launch carries to a remote executor (a VM
//! session, a cloud task or a Direct API server): which environment
//! variables and credential files may cross, whether what is left still
//! authenticates the agent non-interactively, the projected Claude
//! credential's pre-launch refresh, and the model the remote agent runs.
//!
//! Moved out of `start.rs` unchanged to keep it within the repository's
//! file-size limit.

use super::*;

impl AgentStartArgs {
    pub(super) fn credential_env_allowlist(agent: AgentSoftware) -> &'static [&'static str] {
        match agent {
            AgentSoftware::Claude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                // A setup token is self-contained and can cross an executor
                // boundary verbatim. ANTHROPIC_API_KEY_FILE is deliberately
                // absent: its value is a host path, not portable credential
                // material. Native credential files use credential_files.
                "CLAUDE_CODE_OAUTH_TOKEN",
                "ANTHROPIC_BASE_URL",
            ],
            AgentSoftware::Codex => &[
                "OPENAI_API_KEY",
                "CODEX_API_KEY",
                // OPENAI_API_KEY_FILE is a host path. Codex's native
                // auth.json can be projected through credential_files, but an
                // arbitrary host key-file path cannot be valid in the guest.
                "OPENAI_BASE_URL",
                "OPENAI_API_BASE",
            ],
            AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            AgentSoftware::Qwen => &[
                "QWEN_API_KEY",
                "OPENAI_API_KEY",
                "OPENAI_BASE_URL",
                "OPENAI_API_BASE",
            ],
            AgentSoftware::Goose => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOSE_OPENAI_API_KEY",
                "GOOSE_ANTHROPIC_API_KEY",
                "GOOSE_GOOGLE_API_KEY",
                "GOOSE_GEMINI_API_KEY",
                "OPENAI_HOST",
                "OPENAI_BASE_URL",
            ],
            AgentSoftware::Opencode => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "OPENCODE_API_KEY",
                "OPENAI_BASE_URL",
            ],
            AgentSoftware::Grok => &[
                "XAI_API_KEY",
                "GROK_CODE_XAI_API_KEY",
                // GROK_HOME is host-local. Its auth.json is projected to the
                // guest's native .grok/auth.json path instead.
                "GROK_CLI_CHAT_PROXY_BASE_URL",
                "GROK_API_BASE_URL",
                "GROK_MODELS_BASE_URL",
            ],
            // Muse's endpoint is an argument (`--base-url`), not a variable;
            // its synthetic HOME is rebuilt by the adapter in the guest.
            AgentSoftware::Muse => &["META_API_KEY"],
            // MiniMax Code's endpoint lives in config.yaml, which the adapter
            // writes in the guest; only the Token Plan key is a variable.
            AgentSoftware::MinimaxCode => &["MCODE_PROVIDER_API_KEY"],
            // agy has no API-key env surface; credentials are the stored OAuth
            // token, reached by relocating GEMINI_DIR.
            AgentSoftware::AntiGravity => &[],
            AgentSoftware::Copilot => &[
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "COPILOT_GITHUB_TOKEN",
                "GITHUB_COPILOT_TOKEN",
                "COPILOT_PROVIDER_API_KEY",
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                &["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN"]
            }
            _ => &[],
        }
    }

    pub(super) fn primary_api_key_env_for_agent(agent: AgentSoftware) -> Option<&'static str> {
        match agent {
            AgentSoftware::Claude => Some("ANTHROPIC_API_KEY"),
            AgentSoftware::Codex | AgentSoftware::Opencode | AgentSoftware::Qwen => {
                Some("OPENAI_API_KEY")
            }
            AgentSoftware::Gemini => Some("GEMINI_API_KEY"),
            AgentSoftware::Goose => Some("OPENAI_API_KEY"),
            AgentSoftware::Grok => Some("XAI_API_KEY"),
            AgentSoftware::Muse => Some("META_API_KEY"),
            AgentSoftware::MinimaxCode => Some("MCODE_PROVIDER_API_KEY"),
            AgentSoftware::AntiGravity => None,
            AgentSoftware::Copilot => Some("GITHUB_TOKEN"),
            AgentSoftware::CursorCli | AgentSoftware::Cursor => Some("CURSOR_API_KEY"),
            _ => None,
        }
    }

    pub(super) fn placeholder_sensitive_api_key_names_for_agent(
        agent: AgentSoftware,
    ) -> &'static [&'static str] {
        match agent {
            AgentSoftware::Claude => &["ANTHROPIC_API_KEY", "api_key", "apiKey", "primaryApiKey"],
            AgentSoftware::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Qwen => &["QWEN_API_KEY", "OPENAI_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Goose => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOSE_OPENAI_API_KEY",
                "GOOSE_ANTHROPIC_API_KEY",
                "GOOSE_GOOGLE_API_KEY",
                "GOOSE_GEMINI_API_KEY",
                "api_key",
                "apiKey",
            ],
            AgentSoftware::Opencode => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "OPENCODE_API_KEY",
                "api_key",
                "apiKey",
            ],
            AgentSoftware::Grok => &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "api_key", "apiKey"],
            AgentSoftware::Muse => &["META_API_KEY"],
            AgentSoftware::MinimaxCode => &["MCODE_PROVIDER_API_KEY"],
            AgentSoftware::Copilot => &[
                "GITHUB_TOKEN",
                "GITHUB_COPILOT_TOKEN",
                "githubToken",
                "oauth_token",
                "token",
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => &[
                "CURSOR_API_KEY",
                "CURSOR_AUTH_TOKEN",
                "cursorApiKey",
                "cursorAuthToken",
                "api_key",
                "apiKey",
                "token",
            ],
            _ => &[],
        }
    }

    /// A placeholder may travel to a REMOTE executor, but only Agent Harbor's
    /// own and only beside an endpoint of Agent Harbor's own choosing.
    ///
    /// The remote case is legitimately different from the local one: a remote
    /// agent runs on another machine, where the local operator's exported
    /// environment does not apply and cannot be substituted for a missing key.
    /// Sending the placeholder is then correct — it is what makes a CLI that
    /// refuses to start without a key start, and the pinned base URL is what
    /// makes it harmless.
    ///
    /// That reasoning covers every placeholder Agent Harbor ISSUES (the ask
    /// dispatch's, the custom-endpoint one, Codex's, and the REST server's
    /// default-provider stand-in) and none of the generic test values, which
    /// pair with no endpoint of ours and would simply fail at the provider.
    pub(super) fn remote_api_key_placeholder_allowed(
        config: &AgentLaunchConfig,
        value: &str,
    ) -> bool {
        config.api_server.is_some()
            && ah_agents::llm_credentials::is_ah_issued_placeholder_api_key(value)
    }

    pub(super) fn push_remote_credential_env(
        env: &mut Vec<AgentCredentialEnv>,
        seen: &mut HashSet<String>,
        name: &str,
        value: impl Into<String>,
    ) {
        let value = value.into();
        if value.trim().is_empty() || !seen.insert(name.to_string()) {
            return;
        }
        env.push(AgentCredentialEnv {
            name: name.to_string(),
            value,
        });
    }

    pub(super) fn remote_credential_env_entry_is_usable(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        name: &str,
        value: &str,
    ) -> bool {
        if Self::placeholder_sensitive_api_key_names_for_agent(agent).contains(&name)
            && Self::api_key_is_known_placeholder(value)
        {
            if Self::remote_api_key_placeholder_allowed(config, value) {
                return true;
            }
            tracing::warn!(
                agent = %agent.cli_arg(),
                env = name,
                "Skipping placeholder API key env for remote executor"
            );
            return false;
        }
        true
    }

    pub(super) fn push_usable_remote_credential_env(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        env: &mut Vec<AgentCredentialEnv>,
        seen: &mut HashSet<String>,
        name: &str,
        value: impl Into<String>,
    ) {
        let value = value.into();
        if !Self::remote_credential_env_entry_is_usable(agent, config, name, &value) {
            return;
        }
        Self::push_remote_credential_env(env, seen, name, value);
    }

    pub(super) fn configured_credential_suppresses_remote_alias(
        agent: AgentSoftware,
        credential: &ah_agents::llm_credentials::AgentCredential,
        name: &str,
    ) -> bool {
        let Some(configured_name) = Self::primary_api_key_env_for_agent(agent) else {
            return false;
        };
        matches!(
            credential,
            ah_agents::llm_credentials::AgentCredential::Configured(_)
        ) && ah_agents::llm_credentials::credential_names_share_role(
            agent.cli_arg(),
            configured_name,
            name,
        )
    }

    pub(super) fn remote_role_has_transportable_credential(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        allowlist: &HashSet<&'static str>,
        primary_name: &str,
    ) -> bool {
        allowlist.iter().copied().any(|name| {
            if !ah_agents::llm_credentials::credential_names_share_role(
                agent.cli_arg(),
                primary_name,
                name,
            ) {
                return false;
            }

            let value = config
                .env_vars
                .iter()
                .rev()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value.clone())
                .filter(|value| !value.trim().is_empty())
                .or_else(|| std::env::var(name).ok().filter(|value| !value.trim().is_empty()));
            value.is_some_and(|value| {
                Self::remote_credential_env_entry_is_usable(agent, config, name, &value)
            })
        })
    }

    pub(super) fn remote_credential_env_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> Vec<AgentCredentialEnv> {
        let allowlist: HashSet<&'static str> =
            Self::credential_env_allowlist(agent).iter().copied().collect();
        let credential = config.credential();
        let mut env = Vec::new();
        let mut seen = HashSet::new();

        if let (Some(name), Some(key)) =
            (Self::primary_api_key_env_for_agent(agent), &config.api_key)
        {
            let transportable_operator_credential = matches!(
                &credential,
                ah_agents::llm_credentials::AgentCredential::Placeholder(_)
            )
                && Self::remote_role_has_transportable_credential(agent, config, &allowlist, name);
            if !transportable_operator_credential {
                Self::push_usable_remote_credential_env(
                    agent,
                    config,
                    &mut env,
                    &mut seen,
                    name,
                    key.clone(),
                );
            }
        }

        if let Some(api_server) = &config.api_server {
            for name in ["OPENAI_BASE_URL", "OPENAI_API_BASE", "ANTHROPIC_BASE_URL"] {
                if allowlist.contains(name) {
                    Self::push_remote_credential_env(&mut env, &mut seen, name, api_server.clone());
                }
            }
        }

        // Agent launchers apply env_vars in order, so duplicate names are
        // last-value-wins. Walk backwards here to reconstruct the same
        // effective environment while `seen` keeps one wire entry per name.
        for (name, value) in config.env_vars.iter().rev() {
            if allowlist.contains(name.as_str())
                && !Self::configured_credential_suppresses_remote_alias(agent, &credential, name)
            {
                Self::push_usable_remote_credential_env(
                    agent,
                    config,
                    &mut env,
                    &mut seen,
                    name,
                    value.clone(),
                );
            }
        }

        for name in allowlist {
            if seen.contains(name) {
                continue;
            }
            if Self::configured_credential_suppresses_remote_alias(agent, &credential, name) {
                continue;
            }
            if let Ok(value) = std::env::var(name) {
                Self::push_usable_remote_credential_env(
                    agent, config, &mut env, &mut seen, name, value,
                );
            }
        }

        env
    }

    pub(super) fn wire_relative_path(path: &Path) -> String {
        path.components()
            .filter_map(|component| match component {
                std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/")
    }

    pub(super) async fn remote_credential_files_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Vec<AgentCredentialFile>> {
        let relative = Self::agent_home_credential_relative_path(agent);
        let mirrors = Self::agent_home_credential_mirror_relative_paths(agent);
        // The managed home's own copies first (primary, then mirrors), then,
        // for a no-account launch, the host's native files. The first usable
        // one is sent under the primary path and every mirror path, so each of
        // the agent's credential stacks finds it on the remote side.
        let home_candidates = std::iter::once(&relative)
            .chain(&mirrors)
            .map(|candidate| config.home_dir.join(candidate))
            .collect::<Vec<_>>();
        let host_candidates = if config.copy_credentials {
            Self::external_host_credential_candidate_paths(agent)
        } else {
            Vec::new()
        };
        for candidate in home_candidates.iter().chain(&host_candidates) {
            if let Some(file) =
                Self::remote_credential_file_from_path(agent, &relative, candidate).await?
            {
                let mut files = Vec::with_capacity(1 + mirrors.len());
                for mirror in &mirrors {
                    files.push(AgentCredentialFile {
                        relative_path: Self::wire_relative_path(mirror),
                        contents_utf8: file.contents_utf8.clone(),
                    });
                }
                files.insert(0, file);
                return Ok(files);
            }
        }

        Ok(Vec::new())
    }

    pub(super) async fn remote_credential_file_from_path(
        agent: AgentSoftware,
        relative: &Path,
        path: &Path,
    ) -> anyhow::Result<Option<AgentCredentialFile>> {
        let metadata = match tokio::fs::metadata(&path).await {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Failed to inspect credential file '{}'", path.display())
                });
            }
        };
        if !metadata.is_file() {
            return Ok(None);
        }
        if metadata.len() > MAX_REMOTE_CREDENTIAL_FILE_BYTES {
            anyhow::bail!(
                "Credential file '{}' is too large to send to a remote executor ({} bytes > {} bytes)",
                path.display(),
                metadata.len(),
                MAX_REMOTE_CREDENTIAL_FILE_BYTES
            );
        }
        let contents = tokio::fs::read_to_string(&path).await.with_context(|| {
            format!(
                "Credential file '{}' must be valid UTF-8 to send to a remote executor",
                path.display()
            )
        })?;
        if !Self::remote_credential_file_is_usable(agent, path, &contents)? {
            return Ok(None);
        }
        Ok(Some(AgentCredentialFile {
            relative_path: Self::wire_relative_path(relative),
            contents_utf8: contents,
        }))
    }

    pub(super) fn remote_credential_file_is_usable(
        agent: AgentSoftware,
        path: &Path,
        contents: &str,
    ) -> anyhow::Result<bool> {
        match agent {
            AgentSoftware::Claude => {
                let credentials: serde_json::Value =
                    serde_json::from_str(contents).with_context(|| {
                        format!(
                            "Claude credential file '{}' exists but does not contain valid JSON",
                            path.display()
                        )
                    })?;

                Ok(Self::claude_remote_credentials_are_usable(
                    &credentials,
                    path,
                ))
            }
            AgentSoftware::Codex => {
                let credentials: serde_json::Value =
                    serde_json::from_str(contents).with_context(|| {
                        format!(
                            "Codex credential file '{}' exists but does not contain valid JSON",
                            path.display()
                        )
                    })?;

                Ok(Self::codex_remote_credentials_are_usable(
                    &credentials,
                    path,
                ))
            }
            AgentSoftware::AntiGravity => {
                let usable =
                    serde_json::from_str::<serde_json::Value>(contents).is_ok_and(|credentials| {
                        ah_agents::antigravity::is_usable_stored_token(&credentials)
                    });
                if !usable {
                    tracing::warn!(
                        path = %path.display(),
                        "Skipping agy credential file for remote executor because it holds no usable login"
                    );
                }
                Ok(usable)
            }
            _ => {
                let Ok(credentials) = serde_json::from_str::<serde_json::Value>(contents) else {
                    return Ok(true);
                };
                if Self::json_api_key_material_for_agent(agent, &credentials)
                    == RemoteApiKeyMaterial::PlaceholderOnly
                {
                    tracing::warn!(
                        path = %path.display(),
                        agent = %agent.cli_arg(),
                        "Skipping credential file for remote executor because it contains only a placeholder API key"
                    );
                    return Ok(false);
                }
                Ok(true)
            }
        }
    }

    pub(super) fn claude_remote_credentials_are_usable(
        credentials: &serde_json::Value,
        path: &Path,
    ) -> bool {
        let api_key_material =
            Self::json_api_key_material_for_agent(AgentSoftware::Claude, credentials);
        if api_key_material == RemoteApiKeyMaterial::Usable {
            return true;
        }

        match ah_credentials::claude::assess_claude_oauth(credentials, chrono::Utc::now()) {
            Ok(Some(_)) => true,
            Ok(None) if api_key_material == RemoteApiKeyMaterial::PlaceholderOnly => {
                tracing::warn!(
                    path = %path.display(),
                    "Skipping Claude credential file for remote executor because it contains only a placeholder API key"
                );
                false
            }
            Ok(None) => {
                tracing::warn!(
                    path = %path.display(),
                    "Skipping Claude credential file for remote executor because it has no supported auth material"
                );
                false
            }
            Err(error) => {
                tracing::warn!(
                    path = %path.display(),
                    reason = ?error.kind(),
                    "Skipping Claude credential file that failed launch-readiness validation"
                );
                false
            }
        }
    }

    pub(super) fn codex_remote_credentials_are_usable(
        credentials: &serde_json::Value,
        path: &Path,
    ) -> bool {
        let api_key =
            ah_credentials::provider_headers::json_string_at(credentials, &["OPENAI_API_KEY"])
                .or_else(|| {
                    ah_credentials::provider_headers::json_string_at(credentials, &["api_key"])
                })
                .or_else(|| {
                    ah_credentials::provider_headers::json_string_at(credentials, &["apiKey"])
                });

        if api_key.as_deref().is_some_and(|key| !Self::api_key_is_known_placeholder(key)) {
            return true;
        }

        if ah_credentials::provider_headers::json_string_at(credentials, &["oauth", "access_token"])
            .or_else(|| {
                ah_credentials::provider_headers::json_string_at(
                    credentials,
                    &["tokens", "access_token"],
                )
            })
            .or_else(|| {
                ah_credentials::provider_headers::json_string_at(credentials, &["access_token"])
            })
            .or_else(|| {
                ah_credentials::provider_headers::json_string_at(credentials, &["accessToken"])
            })
            .is_some()
        {
            return true;
        }

        if api_key.as_deref().is_some_and(Self::api_key_is_known_placeholder) {
            tracing::warn!(
                path = %path.display(),
                "Skipping Codex credential file for remote executor because it contains only a placeholder API key"
            );
            return false;
        }

        tracing::warn!(
            path = %path.display(),
            "Skipping Codex credential file for remote executor because it has no supported auth material"
        );
        false
    }

    pub(super) fn json_api_key_material_for_agent(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> RemoteApiKeyMaterial {
        let names = Self::placeholder_sensitive_api_key_names_for_agent(agent);
        Self::json_api_key_material_for_names(credentials, names)
    }

    pub(super) fn json_api_key_material_for_names(
        value: &serde_json::Value,
        names: &[&str],
    ) -> RemoteApiKeyMaterial {
        let mut material = RemoteApiKeyMaterial::None;
        Self::collect_json_api_key_material(value, names, &mut material);
        material
    }

    pub(super) fn collect_json_api_key_material(
        value: &serde_json::Value,
        names: &[&str],
        material: &mut RemoteApiKeyMaterial,
    ) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, nested) in map {
                    if names.contains(&key.as_str()) {
                        if let Some(value) = nested.as_str() {
                            let trimmed = value.trim();
                            if !trimmed.is_empty() {
                                if Self::api_key_is_known_placeholder(trimmed) {
                                    if *material == RemoteApiKeyMaterial::None {
                                        *material = RemoteApiKeyMaterial::PlaceholderOnly;
                                    }
                                } else {
                                    *material = RemoteApiKeyMaterial::Usable;
                                }
                            }
                        }
                    }
                    if *material != RemoteApiKeyMaterial::Usable {
                        Self::collect_json_api_key_material(nested, names, material);
                    }
                }
            }
            serde_json::Value::Array(values) => {
                for nested in values {
                    if *material == RemoteApiKeyMaterial::Usable {
                        return;
                    }
                    Self::collect_json_api_key_material(nested, names, material);
                }
            }
            _ => {}
        }
    }

    /// The one list lives in [`ah_agents::llm_credentials`].
    ///
    /// This was a second copy of the same strings, kept in step with
    /// `ah-agents`' `codex_api_key_is_known_placeholder` by hand. A
    /// security-relevant list with two owners drifts, and the copy that drifts
    /// LOW is the one that lets a placeholder through as a usable credential —
    /// so the values have one owner and both callers ask it.
    pub(super) fn api_key_is_known_placeholder(api_key: &str) -> bool {
        ah_agents::llm_credentials::is_known_placeholder_api_key(api_key)
    }

    pub(super) fn remote_credential_env_has_agent_auth(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        credential_env: &[AgentCredentialEnv],
    ) -> bool {
        let auth_names: &[&str] = match agent {
            AgentSoftware::Claude => &[
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ],
            AgentSoftware::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY"],
            AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            AgentSoftware::Qwen => &["QWEN_API_KEY", "OPENAI_API_KEY"],
            AgentSoftware::Goose => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "GOOSE_OPENAI_API_KEY",
                "GOOSE_ANTHROPIC_API_KEY",
                "GOOSE_GOOGLE_API_KEY",
                "GOOSE_GEMINI_API_KEY",
            ],
            AgentSoftware::Opencode => &[
                "OPENAI_API_KEY",
                "ANTHROPIC_API_KEY",
                "GOOGLE_API_KEY",
                "GEMINI_API_KEY",
                "OPENCODE_API_KEY",
            ],
            AgentSoftware::Grok => &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"],
            AgentSoftware::Muse => &["META_API_KEY"],
            AgentSoftware::MinimaxCode => &["MCODE_PROVIDER_API_KEY"],
            // agy has no API-key env surface; credentials are the stored OAuth
            // token, reached by relocating GEMINI_DIR.
            AgentSoftware::AntiGravity => &[],
            AgentSoftware::Copilot => &[
                "GH_TOKEN",
                "GITHUB_TOKEN",
                "COPILOT_GITHUB_TOKEN",
                "GITHUB_COPILOT_TOKEN",
                "COPILOT_PROVIDER_API_KEY",
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                &["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN"]
            }
            _ => &[],
        };
        credential_env.iter().any(|entry| {
            if !auth_names.contains(&entry.name.as_str()) || entry.value.trim().is_empty() {
                return false;
            }
            if !Self::remote_credential_env_entry_is_usable(
                agent,
                config,
                &entry.name,
                &entry.value,
            ) {
                return false;
            }
            true
        })
    }

    pub(super) fn ensure_remote_noninteractive_credentials(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        credential_files: &[AgentCredentialFile],
        credential_env: &[AgentCredentialEnv],
    ) -> anyhow::Result<()> {
        if config.interactive {
            return Ok(());
        }

        if !agent_needs_scoped_credentials(agent)
            || !credential_files.is_empty()
            || Self::remote_credential_env_has_agent_auth(agent, config, credential_env)
        {
            return Ok(());
        }

        anyhow::bail!(
            "No usable scoped credentials found for non-interactive remote {} launch. \
             Refresh or select an Agent Harbor credential account, provide a supported API-key \
             environment variable, or use an agent with active credentials before starting a \
             VM/devcontainer session.",
            agent.cli_arg()
        );
    }

    pub(super) async fn remote_credentials_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>)> {
        let credential_files = Self::remote_credential_files_for_config(agent, config).await?;
        let credential_env = Self::remote_credential_env_for_config(agent, config);
        Ok((credential_files, credential_env))
    }

    pub(super) async fn checked_remote_credentials_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>)> {
        let (credential_files, credential_env) =
            Self::remote_credentials_for_config(agent, config).await?;
        Self::ensure_remote_noninteractive_credentials(
            agent,
            config,
            &credential_files,
            &credential_env,
        )?;
        Ok((credential_files, credential_env))
    }

    pub(super) fn selected_projected_claude_credential_path(
        config: &AgentLaunchConfig,
    ) -> Option<PathBuf> {
        // Do not use process-environment fallback here. build_agent_config adds
        // this launch-local signal only after it projects a resolved account;
        // an ordinary HOME credential discovered by environment fallback must
        // retain its existing precedence relative to ambient API keys.
        config
            .env_vars
            .iter()
            .rev()
            .find(|(name, _)| name == CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }

    pub(super) fn claude_credential_preflight_error() -> anyhow::Error {
        anyhow::anyhow!(CLAUDE_CREDENTIAL_PREFLIGHT_ERROR)
    }

    /// Identify the authoritative selected Claude credential projection and
    /// refresh OAuth, when necessary and possible, before provider credential
    /// capture or remote provisioning.
    ///
    /// The injected operation is deliberately narrower than an endpoint
    /// override: production always supplies the provider-pinned refresh API,
    /// while tests can deterministically exercise ordering and failures without
    /// sending credentials over the network.
    pub(super) async fn refresh_projected_claude_oauth_with<R, RFut>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        refresh: R,
    ) -> anyhow::Result<bool>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
    {
        Self::refresh_projected_claude_oauth_in_context_with(
            agent,
            config,
            ClaudeCredentialPreflightContext::DirectRemoteLaunch,
            refresh,
        )
        .await
    }

    pub(super) async fn refresh_projected_claude_oauth_in_context_with<R, RFut>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        context: ClaudeCredentialPreflightContext,
        refresh: R,
    ) -> anyhow::Result<bool>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
    {
        if agent != AgentSoftware::Claude {
            return Ok(false);
        }
        if context == ClaudeCredentialPreflightContext::DirectRemoteLaunch
            && (config.interactive || config.api_server.is_some())
        {
            return Ok(false);
        }

        let has_explicit_config_api_key = !config.api_key_is_placeholder
            && config.api_key.as_deref().is_some_and(|value| !value.trim().is_empty());
        let has_explicit_env_auth = config.env_vars.iter().any(|(name, value)| {
            Self::credential_env_allowlist(agent).contains(&name.as_str())
                && ah_agents::llm_credentials::is_credential_alias(agent.cli_arg(), name)
                && !value.trim().is_empty()
                && !Self::api_key_is_known_placeholder(value)
        });
        // During managed-proxy setup the proxy URL replaces a pending direct
        // API server, and these auth fields become proxy-session inputs rather
        // than overrides for the selected provider account. Interactivity also
        // cannot repair provider headers after prepare_proxy_session captures
        // them. Direct launches retain their bypasses above and here.
        if context == ClaudeCredentialPreflightContext::DirectRemoteLaunch
            && (has_explicit_config_api_key || has_explicit_env_auth)
        {
            return Ok(false);
        }

        let Some(path) = Self::selected_projected_claude_credential_path(config) else {
            return Ok(false);
        };
        // The projection is the launch home's own file, or, for a host-home
        // launch, the file in the account's AH-owned projection home.
        let expected_path = config.home_dir.join(Self::agent_home_credential_relative_path(agent));
        if path != expected_path
            && !host_home_projection::is_projected_credential_path(agent, &path)
        {
            tracing::warn!(
                "Selected Claude credential projection did not match the managed agent-home path"
            );
            return Err(Self::claude_credential_preflight_error());
        }

        let metadata = tokio::fs::metadata(&path).await.map_err(|_| {
            tracing::warn!("Selected Claude credential projection could not be inspected");
            Self::claude_credential_preflight_error()
        })?;
        if !metadata.is_file() || metadata.len() > MAX_REMOTE_CREDENTIAL_FILE_BYTES {
            tracing::warn!(
                "Selected Claude credential projection was not a usable credential file"
            );
            return Err(Self::claude_credential_preflight_error());
        }

        // Classify only enough to avoid routing API-key credentials through
        // the OAuth refresh implementation. The final consumer independently
        // re-reads after refresh: either proxy account capture or the remote
        // credential payload receives the persisted token, not this snapshot.
        let contents = tokio::fs::read_to_string(&path).await.map_err(|_| {
            tracing::warn!("Selected Claude credential projection could not be read");
            Self::claude_credential_preflight_error()
        })?;
        let credentials = serde_json::from_str::<serde_json::Value>(&contents).map_err(|_| {
            tracing::warn!("Selected Claude credential projection did not contain valid JSON");
            Self::claude_credential_preflight_error()
        })?;
        if Self::json_api_key_material_for_agent(agent, &credentials)
            == RemoteApiKeyMaterial::Usable
        {
            // Credentials-Management.md, "Credential Precedence for Proxied
            // Agent Sessions": a resolved account is tier 1 and ambient
            // exported credentials are tier 2. API-key projections therefore
            // remain authoritative even though they need no OAuth refresh.
            return Ok(true);
        }
        let assessment =
            ah_credentials::claude::assess_claude_oauth(&credentials, chrono::Utc::now()).map_err(
                |error| {
                    tracing::warn!(
                        reason = ?error.kind(),
                        "Selected Claude OAuth projection failed launch-readiness validation"
                    );
                    Self::claude_credential_preflight_error()
                },
            )?;
        let Some(assessment) = assessment else {
            tracing::warn!(
                "Selected Claude credential projection had no supported credential material"
            );
            return Err(Self::claude_credential_preflight_error());
        };
        if assessment.state == ah_credentials::claude::ClaudeOAuthState::Current {
            return Ok(true);
        }

        refresh(path).await.map(|_| true).map_err(|_| {
            tracing::warn!("Claude OAuth refresh failed during launch preflight");
            Self::claude_credential_preflight_error()
        })
    }

    pub(super) async fn prepare_proxy_session_for_launch_with<R, RFut, P, PFut, T>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        refresh: R,
        prepare_proxy_session: P,
    ) -> anyhow::Result<T>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
        P: FnOnce() -> PFut,
        PFut: Future<Output = anyhow::Result<T>>,
    {
        Self::refresh_projected_claude_oauth_in_context_with(
            agent,
            config,
            ClaudeCredentialPreflightContext::ManagedProxyProviderCapture,
            refresh,
        )
        .await?;

        // The production callback enters prepare_proxy_session, whose account
        // reader re-reads the selected material after any refresh above.
        prepare_proxy_session().await
    }

    /// Complete credential preflight and collection before entering a remote
    /// launch's starting-point phase.
    pub(super) async fn prepare_remote_launch_with<R, RFut, N, NFut, T>(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
        refresh: R,
        next_phase: N,
    ) -> anyhow::Result<((Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>), T)>
    where
        R: FnOnce(PathBuf) -> RFut,
        RFut: Future<Output = Result<bool, String>>,
        N: FnOnce() -> NFut,
        NFut: Future<Output = anyhow::Result<T>>,
    {
        let selected_claude_projection =
            Self::refresh_projected_claude_oauth_with(agent, config, refresh).await?;
        let remote_credentials = Self::remote_credentials_for_config(agent, config).await;
        let (credential_files, mut credential_env) = if selected_claude_projection {
            remote_credentials.map_err(|_| Self::claude_credential_preflight_error())?
        } else {
            remote_credentials?
        };
        if selected_claude_projection {
            credential_env.retain(|entry| {
                !ah_agents::llm_credentials::is_credential_alias(agent.cli_arg(), &entry.name)
            });
        }
        Self::ensure_remote_noninteractive_credentials(
            agent,
            config,
            &credential_files,
            &credential_env,
        )?;
        let remote_credentials = (credential_files, credential_env);
        let next = next_phase().await?;
        Ok((remote_credentials, next))
    }

    pub(super) fn codex_native_config_paths_for_remote_model(
        config: &AgentLaunchConfig,
    ) -> Vec<PathBuf> {
        let mut paths = vec![config.home_dir.join(".codex/config.toml")];

        if let Ok(codex_home) = std::env::var("CODEX_HOME") {
            let codex_home = codex_home.trim();
            if !codex_home.is_empty() {
                paths.push(PathBuf::from(codex_home).join("config.toml"));
            }
        }

        if let Ok(home) = std::env::var("HOME") {
            let home = home.trim();
            if !home.is_empty() {
                paths.push(PathBuf::from(home).join(".codex/config.toml"));
            }
        }

        let mut unique_paths = Vec::new();
        for path in paths {
            if !unique_paths.iter().any(|seen| seen == &path) {
                unique_paths.push(path);
            }
        }
        unique_paths
    }

    pub(super) async fn codex_native_model_for_remote_launch(
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Option<String>> {
        for path in Self::codex_native_config_paths_for_remote_model(config) {
            let content = match tokio::fs::read_to_string(&path).await {
                Ok(content) => content,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("Failed to read Codex config '{}'", path.display())
                    });
                }
            };

            let value: toml::Value = toml::from_str(&content)
                .with_context(|| format!("Failed to parse Codex config '{}'", path.display()))?;
            let Some(model) = value.get("model") else {
                continue;
            };
            let Some(model) = model.as_str() else {
                anyhow::bail!(
                    "Codex config '{}' has a non-string top-level model value",
                    path.display()
                );
            };
            let model = model.trim();
            if model.is_empty() {
                continue;
            }

            return Ok(Some(
                ah_agents::codex::normalize_model_id_for_launch(model).to_string(),
            ));
        }

        Ok(None)
    }

    pub(super) async fn remote_model_for_config(
        agent: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Option<String>> {
        if let Some(model) = config.model.as_deref() {
            let model = match agent {
                AgentSoftware::Codex => ah_agents::codex::normalize_model_id_for_launch(model),
                _ => model.trim(),
            };
            return Ok((!model.is_empty()).then(|| model.to_string()));
        }

        match agent {
            AgentSoftware::Codex => Self::codex_native_model_for_remote_launch(config).await,
            _ => Ok(None),
        }
    }
}
