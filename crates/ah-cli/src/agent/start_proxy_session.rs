// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch's LLM API proxy session: preparing it, binding its accounts
//! and their limit recording, the credential material and alternates it may
//! switch to, base-URL cloaking, and the model mappings it applies.
//!
//! Moved out of `start.rs` unchanged to keep it within the repository's
//! file-size limit.

use super::*;

impl AgentStartArgs {
    /// Prepare a session with the LLM API proxy.
    ///
    /// Under a repository LLM policy (RAR3) the proxy session is confined to
    /// it: the provider the proxy routes the session's models to must be an
    /// allowed provider, static switching alternates are only permitted
    /// accounts, and the dynamic credential source carries the permitted
    /// account list so a mid-session reload cannot pick up an excluded one.
    pub(super) async fn prepare_proxy_session(
        &self,
        proxy_url: &str,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<String> {
        // Generate or use provided API key for session
        let session_api_key = self.llm_api_key.clone().unwrap_or_else(|| {
            // Generate a random API key for the session
            format!("sk-session-{}", uuid::Uuid::new_v4().simple())
        });

        let credential_materials = self
            .proxy_credential_materials(
                agent,
                agent_software,
                resolved_credentials,
                repo_llm_policy,
            )
            .await?;

        // Proxy model routing: every model mapping below routes to this one
        // provider, so it must be one the governed repositories allow.
        if let Some(policy) = repo_llm_policy {
            let provider = credential_materials.provider_kind.upstream_provider();
            if !policy.permits_provider(provider) {
                anyhow::bail!(
                    "{}: the LLM API proxy would route this session to {}, which the session's \
                     governed repositories [{}] do not allow (allowed providers: {})",
                    ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                    credential_materials.provider_kind.name(),
                    policy.governed_repositories.join(", "),
                    policy.allowed_providers.join(", ")
                );
            }
        }

        let provider_name = credential_materials.provider_kind.name();
        let base_url = credential_materials.provider_kind.base_url();
        let model_mappings = Self::proxy_model_mappings(credential_materials.provider_kind);

        // ACS-M2, decision Q3: the base-URL proxy can send a subscription
        // login only under a forged client identity, so such a session runs
        // only under the cloaking opt-in, and is refused here, before the
        // proxy is asked for anything and before the agent starts.
        let cloaking = Self::base_url_cloaking_for_launch(
            credential_materials.credential_info.auth_mode,
            self.base_url_cloaking_allowed(),
        )?;
        let auth_mode_str =
            Self::proxy_auth_mode_str(credential_materials.credential_info.auth_mode);
        let provider_headers = ah_credentials::provider_headers::provider_headers(
            provider_name,
            &credential_materials.credential_info,
        );
        let alternate_credentials_json: Vec<serde_json::Value> = credential_materials
            .alternate_credentials
            .iter()
            .enumerate()
            .map(|(index, credential)| {
                json!({
                    "account_name": credential.account_name,
                    "headers": ah_credentials::provider_headers::provider_headers(
                        credential.provider_kind.name(),
                        &credential.credential_info,
                    ),
                    "priority": (index + 1) as u32
                })
            })
            .collect();
        let alternate_credential_count = alternate_credentials_json.len();
        let dynamic_credential_source_enabled =
            credential_materials.dynamic_credential_source.is_some();
        let auto_switch_enabled =
            alternate_credential_count > 0 || dynamic_credential_source_enabled;

        // RAR5: the wait-out threshold and the session the proxy session
        // serves, so a rate/usage limit is waited out or switched within the
        // session's policy, and the switch re-binds its durable account.
        let wait_out = self.resolved_wait_out()?;
        let rate_limit_wait_out = llm_api_proxy::rate_limit_wait::RateLimitWaitSettings {
            wait_out_session_limit_up_to_secs: Some(wait_out.threshold.as_secs()),
            agent: Some(agent_software),
        };
        let session_account_binding = self.proxy_session_account_binding_for(
            proxy_url,
            &credential_materials,
            resolved_credentials,
            repo_llm_policy,
        );

        // Prepare session with proxy using new API format
        let client = Client::new();
        let prepare_url = format!("{}/prepare-session", proxy_url.trim_end_matches('/'));

        let request_body = json!({
            "api_key": session_api_key,
            "providers": [
                {
                    "name": provider_name,
                    "base_url": base_url,
                    "headers": provider_headers,
                    "auth_mode": auth_mode_str,
                    // The proxy's own check of the same opt-in: it refuses
                    // the forged path for a provider without it.
                    "cloaking": cloaking,
                    "alternate_credentials": alternate_credentials_json,
                    "dynamic_credential_source": credential_materials.dynamic_credential_source.clone()
                }
            ],
            "model_mappings": model_mappings,
            "default_provider": provider_name,
            "auto_switch_enabled": auto_switch_enabled,
            "rate_limit_wait_out": rate_limit_wait_out,
            "session_account_binding": session_account_binding,
            // Agent Notification Channel M9: the proxy bootstraps `ah agent
            // monitor` on this session's first request (`null`: it does not).
            "monitor_bootstrap": self.monitor_bootstrap,
            // Agent Notification Channel M5: the proxy appends the session's
            // queued events to its responses (`null`: it does not).
            "proxy_note": self.proxy_note
        });

        let response = client
            .post(&prepare_url)
            .json(&request_body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to prepare proxy session: {}", e))?;

        if !response.status().is_success() {
            let error_text = response.text().await.unwrap_or_default();
            return Err(anyhow::anyhow!(
                "Proxy session preparation failed: {}",
                error_text
            ));
        }

        let response_body: serde_json::Value = response
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("Failed to parse proxy response: {}", e))?;

        tracing::info!(
            primary_account = %credential_materials.primary_account_name,
            alternate_credentials = alternate_credential_count,
            dynamic_credentials = dynamic_credential_source_enabled,
            auto_switch_enabled,
            "Proxy session prepared successfully"
        );
        if let Some(session_id) = response_body.get("session_id").and_then(|v| v.as_str()) {
            tracing::info!(session_id = %session_id, "Proxy session created");
        }

        Ok(session_api_key)
    }

    /// The launch's `wait-out-session-limit-up-to` (flag, then
    /// `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO`, then the merged
    /// configuration, then 15m).
    pub(super) fn resolved_wait_out(
        &self,
    ) -> anyhow::Result<crate::agent::wait_out::ResolvedWaitOut> {
        use crate::agent::wait_out::{
            WAIT_OUT_ENV, configured_wait_out, resolve_wait_out_threshold,
        };
        let env = std::env::var(WAIT_OUT_ENV).ok();
        // The configuration is only consulted when neither override is set.
        let config = if self.wait_out_session_limit_up_to.is_none()
            && env.as_deref().is_none_or(|value| value.trim().is_empty())
        {
            let start = match &self.cwd {
                Some(cwd) => cwd.clone(),
                None => std::env::current_dir().context("reading the working directory")?,
            };
            let root = config_core::paths::discover_repo_root(&start).unwrap_or(start);
            crate::config::load_config(Some(&root.to_string_lossy()), None, None)
                .context("loading credentials.switching.wait-out-session-limit-up-to")?
                .resolved_json
        } else {
            serde_json::Value::Null
        };
        let resolved = resolve_wait_out_threshold(
            self.wait_out_session_limit_up_to.as_deref(),
            env.as_deref(),
            configured_wait_out(&config),
        )?;
        tracing::info!(
            threshold_secs = resolved.threshold.as_secs(),
            source = ?resolved.source,
            "Resolved wait-out-session-limit-up-to for the session's credential switcher"
        );
        Ok(resolved)
    }

    /// Whether the proxy at `proxy_url` may be handed the launch's breakage
    /// outbox coordinates (Account Limits Dashboard AL26): only a proxy on
    /// this host, over loopback. `/prepare-session` is plain HTTP, so a
    /// proxy elsewhere (`--llm-api-proxy-url` naming another machine) would
    /// receive the daemon's GUI token in clear, and its own daemon is not
    /// the one the token belongs to anyway.
    pub(super) fn proxy_may_report_breakage(proxy_url: &str) -> bool {
        llm_api_proxy::breakage_outbox::is_loopback_http_url(proxy_url)
    }

    /// [`Self::proxy_session_account_binding`] for the proxy at `proxy_url`:
    /// without the breakage outbox coordinates unless that proxy is on this
    /// host ([`Self::proxy_may_report_breakage`]).
    pub(super) fn proxy_session_account_binding_for(
        &self,
        proxy_url: &str,
        credential_materials: &ProxyCredentialSessionMaterials,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> Option<llm_api_proxy::rate_limit_wait::SessionAccountBinding> {
        let mut binding = self.proxy_session_account_binding(
            credential_materials,
            resolved_credentials,
            repo_llm_policy,
        )?;
        if !Self::proxy_may_report_breakage(proxy_url) {
            binding.breakage_outbox = None;
        }
        Some(binding)
    }

    /// The `/prepare-session` `session_account_binding`: the session row the
    /// proxy session updates and the policy it switches within. `None` for an
    /// environment-credential launch (no stored account to bind).
    pub(super) fn proxy_session_account_binding(
        &self,
        credential_materials: &ProxyCredentialSessionMaterials,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> Option<llm_api_proxy::rate_limit_wait::SessionAccountBinding> {
        let ResolvedCredentials::Account(account) = resolved_credentials else {
            return None;
        };
        let registry = self.launch_affinity.registry.clone();
        // Account Limits Dashboard AL2: the proxy records the limit headers of
        // the session's responses into its database under this device's id.
        let device_id = registry.as_ref().and_then(|_| Self::proxy_limit_device_id());
        // AL9: a launch without a daemon session row still names the daemon
        // database (when it exists), for the wait-out's cached reset fallback
        // to read. With no session id the proxy persists no account ledger,
        // and with no device id it records nothing, exactly as before.
        let database = match registry.as_ref() {
            Some(registry) => Some(registry.database.clone()),
            None => self.launch_affinity.daemon_database.clone().filter(|path| path.is_file()),
        };
        // AL26: the breakage outbox only with a recorder (a device id), and
        // only while the consent gate is on (the lease exists only then).
        let breakage_outbox = device_id
            .as_ref()
            .and(self.launch_affinity.breakage_outbox_lease.as_ref())
            .map(crate::breakage_reports_cmd::BreakageOutboxLease::coordinates);
        Some(llm_api_proxy::rate_limit_wait::SessionAccountBinding {
            session_id: registry.as_ref().map(|registry| registry.session_id.clone()),
            database,
            org_id: None,
            associated_account: Some(credential_materials.primary_account_name.clone()),
            provider: credential_materials
                .provider_kind
                .upstream_provider()
                .map(|provider| provider.id().to_string()),
            permitted_accounts: Self::proxy_permitted_accounts(
                account.as_ref(),
                repo_llm_policy,
                self.launch_affinity.persisted.as_ref(),
            ),
            preferred_accounts: repo_llm_policy
                .map(|policy| policy.preferred_accounts.clone())
                .unwrap_or_default(),
            device_id,
            // SDS7: a resumed or forked session's governing set travels into
            // the proxy session; the proxy refreshes it from the row before
            // every switch decision.
            governing_data_sources: self
                .launch_affinity
                .persisted
                .as_ref()
                .map(|affinity| affinity.governing_data_sources.clone())
                .unwrap_or_default(),
            breakage_outbox,
        })
    }

    /// What this launch's transparent-capture wrapper records limits with
    /// (Account Limits Dashboard AL2b, spec § "Rank 1: passive recording in
    /// the proxy"): the daemon database this launch resolved, this device's
    /// id ([`Self::proxy_limit_device_id`], the one the base-URL path uses)
    /// and `projected_account`, the stored account whose registry credential
    /// [`Self::build_agent_config_projecting`] projected into the agent's
    /// home, for `agent_software`. An account picked by selection (no
    /// `--account`: a policy, the highest remaining limit, a continuation's
    /// re-binding) is projected, and so recorded, exactly as a named one.
    ///
    /// `None` — nothing is recorded — without a projected account: an
    /// environment-credential launch (a host-home launch on the host login
    /// included), and an implicit account whose unreadable credential fell
    /// back to the environment's or the host login, present a credential
    /// Agent Harbor cannot name. A
    /// launch that is not capture-wrapped never uses the recording, so its
    /// device id is not resolved either.
    ///
    /// A launch on the host records into the daemon database (sink (a)). A
    /// sandboxed launch runs its capture wrapper inside the sandbox, where
    /// every profile hides `daemon.sqlite` (`specs/Sensitive-Data-Sources.md`
    /// § "The sandbox removes every other path"), so on Linux and macOS it
    /// posts to the daemon's ingest route instead (sink (b), milestone AL2c)
    /// with a limit-ingest token the daemon mints for it; on Linux that token
    /// lives on a control connection this launch holds in
    /// `launch_affinity.account_limits_ingest_lease`, so it dies with the
    /// launch. A devcontainer or VM has no route to this host's session
    /// listener and records nothing, rather than writing behind a mask.
    pub(super) async fn account_limits_recording_for_launch(
        &mut self,
        agent_software: AgentSoftware,
        projected_account: Option<&str>,
    ) -> Option<crate::agent_launchers::AccountLimitsRecording> {
        if !self.request_capture_should_wrap_agent(agent_software) {
            return None;
        }
        match self.execution_target() {
            // Sink (a): the wrapper runs on the host and writes the daemon
            // database (milestone AL2b).
            ExecutionTarget::Host => {
                // RA-M1b S3: while a daemon answers it commits the proxy's
                // observations (the capability it mints); without one the
                // wrapper writes the database itself, as before.
                let session_id = self
                    .session_id
                    .clone()
                    .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
                let lease = std::sync::Mutex::new(None);
                let recording =
                    crate::agent_launchers::AccountLimitsRecording::for_launch_via_daemon(
                        agent_software,
                        projected_account,
                        self.launch_affinity.daemon_database.as_deref(),
                        |account| async {
                            match mint_limit_ingest_capability(
                                session_id,
                                account,
                                LIMIT_INGEST_BIND_TO_CONNECTION,
                            )
                            .await
                            {
                                LimitIngestMint::Minted(capability, connection) => {
                                    if let Ok(mut slot) = lease.lock() {
                                        *slot = connection;
                                    }
                                    crate::agent_launchers::CapabilityAnswer::Minted(capability)
                                }
                                LimitIngestMint::NotReached => {
                                    crate::agent_launchers::CapabilityAnswer::NotReached
                                }
                                LimitIngestMint::Refused => {
                                    crate::agent_launchers::CapabilityAnswer::Refused
                                }
                            }
                        },
                        Self::proxy_limit_device_id,
                    )
                    .await;
                // Held for as long as this launch runs; dropped with it.
                self.launch_affinity.account_limits_ingest_lease =
                    lease.into_inner().ok().flatten();
                // AL22: the wrapper on the host also reports breakage over the
                // daemon's outbox route, while reporting is on.
                if recording.is_some() {
                    self.launch_affinity.breakage_outbox_lease =
                        crate::breakage_reports_cmd::breakage_outbox_lease_for_launch().await;
                }
                recording
            }
            // Sink (b): the wrapper runs inside the sandbox, which hides
            // `daemon.sqlite` (SDS1), so it posts to the daemon's session
            // listener instead (milestone AL2c). The Linux arm carries the
            // listener across the sandbox as it carries the session's own
            // (SDS5), and the macOS arm passes the wrapper's environment
            // through unchanged.
            ExecutionTarget::LocalSandbox
                if cfg!(any(target_os = "linux", target_os = "macos")) =>
            {
                let session_id = self
                    .session_id
                    .clone()
                    .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
                let lease = std::sync::Mutex::new(None);
                let recording =
                    crate::agent_launchers::AccountLimitsRecording::for_session_listener(
                        agent_software,
                        projected_account,
                        |account| async {
                            let LimitIngestMint::Minted(capability, connection) =
                                mint_limit_ingest_capability(
                                    session_id,
                                    account,
                                    LIMIT_INGEST_BIND_TO_CONNECTION,
                                )
                                .await
                            else {
                                return None;
                            };
                            if let Ok(mut slot) = lease.lock() {
                                *slot = connection;
                            }
                            Some(capability)
                        },
                        Self::proxy_limit_device_id,
                    )
                    .await;
                // Held for as long as this launch runs; dropped with it.
                self.launch_affinity.account_limits_ingest_lease =
                    lease.into_inner().ok().flatten();
                recording
            }
            target => {
                // A devcontainer or VM runs the wrapper away from this host's
                // loopback session listener (and the Windows sandbox has no
                // route to it), so such a launch records nothing.
                tracing::debug!(
                    agent = %agent_software,
                    target = ?target,
                    "account limits: this launch's capture wrapper reaches neither the daemon \
                     database nor its session listener, so it records no limits"
                );
                None
            }
        }
    }

    /// This device's id for the proxy's limit observations
    /// (`specs/Account-Limits-Dashboard.md` § Rank 1), or `None` when it
    /// cannot be resolved: the session then runs without passive limit
    /// recording, never without its proxy.
    pub(super) fn proxy_limit_device_id() -> Option<String> {
        let resolved = crate::config::load_config(None, None, None)
            .and_then(|config| crate::servers_proxy::this_device_id(&config));
        match resolved {
            Ok(device_id) => Some(device_id),
            Err(error) => {
                tracing::debug!(
                    error = %format!("{error:#}"),
                    "account limits: no device id, so the proxy records no limit headers"
                );
                None
            }
        }
    }

    pub(super) async fn proxy_credential_materials(
        &self,
        agent: &dyn AgentExecutor,
        agent_software: AgentSoftware,
        resolved_credentials: &ResolvedCredentials,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<ProxyCredentialSessionMaterials> {
        match resolved_credentials {
            ResolvedCredentials::Account(account) => {
                let credentials_config = self.load_credentials_config()?;
                let (provider_kind, primary) = self
                    .read_proxy_account_credential_info(&credentials_config, account.as_ref())
                    .await?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Stored credentials for account '{}' cannot be converted into proxy authentication headers for {:?}",
                            account.name,
                            agent_software
                        )
                    })?;
                let alternates = self
                    .proxy_alternate_credentials(
                        &credentials_config,
                        account.as_ref(),
                        provider_kind,
                        primary.auth_mode,
                        repo_llm_policy,
                    )
                    .await?;
                let dynamic_credential_source = Some(self.proxy_dynamic_credential_source(
                    &credentials_config,
                    account.as_ref(),
                    provider_kind,
                    primary.auth_mode,
                    repo_llm_policy,
                )?);
                Ok(ProxyCredentialSessionMaterials {
                    primary_account_name: account.name.clone(),
                    provider_kind,
                    credential_info: primary,
                    alternate_credentials: alternates,
                    dynamic_credential_source,
                })
            }
            ResolvedCredentials::EnvironmentFallback => {
                let credential_info = agent.get_credential_info().await?;
                let credential_info = credential_info.ok_or_else(|| {
                    anyhow::anyhow!(
                        "No API credentials found for agent {:?}. Please ensure credentials are available.",
                        agent_software
                    )
                })?;
                Ok(ProxyCredentialSessionMaterials {
                    primary_account_name: "environment".to_string(),
                    provider_kind: ProxyProviderKind::default_for_agent(agent_software),
                    credential_info,
                    alternate_credentials: Vec::new(),
                    dynamic_credential_source: None,
                })
            }
        }
    }

    pub(super) fn proxy_dynamic_credential_source(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        primary_account: &ah_credentials::Account,
        provider_kind: ProxyProviderKind,
        auth_mode: AgentAuthMode,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<serde_json::Value> {
        let credentials_storage_path = credentials_config
            .storage_dir()
            .context("Failed to resolve credential storage path for proxy dynamic switching")?;

        let primary_credential_path = if self.home_isolation.enabled() {
            let agent_home = self.build_home_dir(primary_account.agent)?;
            Some(Self::agent_home_credential_path(
                &agent_home,
                primary_account.agent,
            ))
        } else {
            None
        };

        Ok(json!({
            "agent": primary_account.agent,
            "primary_account_name": primary_account.name.clone(),
            "provider_name": provider_kind.name(),
            "auth_mode": Self::proxy_auth_mode_str(auth_mode),
            "credentials_storage_path": credentials_storage_path,
            "primary_credential_path": primary_credential_path,
            "permitted_accounts": Self::proxy_permitted_accounts(
                primary_account,
                repo_llm_policy,
                self.launch_affinity.persisted.as_ref(),
            ),
            "preferred_accounts": repo_llm_policy
                .map(|policy| policy.preferred_accounts.clone())
                .unwrap_or_default(),
        }))
    }

    /// The account labels of `primary_account`'s agent that the repository
    /// policy permits, for the proxy's dynamic credential reload; `None`
    /// (unrestricted) without a policy. A continuation's persisted
    /// (cumulative) policy narrows it further (`RAR4`): the resumed proxy is
    /// seeded with the session's persisted `EffectiveRepoLlmPolicy`.
    pub(super) fn proxy_permitted_accounts(
        primary_account: &ah_credentials::Account,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
        persisted: Option<&ah_domain_types::SessionAccountAffinity>,
    ) -> Option<Vec<String>> {
        let from_policy: Option<Vec<String>> = repo_llm_policy.map(|policy| {
            policy
                .permitted_for_agent(primary_account.agent.cli_arg())
                .map(|account| account.name.clone())
                .collect()
        });
        let persisted_accounts = persisted.and_then(|affinity| {
            affinity.effective_allowed_accounts.as_ref().map(|allowed| {
                let mut labels: Vec<String> = Vec::new();
                for token in allowed {
                    let label = ah_domain_types::account_label(token).to_string();
                    if !labels.contains(&label) {
                        labels.push(label);
                    }
                }
                labels
            })
        });
        match (from_policy, persisted_accounts) {
            (Some(policy), Some(persisted)) => {
                Some(policy.into_iter().filter(|name| persisted.contains(name)).collect())
            }
            (Some(policy), None) => Some(policy),
            (None, persisted) => persisted,
        }
    }

    pub(super) async fn proxy_alternate_credentials(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        primary_account: &ah_credentials::Account,
        primary_provider_kind: ProxyProviderKind,
        primary_auth_mode: AgentAuthMode,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<Vec<ProxyCredentialMaterial>> {
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        registry
            .load()
            .await
            .context("Failed to load credential registry for proxy alternates")?;

        // FC10: each alternate with until when it is known to be at a usage
        // limit, so the proxy's switcher, which takes alternates in list
        // order, tries every free account before one at its limit.
        let now = chrono::Utc::now();
        let mut alternates = Vec::new();
        for account in registry.active_accounts_for_agent(&primary_account.agent).await {
            if account.name == primary_account.name && account.agent == primary_account.agent {
                continue;
            }
            // A switching alternate receives the same repository content as the
            // primary, so it must be permitted by the governed repositories.
            if repo_llm_policy.is_some_and(|policy| !policy.permits_account(&account))
                || !crate::agent::session_affinity::persisted_permits(
                    self.launch_affinity.persisted.as_ref(),
                    &account,
                )
            {
                tracing::info!(
                    account = %account.name,
                    agent = ?account.agent,
                    "Skipping stored account as a proxy alternate because the session's governed repositories do not permit it"
                );
                continue;
            }

            match self.read_proxy_account_credential_info(credentials_config, &account).await {
                Ok(Some((provider_kind, credential_info))) => {
                    if !Self::proxy_alternate_is_compatible(
                        primary_provider_kind,
                        primary_auth_mode,
                        provider_kind,
                        credential_info.auth_mode,
                    ) {
                        tracing::warn!(
                            account = %account.name,
                            agent = ?account.agent,
                            primary_provider = primary_provider_kind.name(),
                            account_provider = provider_kind.name(),
                            primary_auth_mode = ?primary_auth_mode,
                            account_auth_mode = ?credential_info.auth_mode,
                            "Skipping stored account because its provider, auth shape, or billing mode differs from the primary proxy credential"
                        );
                        continue;
                    }

                    let limited_until = ah_credentials::LimitSnapshotSource::account_limits(
                        self.launch_affinity.limit_snapshots.as_ref(),
                        &account,
                    )
                    .limited_until(now);
                    alternates.push((
                        limited_until,
                        ProxyCredentialMaterial {
                            account_name: account.name,
                            provider_kind,
                            credential_info,
                        },
                    ));
                }
                Ok(None) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        "Skipping stored account because its credential format cannot be used by the proxy"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        error = %error,
                        "Skipping stored account because credentials could not be read for proxy switching"
                    );
                }
            }
        }

        // Free accounts first (registry order kept among them), then those at a
        // limit, the soonest to lift first.
        alternates.sort_by_key(|(limited_until, _)| (limited_until.is_some(), *limited_until));
        Ok(alternates.into_iter().map(|(_, material)| material).collect())
    }

    pub(super) fn proxy_alternate_is_compatible(
        primary_provider_kind: ProxyProviderKind,
        primary_auth_mode: AgentAuthMode,
        candidate_provider_kind: ProxyProviderKind,
        candidate_auth_mode: AgentAuthMode,
    ) -> bool {
        primary_provider_kind == candidate_provider_kind && primary_auth_mode == candidate_auth_mode
    }

    pub(super) async fn read_proxy_account_credential_info(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
    ) -> anyhow::Result<Option<(ProxyProviderKind, AgentCredentialInfo)>> {
        let material = self
            .read_stored_account_credentials_for_launch(credentials_config, account)
            .await
            .with_context(|| {
                format!(
                    "Failed to read credentials for stored account '{}'",
                    account.name
                )
            })?;

        Ok(
            ah_credentials::provider_headers::credential_info_from_stored(
                account.agent,
                &material.credentials,
            ),
        )
    }

    /// Write a stored Gemini OAuth account (the `{"oauth_creds.json": …,
    /// "google_accounts.json": …, "settings.json": …}` map that `ah credentials
    /// add/import/mint gemini` capture) back out as the files the Gemini CLI
    /// reads from `$HOME/.gemini/`. Returns whether anything was projected.
    ///
    /// The generic projection target for Gemini (`.credentials/gemini.json`) is
    /// not a path the Gemini CLI reads, so without this an OAuth account was
    /// stored but never usable at launch. `settings.json` is only written when
    /// the home has none, so per-home settings (e.g. onboarding skips) survive.
    pub(super) async fn project_gemini_oauth_files(
        agent_home: &Path,
        credentials: &serde_json::Value,
    ) -> anyhow::Result<bool> {
        let Some(map) = credentials.as_object() else {
            return Ok(false);
        };
        if !map.get("oauth_creds.json").is_some_and(serde_json::Value::is_object) {
            return Ok(false);
        }
        let gemini_dir = agent_home.join(".gemini");
        tokio::fs::create_dir_all(&gemini_dir)
            .await
            .with_context(|| format!("Failed to create {}", gemini_dir.display()))?;
        for file_name in ["oauth_creds.json", "google_accounts.json", "settings.json"] {
            let Some(content) = map.get(file_name) else {
                continue;
            };
            let target = gemini_dir.join(file_name);
            if file_name == "settings.json" && target.exists() {
                continue;
            }
            let json = serde_json::to_string_pretty(content)
                .context("Failed to serialize Gemini credential file")?;
            tokio::fs::write(&target, json)
                .await
                .with_context(|| format!("Failed to write {}", target.display()))?;
            Self::set_owner_read_write_permissions(&target).await?;
        }
        Ok(true)
    }

    /// Whether this launch's configuration opts into cloaking
    /// (`[credentials.interventions] cloaking = "on"` with
    /// `cloaking-risk-acknowledged = true`), as the policy floor resolves the
    /// two keys, so a repository's `.agents/config.toml` cannot opt in.
    ///
    /// A configuration that does not load opts into nothing: cloaking is
    /// off by default, and a launch that would need it is then refused
    /// rather than cloaked on a value nobody could read.
    pub(super) fn base_url_cloaking_allowed(&self) -> bool {
        let repo_path = self.session_repo_root();
        match crate::config::load_config(repo_path.as_deref(), None, None) {
            Ok(result) => result.clamped_keys.base_url_cloaking(),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    "Failed to load the configuration; the base-URL proxy does not cloak"
                );
                false
            }
        }
    }

    /// Whether a base-URL proxy session with a credential of `auth_mode`
    /// cloaks (`specs/3rd-Party-Agents/Credential-Switching.md`
    /// § Configuration flags (ACS-M2), decision Q3; review row 9).
    ///
    /// Only a subscription login needs cloaking on this path: the proxy
    /// sends it under Claude Code's or Codex's identity. With the opt-in it
    /// cloaks, and the disclaimer is printed once for the launch; without
    /// it the launch is refused with [`LLM_PROXY_CLOAKING_DISABLED`]. Any
    /// other credential never cloaks, whatever the configuration says.
    pub(super) fn base_url_cloaking_for_launch(
        auth_mode: AgentAuthMode,
        cloaking_allowed: bool,
    ) -> anyhow::Result<bool> {
        if auth_mode != AgentAuthMode::OAuthSubscription {
            return Ok(false);
        }
        if !cloaking_allowed {
            anyhow::bail!(
                "{LLM_PROXY_CLOAKING_DISABLED}: the LLM API proxy at --llm-api-proxy-url can send \
                 this session's subscription login only by making its requests look like another \
                 client (cloaking), which is off. Use an API key, run without \
                 --llm-api-proxy-url, or opt in with [credentials.interventions] cloaking = \"on\" \
                 and cloaking-risk-acknowledged = true in your own configuration"
            );
        }
        // The user's notice, not log noise: the "CLI user interface output"
        // escape hatch of `specs/Logging-Guidelines.md`.
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("{BASE_URL_CLOAKING_DISCLAIMER}");
        }
        Ok(true)
    }

    pub(super) fn proxy_auth_mode_str(auth_mode: AgentAuthMode) -> &'static str {
        match auth_mode {
            AgentAuthMode::ApiKey => "api_key",
            // Serde's snake_case spelling for OAuthSubscription is
            // `o_auth_subscription`; this must match llm-api-proxy's AuthMode.
            AgentAuthMode::OAuthSubscription => "o_auth_subscription",
            AgentAuthMode::BearerToken => "bearer_token",
        }
    }

    /// Routing patterns for the proxy session: which requests go to the
    /// session's provider. The proxy matches a pattern as a case-insensitive
    /// substring of the requested model, so a pattern cannot tell a family
    /// alias from a pinned ID that contains it (`sonnet` is inside
    /// `claude-sonnet-4-5-20250929`). The mappings therefore name no target
    /// model and every request keeps the model it asked for: an explicit model
    /// is never replaced, and any model is chosen when the agent is launched,
    /// not by the proxy (specs/Model-Selection.md).
    pub(super) fn proxy_model_mappings(provider_kind: ProxyProviderKind) -> Vec<serde_json::Value> {
        use ah_domain_types::model_defaults::identifiers;
        let provider = provider_kind.name();
        let patterns: &[&str] = match provider_kind {
            ProxyProviderKind::OpenAi => &["gpt", "qwen"],
            ProxyProviderKind::Anthropic => &[
                "claude",
                identifiers::FABLE,
                identifiers::OPUS,
                identifiers::SONNET,
                identifiers::HAIKU,
            ],
            ProxyProviderKind::Google => &["gemini"],
            ProxyProviderKind::GitHub => &["copilot"],
            ProxyProviderKind::Cursor => &["cursor", "gpt"],
            ProxyProviderKind::OpenRouter => &["gpt"],
            // Amp's model turns run on Amp's servers; no model maps to it.
            ProxyProviderKind::Amp => &[],
        };
        patterns
            .iter()
            .map(|pattern| json!({ "source_pattern": pattern, "provider": provider }))
            .collect()
    }
}
