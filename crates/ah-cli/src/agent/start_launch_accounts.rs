// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch's account and credentials: selecting the account, projecting
//! it into a `--home-isolation host` HOME, resolving the credentials the
//! agent runs with (stored accounts, the registry, fresher external host
//! logins), and the credential files an AH-managed agent HOME holds.
//!
//! Moved out of `start.rs` unchanged to keep it within the repository's
//! file-size limit.

use super::*;

impl AgentStartArgs {
    pub(super) fn is_unreadable_registry_credential_error(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| {
            let Some(error) = cause.downcast_ref::<ah_credentials::Error>() else {
                return false;
            };

            match error {
                ah_credentials::Error::FileCorruption(_) | ah_credentials::Error::Json(_) => true,
                ah_credentials::Error::Io(error)
                    if error.kind() == std::io::ErrorKind::NotFound =>
                {
                    true
                }
                _ => false,
            }
        })
    }

    /// Select this launch's account, before anything of the agent is prepared,
    /// and record the choice on the session (`specs/ACP.md` § "Credentials",
    /// `specs/Credentials-Management.md` § "Account Selection in `ah agent
    /// start`"): in remote mode (`remote_launch`, from
    /// [`crate::agent::remote_llm_proxy::resolve_for_launch`]) the proxy host chooses
    /// when the capture session is opened; otherwise the local policy chooses
    /// among this host's accounts ([`Self::resolve_credentials_with_notice`]).
    ///
    /// `daemon_db_path` is the daemon session registry the launch reads its
    /// account affinity and the live per-account load from (`RAR4`). Shared by
    /// [`Self::run`] and [`crate::agent::launch_credentials`], which selects for an
    /// agent process that is not a launcher's (an ACP server's adapter).
    pub(in crate::agent) async fn select_launch_account(
        &mut self,
        remote_launch: Option<crate::agent::remote_llm_proxy::RemoteLlmProxyLaunch>,
        daemon_db_path: Option<PathBuf>,
    ) -> anyhow::Result<LaunchAccountSelection> {
        // RAR4: durable session-to-account affinity. A continuation (a resume
        // after `Session::deliver` or a daemon/host crash, a `switch-os`
        // target) re-binds its persisted account instead of re-running
        // selection; every launch scores accounts by their live load.
        let launch_affinity = crate::agent::session_affinity::LaunchAccountAffinity::open(
            daemon_db_path.as_deref(),
            self.session_id.as_deref(),
        )
        .await;
        let session_record = launch_affinity.record().await;
        // FM2 Spec Changes record 23: the launch records its workspace facts
        // (the repositories the workspace includes and whether the session's
        // view is a subset of it) on the session's exposure record, beside
        // the exposure set, whatever account it then runs on and whether or
        // not a policy restricts the workspace. They narrow no account choice
        // below. The recording's account handoff carries them from its next
        // refresh point on (`ah_rest_api_contract::account_handoff`).
        if let Some(record) = session_record.as_ref() {
            let start = match &self.cwd {
                Some(cwd) => Some(cwd.clone()),
                None => std::env::current_dir().ok(),
            };
            let facts = start
                .as_deref()
                .map(crate::agent::repo_llm_policy::launch_workspace_facts)
                .unwrap_or_default();
            launch_affinity.record_workspace_facts(record, &facts).await;
        }

        // The repository LLM policy of the session's governed repositories
        // (RAR3): every credential choice below — the launch account, the
        // proxy's provider and its switching alternates — stays inside it. In
        // remote mode the proxy host makes those choices over its own
        // accounts, so the policy travels with the capture session in portable
        // form, narrowed by the session's persisted allow-lists, together with
        // the session's persisted account as the affinity hint (RLP-AREQ6,
        // decisions Q34-Q35).
        let mut repo_llm_policy = None;
        self.remote_llm_proxy = match remote_launch {
            Some(launch) => {
                let persisted = session_record.as_ref().map(|record| record.account_affinity());
                let llm_policy = self.resolve_remote_llm_policy(persisted.as_ref()).await?;
                let hint = persisted.and_then(|persisted| persisted.associated_account);
                // The proxy host resolves the bare name for the launched
                // agent, so a label of an account that cannot serve it is
                // refused here, naming both agents, instead of binding a
                // same-named account of the launched agent on the host.
                if let Some(name) = &self.account {
                    let account = crate::agent::account_resolution::LaunchAccount {
                        agent: self.launch_affinity.explicit_account_agent,
                        name: name.clone(),
                    };
                    let given = account.lookup_key();
                    account.for_agent(&given, self.credential_agent())?;
                }
                // RAR-AREQ6, decision Q119: a passthrough `--resume <id>` (or
                // `--fork-session`, `codex exec resume|fork <id>`) is a new AH
                // session, which neither the proxy's AH-session record nor the
                // hint names; the conversation id lets the proxy keep it on
                // the account that holds the conversation's prompt cache.
                // Keyed on the launched agent: the ACP client's passthrough
                // arguments are its own, not its bridged agent's, so it names
                // no conversation.
                let continued = crate::agent::remote_llm_proxy::continued_native_session(
                    self.agent,
                    &self.passthrough_args,
                );
                // ABG-M1: a fork child's row names its parent; the proxy
                // starts it on the account the parent holds now, which the
                // inherited hint does not follow after a runtime switch.
                let forked_from = session_record
                    .as_ref()
                    .and_then(|record| record.forked_from_session_id.clone());
                let opened = crate::agent::remote_llm_proxy::open_capture_session(
                    launch
                        .with_session_context(llm_policy, hint)
                        .with_continued_native_session(continued)
                        .with_forked_from(forked_from)
                        .with_manager_feed(self.manager_feed.clone())
                        // ASTR-AREQ1: the proxy host chooses the account, so
                        // the strategy of the launch travels to it.
                        .with_selection_strategy(self.accounts_strategy, self.account.as_deref())
                        .with_prefix_normalization(self.prefix_normalization.clone()),
                    self.session_id.as_deref(),
                    self.account.as_deref(),
                    true,
                )
                .await?;
                if let (Some(flag), true) = (self.required_proxy_stage_flag(), opened.is_none()) {
                    anyhow::bail!(
                        "{flag} needs a remote LLM proxy capture session to carry the Manager's \
                         stage, and this launch opened none"
                    );
                }
                if opened.is_none() {
                    // A Q31 direct launch: it selects locally, under the policy
                    // evaluated against this device's accounts.
                    repo_llm_policy = self.resolve_repo_llm_policy().await?;
                }
                opened
            }
            None => {
                repo_llm_policy = self.resolve_repo_llm_policy().await?;
                None
            }
        };

        self.prepare_launch_affinity(&launch_affinity, session_record.as_ref()).await?;
        // SDS7: a granted directory joins the session's governing set at
        // launch (nothing observes which of its files the agent reads), so
        // the account is chosen only among those every granted directory
        // allows: the persisted policy the account resolution honours carries
        // the directories' governance.
        if !self.directory_exposure.governance.is_empty() {
            let mut persisted = self
                .launch_affinity
                .persisted
                .take()
                .or_else(|| session_record.as_ref().map(|record| record.account_affinity()))
                .unwrap_or_default();
            for governance in &self.directory_exposure.governance {
                if !persisted.governing_data_sources.contains(governance) {
                    persisted.governing_data_sources.push(governance.clone());
                }
            }
            self.launch_affinity.persisted = Some(persisted);
        }
        self.launch_affinity.daemon_database = daemon_db_path.clone();
        // RAR5: the proxy session records runtime account switches and
        // wait-outs on this row.
        if let (Some(database), Some(record)) = (daemon_db_path.as_ref(), session_record.as_ref()) {
            self.launch_affinity.registry = Some(SessionRegistryRef {
                database: database.clone(),
                session_id: record.id.clone(),
            });
        }

        let mut account_notice = None;
        // Resolve credentials account if --account specified or defaults available
        let resolved_credentials = match &self.remote_llm_proxy {
            Some(remote) => {
                // RAR-AREQ6: the proxy host's account becomes the session's
                // associated account when it has none yet, so a fork or a
                // continuation sends it back as the affinity hint.
                if let (Some(record), Some(account)) =
                    (session_record.as_ref(), remote.selected_account())
                {
                    if let Err(error) =
                        // SDS7: a refusal by the governing set is enforced below
                        // (`refuse_account_outside_governance`), which refuses a
                        // remote launch while a granted directory restricts accounts.
                        launch_affinity
                            .record_remote_launch(
                                record,
                                account,
                                remote.served_agent(),
                                &self.directory_exposure.governance,
                            )
                            .await
                    {
                        tracing::warn!(
                            session_id = %record.id,
                            "Could not record the session's proxy-host account: {error:#}"
                        );
                    }
                }
                ResolvedCredentials::EnvironmentFallback
            }
            None => {
                let (resolved, mut notice) =
                    self.resolve_credentials_with_notice(repo_llm_policy.as_ref()).await?;
                // FC10, rule 7: the recorded notice also says what the
                // refresh of stale readings before the choice did (that line
                // was printed when the refresh ended).
                if let (Some(notice), Some(summary)) = (
                    notice.as_mut(),
                    self.launch_affinity.refresh_summary.as_ref(),
                ) {
                    notice.add_note(&self.agent, summary);
                }
                account_notice = notice;
                resolved
            }
        };
        // FC10, rule 5: the launch printed which accounts it considered and
        // which it picked; the same notice goes on the session's durable log,
        // where `ah session show`, the hub and the monitor read it.
        if let (Some(record), Some(notice)) = (session_record.as_ref(), account_notice.as_ref()) {
            launch_affinity.record_account_notice(record, notice).await;
        }
        self.launch_affinity.account_chosen = self.remote_llm_proxy.is_none()
            && self.account.is_none()
            && matches!(resolved_credentials, ResolvedCredentials::Account(_));
        // SDS7: fail closed when a granted directory's governance does not
        // admit the launch's LLM account (or the launch runs on ambient
        // credentials, which cannot be checked against it).
        crate::agent::session_affinity::refuse_account_outside_governance(
            &self.directory_exposure.governance,
            match &resolved_credentials {
                ResolvedCredentials::Account(account) => Some(account),
                _ => None,
            },
        )?;
        if let (Some(record), ResolvedCredentials::Account(account)) =
            (session_record.as_ref(), &resolved_credentials)
        {
            if let Err(error) = launch_affinity
                .record_launch(
                    record,
                    account,
                    repo_llm_policy.as_ref(),
                    &self.directory_exposure.governance,
                )
                .await
            {
                // SDS7: a binding the session's governing set refuses is
                // never run; any other failure to record is degraded
                // bookkeeping, as before.
                if error.chain().any(|cause| {
                    matches!(
                        cause.downcast_ref::<ah_local_db::Error>(),
                        Some(ah_local_db::Error::DataSourcePolicy(_))
                    )
                }) {
                    return Err(error.context("refusing to launch"));
                }
                tracing::warn!(
                    session_id = %record.id,
                    "Could not record the session's account binding: {error:#}"
                );
            }
        }
        Ok(LaunchAccountSelection {
            launch_affinity,
            session_record,
            repo_llm_policy,
            resolved_credentials,
        })
    }

    /// Fill [`Self::launch_affinity`] from the daemon session registry
    /// (`RAR4`): the live per-account load, and for a continuation its
    /// persisted policy and the account
    /// [`crate::agent::session_affinity::LaunchAccountAffinity::rebind_continuation`]
    /// re-binds (moving a `Dormant` session to `Resuming`). An explicit
    /// `--account`, or a custom `--llm-api` endpoint, is the caller's choice
    /// and is not overridden; the persisted policy still constrains it.
    pub(super) async fn prepare_launch_affinity(
        &mut self,
        launch_affinity: &crate::agent::session_affinity::LaunchAccountAffinity,
        session_record: Option<&ah_local_db::SessionRecord>,
    ) -> anyhow::Result<()> {
        self.launch_affinity.live_session_counts =
            launch_affinity.live_session_counts(session_record).await;
        // Decision Q86: the per-account cap and the live load count the
        // account's sessions on every device.
        let credential_agent = self.credential_agent();
        launch_affinity
            .add_other_devices_load(
                &mut self.launch_affinity.live_session_counts,
                credential_agent,
            )
            .await;
        self.launch_affinity.limit_snapshots =
            std::sync::Arc::new(launch_affinity.limit_snapshots().await);
        // FC10: stale readings are refreshed before the launch (or the
        // continuation's re-binding below) chooses, so that a launch does not
        // choose on an hours-old "room" or pass over an account whose week
        // has since reset. Bounded, and never for a choice this device does
        // not make (`--account`, a custom endpoint, the remote proxy).
        if self.account.is_none()
            && !self.should_skip_stored_credentials_for_custom_llm_api()
            && !self.host_home_keeps_its_own_login()
            && self.remote_llm_proxy.is_none()
        {
            if let Some((refreshed, summary)) = self.refresh_stale_readings_before_selection().await
            {
                if refreshed {
                    self.launch_affinity.limit_snapshots =
                        std::sync::Arc::new(launch_affinity.limit_snapshots().await);
                }
                crate::agent::account_resolution::AccountNotice::print_note(
                    &self.credential_agent(),
                    &summary,
                );
                self.launch_affinity.refresh_summary = Some(summary);
            }
        }
        let Some(record) = session_record else {
            return Ok(());
        };
        let persisted = record.account_affinity();
        if persisted.associated_account.is_some()
            || persisted.effective_allowed_accounts.is_some()
            || persisted.effective_allowed_providers.is_some()
        {
            self.launch_affinity.persisted = Some(persisted);
        }
        // A remote-mode launch selects its account on the proxy host
        // (decisions Q2, Q33-Q34), so a continuation is not re-bound against
        // the device's registry: its persisted account and allow-lists went
        // to the proxy with the capture session (`resolve_remote_llm_policy`).
        if self.account.is_some()
            || self.should_skip_stored_credentials_for_custom_llm_api()
            || self.remote_llm_proxy.is_some()
        {
            return Ok(());
        }
        let credentials_config = self.load_credentials_config()?;
        if let Some(binding) = launch_affinity
            .rebind_continuation(
                record,
                &credentials_config,
                &self.agent,
                &self.launch_affinity.live_session_counts,
                self.launch_affinity.limit_snapshots.as_ref(),
            )
            .await?
        {
            self.launch_affinity.persisted = Some(binding.affinity.clone());
            self.launch_affinity.rebound_account = Some(binding.account);
        }
        Ok(())
    }

    /// Refresh, through the local daemon and within
    /// [`SELECTION_REFRESH_TIMEOUT`], the readings of this agent's accounts
    /// that this host can launch and that are stale or missing
    /// ([`crate::agent::account_resolution::stale_for_selection`]). Nothing
    /// is refreshed when fewer than two accounts can be launched: there is no
    /// choice to inform, and a signed-out account's reading never comes back.
    /// `None` when nothing was refreshed; otherwise whether any refresh
    /// finished (the caller then reloads the limits it chooses on) and a
    /// one-line summary for the account notice.
    /// A failure to refresh is not a failure of the launch: it chooses on the
    /// readings it has, and says how old they are when that matters
    /// ([`crate::agent::account_resolution::AccountNotice`]).
    pub(super) async fn refresh_stale_readings_before_selection(&self) -> Option<(bool, String)> {
        let credentials_config = self.load_credentials_config().ok()?;
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        registry.load().await.ok()?;
        let accounts = registry.accounts_for_agent(&self.credential_agent()).await;
        let (accounts, _) =
            crate::agent::account_resolution::launch_usable_accounts(&credentials_config, accounts)
                .await;
        if accounts.len() < 2 {
            return None;
        }
        let stale = crate::agent::account_resolution::stale_for_selection(
            &accounts,
            self.launch_affinity.limit_snapshots.as_ref(),
            chrono::Utc::now(),
        );
        if stale.is_empty() {
            return None;
        }
        tracing::info!(
            accounts = ?stale,
            "Refreshing stale account limit readings before choosing an account"
        );
        let outcomes =
            crate::credentials::status::refresh_before_selection(&stale, SELECTION_REFRESH_TIMEOUT)
                .await;
        tracing::info!(?outcomes, "Account limit refresh before selection");
        // Only a refresh that ended `ok` brought a reading back; a refusal
        // (cool-down, no collector), an error or one still running did not.
        let finished = outcomes.iter().filter(|(_, outcome)| outcome == "ok").count();
        let summary = format!(
            "refreshed {finished} of {} stale or missing readings before choosing (within {}s); \
             the others count as unknown, not full",
            stale.len(),
            SELECTION_REFRESH_TIMEOUT.as_secs()
        );
        Some((finished > 0, summary))
    }

    /// The credential half of a `--home-isolation host` launch: the selected
    /// stored account projected into its AH-owned projection home and handed
    /// to the agent through `config`'s environment, and the account projected
    /// (`None` when the agent keeps its own host login). Shared by
    /// [`Self::build_agent_config_projecting`] and
    /// [`crate::agent::launch_credentials`], whose adapter processes always run with
    /// the host HOME.
    pub(in crate::agent) async fn project_host_home_credentials(
        &self,
        mut config: AgentLaunchConfig,
        resolved_credentials: &ResolvedCredentials,
    ) -> anyhow::Result<(AgentLaunchConfig, Option<String>)> {
        let mut projected_account = None;
        // Host-home mode never materializes a credential in the real
        // HOME. A named account is projected into an AH-owned projection
        // home and reaches the agent through its environment or a
        // config-directory variable (`host_home_projection`).
        config = config.copy_credentials(false);
        // Reclaim what an earlier launch's dead launcher left behind.
        Self::reclaim_abandoned_host_home_projections().await;
        if let ResolvedCredentials::Account(account) = resolved_credentials {
            match self.project_host_home_account(config.clone(), account.as_ref()).await {
                Ok(projected) => {
                    config = projected;
                    projected_account = Some(account.name.clone());
                }
                // An account the launch chose itself whose registry
                // credential cannot be read falls back to the host login,
                // as the managed home falls back to the environment.
                Err(error)
                    if self.account.is_none()
                        && Self::is_unreadable_registry_credential_error(&error) =>
                {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        error = %error,
                        "Ignoring unreadable implicit stored credential account; the agent keeps its own host login"
                    );
                }
                // Likewise an account the launch chose itself that cannot
                // be projected without writing the real HOME (an OpenCode
                // OAuth login).
                Err(error)
                    if self.account.is_none()
                        && error
                            .downcast_ref::<host_home_projection::HostHomeProjectionRefusal>()
                            .is_some() =>
                {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        error = %error,
                        "Implicit stored credential account cannot be projected with the host HOME; the agent keeps its own host login"
                    );
                }
                Err(error) => return Err(error),
            }
        }
        Ok((config, projected_account))
    }

    /// [`Self::release_host_home_projections_of_this_process`], for a process
    /// whose agent processes are not launches of this type (an ACP server's
    /// adapters, [`crate::agent::launch_credentials`]).
    pub(in crate::agent) async fn release_adapter_host_home_projections() {
        Self::release_host_home_projections_of_this_process().await;
    }

    /// Project a selected `account` into a host-home launch
    /// (`specs/Credentials-Management.md` § "Stored accounts with the host
    /// HOME"): an explicit `--account`, or the account the selection policy
    /// chose without a prompt (see [`Self::resolve_credentials`]).
    pub(super) async fn project_host_home_account(
        &self,
        config: AgentLaunchConfig,
        account: &ah_credentials::Account,
    ) -> anyhow::Result<AgentLaunchConfig> {
        if !host_home_projection::has_host_home_carrier(account.agent) {
            return Err(host_home_projection::HostHomeProjectionRefusal::no_carrier(
                account.agent,
                &account.name,
            )
            .into());
        }
        if account.agent == AgentSoftware::Opencode {
            // OpenCode refreshes an OAuth login by rewriting `auth.json` under
            // the real HOME, which `OPENCODE_AUTH_CONTENT` does not redirect.
            let credentials = ah_credentials::storage::read_account_credentials(
                &self.load_credentials_config()?,
                account,
                None,
            )
            .await
            .context("Failed to read credentials from registry")?;
            if ah_agents::opencode::auth_content_from_account(&credentials)
                .is_some_and(|content| ah_agents::opencode::auth_content_has_oauth(&content))
            {
                return Err(
                    host_home_projection::HostHomeProjectionRefusal::opencode_oauth(&account.name)
                        .into(),
                );
            }
        }
        // A sandboxed launch projects as an unsandboxed one does (operator
        // ruling 2026-12-07): an environment carrier is read here, outside the
        // sandbox, and a directory carrier's home is the one projection home
        // the sandbox exposes (`host_home_projection::sandbox_projection_exposure`).
        // The launcher waits for the agent on both sandbox paths and releases
        // the home then.
        let projected = self.project_account_for_host_home(account).await?;
        if account.agent == AgentSoftware::AntiGravity {
            // agy reads its login only from `$HOME/.gemini` and the OS
            // keyring, so it runs with a HOME of its own that mirrors the
            // caller's (`host_home_projection::mirror_host_home_for_agy`).
            host_home_projection::mirror_host_home_for_agy(&projected.home, &config.home_dir)
                .await?;
        }
        if account.agent == AgentSoftware::Codex && self.host_home_codex_uses_projection_home() {
            // Codex reads its settings and hooks from the `CODEX_HOME` that
            // holds its login, so the projection's `.codex` links the
            // caller's (decision Q109). The caller's own `CODEX_HOME` when it
            // names one, as a host-home launch without an account would use.
            let host_codex_home = std::env::var_os("CODEX_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| config.home_dir.join(".codex"));
            host_home_projection::link_host_codex_config(&projected.home, &host_codex_home)?;
        }
        tracing::info!(
            account = %account.name,
            agent = ?account.agent,
            "Using stored credential account with the host HOME"
        );
        Ok(self.apply_projected_account_env(
            config,
            account,
            &projected.projection,
            Some(&projected.home),
        ))
    }

    /// Hand a projected stored account to the agent through its launch
    /// environment. Shared by AH-managed homes (`host_projection_home` is
    /// `None`) and host-home launches, where the agent's config directory is
    /// the projection home's (`CODEX_HOME`, `GROK_HOME`), and every other
    /// spelling of the agent's credential is blanked so an ambient credential
    /// exported by the caller cannot displace the selected account
    /// (`specs/Credentials-Management.md` § "Credential Precedence for
    /// Proxied Agent Sessions": a resolved account is tier 1).
    pub(super) fn apply_projected_account_env(
        &self,
        mut config: AgentLaunchConfig,
        account: &ah_credentials::Account,
        projection: &StoredAccountProjection,
        host_projection_home: Option<&Path>,
    ) -> AgentLaunchConfig {
        let credential_path = &projection.credential_path;
        let claude_setup_token = (account.agent == AgentSoftware::Claude)
            .then(|| ah_credentials::provider_headers::claude_setup_token(&projection.credentials))
            .flatten();
        if let Some(token) = claude_setup_token {
            // A minted setup-token account authenticates through
            // the environment. An ambient ANTHROPIC_API_KEY takes
            // precedence over the setup-token in Claude Code, so it
            // is blanked: the pinned account must win. The
            // projected-credentials-file variable is NOT set — the
            // file holds no OAuth JSON, and on macOS that variable
            // would make the agent fall back to the Keychain login.
            for (name, value) in ah_credentials::setup_token_projection(&token) {
                config = config.env(name, value.unwrap_or_default());
            }
        } else if account.agent == AgentSoftware::Claude {
            config = config.env(
                CLAUDE_PROJECTED_CREDENTIAL_PATH_ENV,
                credential_path.to_string_lossy().to_string(),
            );
        }
        if account.agent == AgentSoftware::Codex
            && (config.api_key.is_none() || config.api_key_is_placeholder)
            && ah_agents::codex::auth_value_allows_api_key_projection(&projection.credentials)
        {
            if let Some(credential) =
                ah_credentials::provider_headers::codex_credential_info(&projection.credentials)
                    .filter(|credential| credential.auth_mode == AgentAuthMode::ApiKey)
            {
                // Codex strips native auth.json when a custom
                // endpoint is selected, to exclude OAuth's
                // fixed provider routing. Carry this already
                // validated API-key account through the shared
                // configured-credential path so ambient keys
                // cannot replace it. Never promote OAuth or
                // override an explicit deployment/session key.
                config = config.api_key(credential.token);
            }
        }
        if account.agent == AgentSoftware::Grok {
            if let Some(credential) =
                ah_credentials::provider_headers::grok_credential_info(&projection.credentials)
                    .filter(|credential| credential.auth_mode == AgentAuthMode::ApiKey)
            {
                config = config.env("XAI_API_KEY", credential.token);
            }
        }
        config = home_credential_files::mask_inherited_api_key(account.agent, config);
        if account.agent == AgentSoftware::Amp {
            // Amp's access token, which it prefers to any stored login; the
            // adapter applies the launch environment after an inherited
            // `AMP_API_KEY`, so the account's wins.
            if let Some(key) = ah_agents::amp::api_key_from_account(&projection.credentials) {
                config = config.env("AMP_API_KEY", key);
            }
        }
        if account.agent == AgentSoftware::Opencode && host_projection_home.is_none() {
            // In a managed home the account is the home's `auth.json`; an
            // inherited `OPENCODE_AUTH_CONTENT` would replace it (OpenCode
            // treats an empty value as unset).
            config = config.env(ah_agents::opencode::AUTH_CONTENT_ENV, "");
        }

        if let Some(home) = host_projection_home {
            config = self.apply_host_home_config_dirs(config, account, home);
        }
        config
    }

    /// Whether a host-home Codex launch with a stored account runs with the
    /// projection home's `CODEX_HOME`: unless it is routed to a custom
    /// endpoint (`--llm-api`, `--llm-api-proxy-url`), where the adapter
    /// keeps an API-key home of its own.
    pub(super) fn host_home_codex_uses_projection_home(&self) -> bool {
        self.llm_api.is_none() && self.llm_api_proxy_url.is_none()
    }

    /// The host-home half of [`Self::apply_projected_account_env`].
    pub(super) fn apply_host_home_config_dirs(
        &self,
        mut config: AgentLaunchConfig,
        account: &ah_credentials::Account,
        home: &Path,
    ) -> AgentLaunchConfig {
        // Blank (not unset: the launch environment cannot express that) the
        // ambient spellings the agent would otherwise prefer. Agent CLIs treat
        // an empty credential variable as absent.
        let blank = |mut config: AgentLaunchConfig, names: &[&str]| {
            for name in names {
                let carried =
                    config.env_vars.iter().any(|(key, value)| key == name && !value.is_empty());
                if !carried {
                    config = config.env(*name, "");
                }
            }
            config
        };
        match account.agent {
            AgentSoftware::Claude => {
                // The setup token or the projected file's bearer (set by the
                // adapter, which also removes the other spellings) is the
                // whole of the carrier: Claude Code keeps the caller's HOME and
                // configuration.
                config = blank(
                    config,
                    &[
                        "ANTHROPIC_API_KEY",
                        "ANTHROPIC_API_KEY_FILE",
                        "ANTHROPIC_AUTH_TOKEN",
                    ],
                );
            }
            AgentSoftware::Codex => {
                // A `CODEX_HOME` whose only own entry is the account's
                // `auth.json` (every other entry links the caller's, decision
                // Q109) makes it Codex's sole login, ChatGPT or API key alike,
                // under the caller's settings and hooks. A launch
                // routed to a custom endpoint (`--llm-api`,
                // `--llm-api-proxy-url`) needs API-key auth against that
                // endpoint instead, which the Codex adapter arranges in a
                // home of its own; the account then travels as the key
                // (above) or through the proxy.
                if self.host_home_codex_uses_projection_home() {
                    config = config.env(
                        "CODEX_HOME",
                        home.join(".codex").to_string_lossy().to_string(),
                    );
                    if config.api_key.is_none() {
                        config = blank(
                            config,
                            &["OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_API_KEY_FILE"],
                        );
                    }
                }
            }
            AgentSoftware::Grok => {
                config = config.env(
                    "GROK_HOME",
                    home.join(".grok").to_string_lossy().to_string(),
                );
                config = blank(config, &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"]);
            }
            AgentSoftware::Opencode => {
                // OpenCode reads `OPENCODE_AUTH_CONTENT` instead of its
                // `auth.json`, so the account is its whole login while its
                // configuration and sessions stay the caller's. The key
                // variables of the account's providers are blanked so an
                // exported key cannot stand in for the account's.
                let credential = std::fs::read(home.join(
                    Self::agent_home_credential_relative_path(AgentSoftware::Opencode),
                ))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .and_then(|value| value.as_object().cloned());
                if let Some(content) = credential {
                    for provider in content.keys() {
                        config = blank(config, ah_agents::opencode::provider_env_keys(provider));
                    }
                    config = config.env(
                        ah_agents::opencode::AUTH_CONTENT_ENV,
                        serde_json::Value::Object(content).to_string(),
                    );
                }
            }
            AgentSoftware::AntiGravity => {
                // agy's HOME is the projection's mirror of the caller's
                // (`host_home_projection::mirror_host_home_for_agy`): the
                // caller's files through links, the account's login and the
                // keyring markers its own. The adapter applies these after
                // its own `HOME`.
                let agy_home = host_home_projection::agy_launch_home(home);
                let agy_home = agy_home.to_string_lossy().to_string();
                config =
                    config.env("HOME", agy_home.clone()).env("USERPROFILE", agy_home.clone()).env(
                        "GEMINI_DIR",
                        Path::new(&agy_home).join(".gemini").to_string_lossy().to_string(),
                    );
            }
            _ => {}
        }
        config
    }

    /// Whether this is a host-home launch without `--account` that no stored
    /// account can serve (an agent without a host-home carrier), so the agent
    /// keeps its own host login and no account is chosen. A sandboxed launch
    /// chooses like an unsandboxed one (operator ruling 2026-12-07).
    pub(super) fn host_home_keeps_its_own_login(&self) -> bool {
        !self.home_isolation.enabled()
            && self.account.is_none()
            && !host_home_projection::has_host_home_carrier(self.credential_agent())
    }

    /// The agent whose accounts `--account` is limited to, when the command
    /// line named the agent (`LaunchAffinityState::agent_pinned`): the
    /// launched agent, or the ACP client's bridged one. `None` when the
    /// account may decide the agent (an `ah agent start` without `--agent`),
    /// when an ACP client's bridged agent is unknown, and for a cloud
    /// variant, which runs no local agent and takes its base agent's
    /// accounts (the launcher checked a label against that agent).
    pub(in crate::agent) fn pinned_account_agent(&self) -> Option<AgentSoftware> {
        Some(self.credential_agent()).filter(|agent| {
            self.launch_affinity.agent_pinned
                && !matches!(
                    agent,
                    AgentSoftware::Acp
                        | AgentSoftware::CloudCodex
                        | AgentSoftware::CloudCopilot
                        | AgentSoftware::CloudCursor
                )
        })
    }

    /// Reduce `--account` as `ah accounts list` prints it (`<agent>:<name>`)
    /// or bare to the bare name every later reader takes, keeping the label's
    /// agent in `LaunchAffinityState::explicit_account_agent`, or refuse it
    /// with the reason, before any side effect. Shared by [`Self::run`] and an
    /// ACP server's operator pin ([`crate::agent::launch_credentials`], `specs/ACP.md`
    /// § "An operator's account pin"), which selects for its adapter without
    /// running a launcher.
    pub(in crate::agent) fn bind_explicit_account(&mut self) -> anyhow::Result<()> {
        let Some(given) = self.account.take() else {
            return Ok(());
        };
        let account = crate::agent::account_resolution::LaunchAccount::parse(&given)?;
        // A launch whose agent is named (`pinned_account_agent`) takes
        // only that agent's accounts: a label of another agent is
        // refused here, and a bare name is narrowed to that agent's
        // accounts as a label is, so an account of another agent is never
        // found for it (the account's agent would otherwise replace the
        // launched one, `effective_agent_for_account`). The ACP client's
        // bridged agent and a placed session's agent (a server's executor
        // runs `self.agent`, and the projection reads the label's account)
        // must be the label's too, checked before the Direct API dispatch
        // builds its REST client.
        let pinned = self.pinned_account_agent();
        let account = if self.agent == AgentSoftware::Acp
            || self.direct_remote_base_url().is_some()
            || pinned.is_some()
        {
            account.for_agent(&given, self.credential_agent())?
        } else {
            account
        };
        self.launch_affinity.explicit_account_agent = account.agent.or(pinned);
        self.account = Some(account.name);
        Ok(())
    }

    /// The agent whose stored accounts this launch selects among: the
    /// launched agent itself, or, for the ACP client (`--agent acp`), the
    /// agent its bridged command (`--acp-agent-cmd`, `AH_ACP_AGENT_CMD`)
    /// runs, as remote mode serves it (decision Q96). Selection runs before
    /// any third-party agent process starts, in every mode (`specs/ACP.md`
    /// § "Credentials", approved 2026-11-12 by Zahary Karadjov), and the ACP
    /// client's provider traffic is its bridged agent's. `Acp` itself when the
    /// bridged command names no agent Agent Harbor knows: such a launch has no
    /// account to choose and keeps the bridged agent's own login.
    pub(in crate::agent) fn credential_agent(&self) -> AgentSoftware {
        if self.agent != AgentSoftware::Acp {
            return self.agent;
        }
        self.acp_agent_cmd
            .as_deref()
            .and_then(crate::agent::remote_llm_proxy::acp_bridge::bridged_agent)
            .unwrap_or(AgentSoftware::Acp)
    }

    /// Hand the account a `--agent acp` launch selected and projected for its
    /// bridged agent to the bridged adapter, which `ah tui acp-client` starts
    /// with this launch's environment
    /// ([`crate::agent::launch_credentials::adapter_environment`]): for a claude.ai
    /// login the access token in `ANTHROPIC_AUTH_TOKEN` (refreshed first when
    /// it has expired; never the refresh token) instead of the projected
    /// credential file. The other spellings of the credential are blanked, not
    /// removed, because the launch environment cannot express a removal and
    /// agent CLIs treat an empty credential variable as absent (as
    /// [`Self::apply_host_home_config_dirs`] does).
    pub(super) async fn hand_selected_account_to_bridged_adapter(
        &self,
        mut config: AgentLaunchConfig,
    ) -> anyhow::Result<AgentLaunchConfig> {
        let (env_vars, blank) = crate::agent::launch_credentials::adapter_environment(
            Some(self.credential_agent()),
            &config,
        )
        .await
        .context("prepare the selected account for the ACP client's bridged agent")?;
        config.env_vars = env_vars;
        for name in blank {
            config.env_vars.retain(|(key, _)| *key != name);
            config.env_vars.push((name, String::new()));
        }
        Ok(config)
    }

    /// [`Self::resolve_credentials_with_notice`] without the account notice.
    #[cfg(test)]
    pub(super) async fn resolve_credentials(
        &self,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<ResolvedCredentials> {
        Ok(self.resolve_credentials_with_notice(repo_llm_policy).await?.0)
    }

    /// Resolve credentials using the M5 priority chain, and the account
    /// notice an implicit choice among stored accounts printed ([`crate::agent::account_resolution::AccountNotice`]).
    ///
    /// This method implements the account resolution priority:
    /// 1. Explicit CLI flag (`--account <name>`), else the account a
    ///    continuation re-bound ([`Self::prepare_launch_affinity`])
    /// 2. Config defaults (`credentials.defaults.<agent>`)
    /// 3. Most-recent active account for agent type
    /// 4. Interactive prompt (if multiple accounts, no default)
    /// 5. Fallback to environment variables (existing behavior)
    ///
    /// A `--home-isolation host` launch without `--account` skips the chain
    /// and keeps the agent's own login (step 5 at once, never step 4).
    pub(super) async fn resolve_credentials_with_notice(
        &self,
        repo_llm_policy: Option<&ah_credentials::config::EffectiveRepoLlmPolicy>,
    ) -> anyhow::Result<(
        ResolvedCredentials,
        Option<crate::agent::account_resolution::AccountNotice>,
    )> {
        if self.should_skip_stored_credentials_for_custom_llm_api() {
            // A custom `--llm-api` endpoint is neither a configured account nor
            // a known provider, so it cannot carry the content of repositories
            // that restrict providers or accounts.
            if let Some(policy) = repo_llm_policy.filter(|policy| policy.restricts()) {
                anyhow::bail!(
                    "{}: --llm-api sends the session to a custom endpoint, but the session's \
                     governed repositories [{}] restrict LLM providers or accounts; pass \
                     --account with a permitted account (permitted: {})",
                    ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                    policy.governed_repositories.join(", "),
                    policy.allowed_accounts.join(", ")
                );
            }
            tracing::debug!(
                llm_api = ?self.llm_api,
                "Skipping stored credential resolution for explicit custom LLM API"
            );
            return Ok((ResolvedCredentials::EnvironmentFallback, None));
        }

        // A host-home launch without `--account` never prompts for an account
        // (`specs/Credentials-Management.md` § "Stored accounts with the host
        // HOME"). Its stdin is no evidence of a human: a wrapper such as the
        // dotfiles `ai --ah-lite` gives `ah` a pseudo-terminal, and the picker
        // then blocked a scripted `-p` launch until its timeout. When the
        // agent has a host-home carrier, an active stored account is chosen by
        // the Multi-Account Selection Policy below without a prompt and
        // projected like an explicit `--account`; otherwise the agent keeps
        // its own host login.
        let host_home_implicit = !self.home_isolation.enabled() && self.account.is_none();
        if self.host_home_keeps_its_own_login() {
            // No projection is possible (an agent without a carrier yet, or a
            // sandboxed launch), so no stored account can be used: the host
            // login it is. Repositories that restrict providers or accounts
            // cannot be served by a host login nobody can attribute to a
            // permitted account; refuse, as an unreadable registry does
            // (`account_resolution::resolve_account`).
            if let Some(policy) = repo_llm_policy.filter(|policy| policy.restricts()) {
                anyhow::bail!(
                    "{}: --home-isolation host runs {} with its own host login, but the \
                     session's governed repositories [{}] restrict LLM providers or accounts; \
                     pass --account with a permitted account (permitted: {})",
                    ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                    self.agent.display_name(),
                    policy.governed_repositories.join(", "),
                    policy.allowed_accounts.join(", ")
                );
            }
            tracing::debug!(
                agent = ?self.agent,
                sandbox = self.sandboxed(),
                "Host-home launch without --account and no host-home carrier: the agent keeps its own login"
            );
            return Ok((ResolvedCredentials::EnvironmentFallback, None));
        }

        // Load credentials configuration
        let mut credentials_config = self.load_credentials_config()?;

        // Per-invocation `--accounts-strategy` overrides the config-file
        // setting so users can opt into Auto (or RoundRobin, etc.) for a
        // single launch without editing `accounts.toml`. Has no effect on
        // the `--account NAME` short-circuit path in `resolve_account`.
        if let Some(strategy_override) = self.accounts_strategy {
            tracing::debug!(
                strategy = %strategy_override.as_cli_str(),
                "Overriding accounts.toml selection_strategy via --accounts-strategy"
            );
            credentials_config.selection_strategy = strategy_override;
        }
        // The prompting `Default` strategy becomes the scored `Auto` policy for
        // a host-home launch that picks its own account; a configured
        // rotation strategy is used as configured.
        if host_home_implicit
            && credentials_config.selection_strategy == ah_credentials::SelectionStrategy::Default
        {
            credentials_config.selection_strategy = ah_credentials::SelectionStrategy::Balanced;
        }

        let resolution_config = AccountResolutionConfig {
            // An explicit `--account` wins; a continuation otherwise resolves
            // the account its persisted affinity re-bound.
            explicit_account: self
                .account
                .clone()
                .map(|name| {
                    crate::agent::account_resolution::LaunchAccount {
                        agent: self.launch_affinity.explicit_account_agent,
                        name,
                    }
                    .lookup_key()
                })
                .or_else(|| self.launch_affinity.rebound_account.clone()),
            agent: self.credential_agent(),
            // Allow interactive prompts in interactive (non-batch) mode, never
            // for a host-home launch (see above).
            allow_interactive: !self.non_interactive && !host_home_implicit,
            // `--account-hint`: a preference re-checked against the bound and
            // the admission gate here, at the bind (Priority 2).
            task_account_hint: self.account_hint.clone(),
            repo_policy: repo_llm_policy.cloned(),
            live_session_counts: self.launch_affinity.live_session_counts.clone(),
            limit_snapshots: self.launch_affinity.limit_snapshots.clone(),
            persisted_affinity: self.launch_affinity.persisted.clone(),
        };

        let (resolved, notice) =
            resolve_account_with_notice(&credentials_config, &resolution_config)
                .await
                .context("Failed to resolve credential account")?;
        // A continuation's re-bound account resolves like `--account`, which
        // says nothing; the resume says which account it re-bound and what
        // the others are (rule 5), as an implicit choice does.
        let notice = match (
            &resolved,
            &self.account,
            &self.launch_affinity.rebound_account,
        ) {
            (ResolvedCredentials::Account(account), None, Some(_)) => {
                crate::agent::account_resolution::notice_for_rebound(
                    &credentials_config,
                    &resolution_config,
                    account,
                )
                .await
            }
            _ => notice,
        };
        Ok((resolved, notice))
    }

    /// The repository LLM policy of this launch's governed repositories: the
    /// workspace members visible from `--cwd` (else the working directory),
    /// minus those parked in the session root. `None` outside a workspace or
    /// when no repository LLM policy is configured.
    pub(super) async fn resolve_repo_llm_policy(
        &self,
    ) -> anyhow::Result<Option<ah_credentials::config::EffectiveRepoLlmPolicy>> {
        let start = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("reading the working directory")?,
        };
        let credentials_config = self.load_credentials_config()?;
        let resolved =
            crate::agent::repo_llm_policy::resolve_launch_repo_policy(&start, &credentials_config)
                .await?;
        if let Some(resolved) = &resolved {
            tracing::info!(
                session_root = %resolved.session_root.display(),
                remaining = ?resolved.session.remaining_repositories,
                allowed_providers = ?resolved.policy().allowed_providers,
                allowed_accounts = ?resolved.policy().allowed_accounts,
                "Resolved the repository LLM policy of the launch's governed repositories"
            );
        }
        Ok(resolved.map(|resolved| resolved.session.policy))
    }

    /// The repository LLM policy of a remote-mode launch, in the portable
    /// form the capture session carries (RLP-AREQ6, decision Q35), narrowed
    /// by the session's persisted allow-lists (`RAR4`). `None` when nothing
    /// restricts the session.
    pub(super) async fn resolve_remote_llm_policy(
        &self,
        persisted: Option<&ah_domain_types::SessionAccountAffinity>,
    ) -> anyhow::Result<Option<ah_credentials::remote_policy::PortableRepoLlmPolicy>> {
        let start = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("reading the working directory")?,
        };
        let credentials_config = self.load_credentials_config()?;
        let policy = crate::agent::repo_llm_policy::resolve_launch_remote_policy(
            &start,
            &credentials_config,
        )
        .await?
        .unwrap_or_default()
        .with_persisted_allow_lists(
            persisted.and_then(|p| p.effective_allowed_providers.as_deref()),
            persisted.and_then(|p| p.effective_allowed_accounts.as_deref()),
        );
        if policy.restricts() {
            tracing::info!(
                governed = policy.repositories.len(),
                "Resolved the portable repository LLM policy for the remote LLM proxy"
            );
        }
        Ok(policy.restricts().then_some(policy))
    }

    pub(super) fn should_skip_stored_credentials_for_custom_llm_api(&self) -> bool {
        self.llm_api.is_some() && self.account.is_none()
    }

    /// Whether `agent` takes the credential the operator (or the REST server
    /// that launched this process) exported for it to a custom `--llm-api`
    /// endpoint itself, so the custom-endpoint placeholder must not be
    /// configured in its place.
    ///
    /// Cursor CLI only. Its launcher treats a placeholder key as the remote
    /// LLM proxy's (`CursorAgent`: no endpoint override, the placeholder as
    /// `--api-key`), so a placeholder would take the session off the endpoint
    /// and hide the exported key. Without one, the launcher points
    /// `cursor-agent` at the endpoint and passes `CURSOR_API_KEY` on in the
    /// environment, never in argv (Agent Session Supervision M2 deliverable 2:
    /// the REST executor hands Cursor CLI its provider key as
    /// `CURSOR_API_KEY`, the credential its recovery registry entry declares,
    /// not as `--llm-api-key`). Any exported form of the role counts
    /// (`specs/LLM-Request-Capture.md` §"Credential precedence for a proxied
    /// agent", rule 2). `exported` answers what the environment holds, blank
    /// counting as unset.
    pub(super) fn exported_credential_reaches_custom_endpoint(
        agent: AgentSoftware,
        exported: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        agent == AgentSoftware::CursorCli
            && ah_agents::llm_credentials::launch_credential_roles(agent.cli_arg())
                .iter()
                .flat_map(|role| role.vars.iter().chain(role.equivalents.iter()))
                .any(|name| exported(name).is_some())
    }

    pub(super) fn should_use_custom_llm_api_placeholder_key(
        &self,
        resolved_credentials: &ResolvedCredentials,
    ) -> bool {
        self.should_skip_stored_credentials_for_custom_llm_api()
            && matches!(
                resolved_credentials,
                ResolvedCredentials::EnvironmentFallback
            )
    }

    /// Load the credentials configuration from the system.
    pub(super) fn load_credentials_config(
        &self,
    ) -> anyhow::Result<ah_credentials::CredentialsConfig> {
        Self::credentials_config_from_env()
    }

    /// [`Self::load_credentials_config`] for callers without launch arguments
    /// (the end-of-session re-import of a host-home projection). The
    /// configuration depends on the process environment only.
    pub(crate) fn credentials_config_from_env() -> anyhow::Result<ah_credentials::CredentialsConfig>
    {
        // `$AH_HOME`, else `<effective config dir>/agent-harbor`. One shared
        // definition — this rule used to be open-coded here, in `review.rs`, in
        // `health/credentials.rs` and in the Extensions store, each ending in a
        // `/tmp` fallback that is not a real location on Windows.
        let base_config_dir = ah_core::ah_base_config_dir()
            .context("could not determine the Agent Harbor configuration directory")?;

        // Try to load from config-core resolved config if available,
        // otherwise use default configuration
        let mut config =
            ah_credentials::CredentialsConfig::default().with_base_config_dir(base_config_dir);

        // `[credentials.selection]` (the cap per account and the overdue
        // boost) comes from the user's resolved configuration: every launch
        // path that selects an account reads it here (`MAS-INV7`). The
        // end-of-session host-home re-import also passes through here and
        // simply carries the unused table.
        config.selection = crate::agent::credential_selection::configured_selection();

        if let Some(storage_path) = std::env::var_os(CREDENTIALS_STORAGE_OVERRIDE_ENV) {
            if storage_path.is_empty() {
                anyhow::bail!("{CREDENTIALS_STORAGE_OVERRIDE_ENV} must not be empty");
            }
            let storage_path = PathBuf::from(storage_path);
            if !storage_path.is_absolute() {
                anyhow::bail!(
                    "{CREDENTIALS_STORAGE_OVERRIDE_ENV} must be an absolute path, got {}",
                    storage_path.display()
                );
            }
            config.storage_path = Some(storage_path);
        }

        Ok(config)
    }

    /// Path to the native credential file inside an AH-managed agent HOME.
    pub(crate) fn agent_home_credential_relative_path(agent: AgentSoftware) -> PathBuf {
        match agent {
            AgentSoftware::Claude => PathBuf::from(".claude/.credentials.json"),
            AgentSoftware::Codex => PathBuf::from(".codex/auth.json"),
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                PathBuf::from(".cursor/credentials.json")
            }
            AgentSoftware::Copilot => PathBuf::from(".config/github-copilot/hosts.json"),
            AgentSoftware::Grok => PathBuf::from(".grok/auth.json"),
            // agy's CLI stack reads `<GEMINI_DIR>/antigravity-cli/antigravity-oauth-token`,
            // and the agy adapter launches it with `GEMINI_DIR=<HOME>/.gemini`.
            AgentSoftware::AntiGravity => Path::new(ah_agents::antigravity::AGY_STATE_SUBDIR)
                .join(ah_agents::antigravity::AGY_CLI_TOKEN_FILE_NAME),
            // OpenCode reads `$XDG_DATA_HOME/opencode/auth.json`; the adapter
            // sets `XDG_DATA_HOME=<HOME>/.local/share` for a managed home.
            AgentSoftware::Opencode => {
                ah_core::agent_paths::opencode_data_dir_relative().join("auth.json")
            }
            // Amp's `secrets.json` in its data directory (`$XDG_DATA_HOME/amp`
            // on Linux, `~/.local/share/amp` on macOS); the token itself
            // travels as `AMP_API_KEY` (`apply_projected_account_env`).
            AgentSoftware::Amp => PathBuf::from(".local/share/amp/secrets.json"),
            AgentSoftware::Muse => PathBuf::from(home_credential_files::MUSE_CREDENTIAL_PATH),
            _ => PathBuf::from(format!(".credentials/{}.json", agent.cli_arg())),
        }
    }

    /// Further native credential files inside an AH-managed agent HOME that
    /// hold the same payload as [`Self::agent_home_credential_relative_path`].
    ///
    /// agy has two credential stacks with separate token files: the CLI stack
    /// above and the login / language-server stack's
    /// `$HOME/.gemini/jetski-standalone-oauth-token` (which ignores
    /// `GEMINI_DIR`). Both get the projected login, and a refresh by either
    /// stack is re-imported (see [`Self::freshest_agent_home_credentials`]).
    ///
    /// The CLI stack's file also moves with its data root (`agy
    /// --app_data_dir`), so the token files of the data roots wrappers pass
    /// routinely ([`ah_agents::antigravity::AGY_ALTERNATE_DATA_ROOTS`]) are
    /// mirrors too: `ai` runs `agy --app_data_dir=antigravity`, which read no
    /// projected login before HL13 and asked for a browser sign-in.
    pub(super) fn agent_home_credential_mirror_relative_paths(
        agent: AgentSoftware,
    ) -> Vec<PathBuf> {
        match agent {
            AgentSoftware::AntiGravity => std::iter::once(PathBuf::from(
                ah_agents::antigravity::AGY_JETSKI_TOKEN_RELATIVE_PATH,
            ))
            .chain(ah_agents::antigravity::projected_cli_token_relative_paths().into_iter().skip(1))
            .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether a parsed agent-home credential file can authenticate the agent.
    /// A file that cannot is never preferred over another copy or re-imported.
    pub(super) fn agent_home_credential_is_usable(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> bool {
        // The placeholder login of a login the remote proxy holds is never
        // re-imported (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's agent
        // sees, "The placeholder is never imported").
        if ah_credentials::held_placeholder::is_placeholder_login(agent, credentials) {
            return false;
        }
        match agent {
            AgentSoftware::AntiGravity => {
                ah_agents::antigravity::is_usable_stored_token(credentials)
            }
            _ => true,
        }
    }

    /// The freshest usable native credential in an AH-managed agent HOME,
    /// across the primary path and its mirrors, with the path it came from.
    ///
    /// An agent with one path behaves exactly as a plain read of it: `None`
    /// when absent, the read or parse error when unreadable. With mirrors
    /// (agy), whichever stack refreshed its file last wins, so a rotated
    /// token written to only one of the files is not lost: the copy with the
    /// later logical expiry is taken, then the later mtime, and on a full tie
    /// the primary path. An unreadable or unusable copy is skipped when
    /// another copy is usable; when none is, the first read error is returned
    /// (or `None` if every copy was absent or unusable).
    pub(super) async fn freshest_agent_home_credentials(
        agent: AgentSoftware,
        agent_home: &Path,
    ) -> anyhow::Result<Option<(PathBuf, serde_json::Value)>> {
        let mut best: Option<(PathBuf, serde_json::Value)> = None;
        let mut first_error: Option<anyhow::Error> = None;
        let paths = std::iter::once(Self::agent_home_credential_relative_path(agent))
            .chain(Self::agent_home_credential_mirror_relative_paths(agent))
            .map(|relative| agent_home.join(relative));
        for path in paths {
            let credentials = match Self::read_json_file_if_present(&path).await {
                Ok(Some(credentials)) => credentials,
                Ok(None) => continue,
                Err(error) => {
                    first_error.get_or_insert(error);
                    continue;
                }
            };
            let Some(credentials) = Self::stored_from_agent_home_file(agent, credentials, &path)
            else {
                continue;
            };
            if !Self::agent_home_credential_is_usable(agent, &credentials) {
                tracing::warn!(
                    agent = ?agent,
                    path = %path.display(),
                    "Ignoring agent-home credential file that holds no usable login"
                );
                continue;
            }
            let replace = match &best {
                None => true,
                Some((best_path, best_credentials)) => {
                    Self::credential_candidate_is_fresher(
                        agent,
                        &credentials,
                        best_credentials,
                        &path,
                        best_path,
                    )
                    .await
                }
            };
            if replace {
                best = Some((path, credentials));
            }
        }
        match (best, first_error) {
            (Some(best), _) => Ok(Some(best)),
            (None, Some(error)) => Err(error),
            (None, None) => Ok(None),
        }
    }

    /// Restrict every directory between `agent_home` and `file` (exclusive of
    /// `agent_home`) to its owner, so a credential file written there is never
    /// reachable by another local user, even in the instant before its own
    /// mode is set.
    pub(super) async fn restrict_credential_parent_dirs(
        agent_home: &Path,
        file: &Path,
    ) -> anyhow::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut dir = file.parent();
            while let Some(current) = dir {
                if current == agent_home || !current.starts_with(agent_home) {
                    break;
                }
                tokio::fs::set_permissions(current, std::fs::Permissions::from_mode(0o700))
                    .await
                    .with_context(|| {
                        format!("Failed to restrict permissions of '{}'", current.display())
                    })?;
                dir = current.parent();
            }
        }

        #[cfg(not(unix))]
        {
            let _ = (agent_home, file);
        }

        Ok(())
    }

    pub(super) fn agent_home_credential_path(agent_home: &Path, agent: AgentSoftware) -> PathBuf {
        agent_home.join(Self::agent_home_credential_relative_path(agent))
    }

    pub(crate) fn agent_home_projection_marker_path(agent_home: &Path) -> PathBuf {
        agent_home.join(".agent-harbor").join("credential-projection.json")
    }

    /// Resolve the AH-managed HOME used by an isolated third-party agent.
    ///
    /// Review-session cleanup shares this derivation with launch-time
    /// credential projection so cleanup cannot drift to a different agent
    /// directory as new launchers are added.
    ///
    /// Every agent has a home of its own (`specs/Shared-Agent-Configuration/README.md`
    /// § "Delivery", rule 2: the managed home `$AH_HOME/agents/<agent>` is
    /// shared only by that agent's sessions). The match names every variant,
    /// so a new agent cannot fall into another's home: Amp and Qwen Code once
    /// shared `agents/unknown` through a catch-all arm
    /// (`issues/2026-12-08-amp-and-qwen-share-the-managed-home-agents-unknown.org`).
    pub(crate) fn managed_agent_home_path(
        base_dir: &Path,
        agent_software: AgentSoftware,
    ) -> PathBuf {
        base_dir.join("agents").join(Self::managed_agent_home_name(agent_software))
    }

    /// The directory name of `agent_software`'s managed home under
    /// `$AH_HOME/agents/` ([`Self::managed_agent_home_path`]). The existing
    /// names are kept as they are (homes on disk use them).
    pub(crate) fn managed_agent_home_name(agent_software: AgentSoftware) -> &'static str {
        match agent_software {
            AgentSoftware::Claude => "claude",
            AgentSoftware::Codex => "codex",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Cursor => "cursor",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Goose => "goose",
            AgentSoftware::Grok => "grok",
            AgentSoftware::Muse => "muse",
            AgentSoftware::Zcode => "zcode",
            AgentSoftware::MinimaxCode => "minimax-code",
            AgentSoftware::AntiGravity => "agy",
            AgentSoftware::Acp => "acp",
            AgentSoftware::Opencode => "opencode",
            AgentSoftware::Amp => "amp",
            AgentSoftware::Qwen => "qwen",
            AgentSoftware::Antigravity => "antigravity",
            AgentSoftware::CloudCodex => "cloud-codex",
            AgentSoftware::CloudCopilot => "cloud-copilot",
            AgentSoftware::CloudCursor => "cloud-cursor",
        }
    }

    pub(super) async fn read_agent_home_projection_marker(
        agent_home: &Path,
    ) -> anyhow::Result<Option<AgentHomeCredentialProjection>> {
        let marker_path = Self::agent_home_projection_marker_path(agent_home);
        let content = match tokio::fs::read_to_string(&marker_path).await {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                tracing::warn!(
                    path = %marker_path.display(),
                    error = %error,
                    "Could not read agent-home credential projection marker"
                );
                return Ok(None);
            }
        };

        match serde_json::from_str(&content) {
            Ok(marker) => Ok(Some(marker)),
            Err(error) => {
                tracing::warn!(
                    path = %marker_path.display(),
                    error = %error,
                    "Ignoring malformed agent-home credential projection marker"
                );
                Ok(None)
            }
        }
    }

    pub(super) async fn write_agent_home_projection_marker(
        agent_home: &Path,
        account: &ah_credentials::Account,
        credential_path: &Path,
    ) -> anyhow::Result<()> {
        let marker_path = Self::agent_home_projection_marker_path(agent_home);
        if let Some(parent) = marker_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let marker = AgentHomeCredentialProjection {
            schema_version: 1,
            agent: account.agent,
            account_name: account.name.clone(),
            credential_path: credential_path
                .strip_prefix(agent_home)
                .unwrap_or(credential_path)
                .to_path_buf(),
            projected_at: chrono::Utc::now().to_rfc3339(),
        };
        let content = serde_json::to_string_pretty(&marker)
            .context("Failed to serialize agent-home credential projection marker")?;
        tokio::fs::write(&marker_path, content).await.with_context(|| {
            format!(
                "Failed to write agent-home credential projection marker '{}'",
                marker_path.display()
            )
        })?;
        Self::set_owner_read_write_permissions(&marker_path).await?;
        Ok(())
    }

    pub(super) fn projection_marker_matches_account(
        marker: &AgentHomeCredentialProjection,
        account: &ah_credentials::Account,
    ) -> bool {
        marker.schema_version == 1
            && marker.agent == account.agent
            && marker.account_name == account.name
            && marker.credential_path == Self::agent_home_credential_relative_path(account.agent)
    }

    /// Write `contents` to the credential file `path` so that it is never
    /// readable by anyone but its owner, not even for an instant.
    ///
    /// A new file is created with mode 0600 (rather than created with the
    /// umask's mode and restricted afterwards), and an existing file is
    /// restricted to 0600 before it is truncated and rewritten, so the new
    /// contents never sit in a file with a wider mode.
    pub(super) async fn write_owner_only_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
        use tokio::io::AsyncWriteExt as _;

        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            options.mode(0o600);
        }
        let mut file = options
            .open(path)
            .await
            .with_context(|| format!("Failed to open credential file '{}'", path.display()))?;
        // `mode` applies only when the file is created; an existing file keeps
        // its mode, so restrict it before any new contents reach it.
        Self::set_owner_read_write_permissions(path).await?;
        file.set_len(0)
            .await
            .with_context(|| format!("Failed to truncate credential file '{}'", path.display()))?;
        file.write_all(contents)
            .await
            .with_context(|| format!("Failed to write credential file '{}'", path.display()))?;
        file.flush()
            .await
            .with_context(|| format!("Failed to write credential file '{}'", path.display()))?;
        Ok(())
    }

    pub(super) async fn set_owner_read_write_permissions(path: &Path) -> anyhow::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = tokio::fs::metadata(path).await?.permissions();
            perms.set_mode(0o600);
            tokio::fs::set_permissions(path, perms).await?;
        }

        #[cfg(not(unix))]
        {
            let _ = path;
        }

        Ok(())
    }

    pub(super) async fn read_json_file_if_present(
        path: &Path,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let bytes = match tokio::fs::read(path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("Failed to read credential file '{}'", path.display())
                });
            }
        };

        let json = serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "Credential file '{}' exists but does not contain valid JSON",
                path.display()
            )
        })?;
        Ok(Some(json))
    }

    pub(super) async fn modified_time(path: &Path) -> Option<std::time::SystemTime> {
        tokio::fs::metadata(path).await.ok()?.modified().ok()
    }

    pub(super) fn external_host_credential_candidate_paths(agent: AgentSoftware) -> Vec<PathBuf> {
        let mut paths = Vec::new();

        if agent == AgentSoftware::Codex {
            if let Ok(codex_home) = std::env::var("CODEX_HOME") {
                let codex_home = codex_home.trim();
                if !codex_home.is_empty() {
                    paths.push(PathBuf::from(codex_home).join("auth.json"));
                }
            }
        }

        if agent == AgentSoftware::Grok {
            if let Ok(grok_home) = std::env::var("GROK_HOME") {
                let grok_home = grok_home.trim();
                if !grok_home.is_empty() {
                    paths.push(PathBuf::from(grok_home).join("auth.json"));
                }
            }
        }

        if let Some(real_home) = ah_core::user_home::resolve_real_user_home() {
            match agent {
                AgentSoftware::Claude => {
                    paths.push(real_home.join(".claude/.credentials.json"));
                    paths.push(real_home.join(".claude/credentials.json"));
                    paths.push(real_home.join(".config/claude/.credentials.json"));
                    paths.push(real_home.join(".config/claude/credentials.json"));
                }
                AgentSoftware::Codex => {
                    paths.push(real_home.join(".codex/auth.json"));
                }
                AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                    paths.push(real_home.join(".config/cursor/auth.json"));
                    paths.push(real_home.join(".cursor/credentials.json"));
                }
                AgentSoftware::Copilot => {
                    paths.push(real_home.join(".config/github-copilot/hosts.json"));
                }
                AgentSoftware::Gemini => {
                    paths.push(real_home.join(".gemini/oauth_creds.json"));
                    paths.push(real_home.join(".gemini/settings.json"));
                }
                AgentSoftware::Grok => {
                    paths.push(real_home.join(".grok/auth.json"));
                }
                AgentSoftware::AntiGravity => {
                    // agy's two token files only. A login kept in the OS
                    // keyring (agy 1.4.x's default) has no path; the
                    // no-account launch reaches it through agy itself.
                    let locations =
                        ah_agents::antigravity::AgyCredentialLocations::from_process_env();
                    paths.extend(locations.cli_token_file);
                    paths.extend(locations.jetski_token_file);
                }
                AgentSoftware::Muse => {}
                _ => {
                    paths.push(real_home.join(Self::agent_home_credential_relative_path(agent)));
                }
            }
        }

        let mut seen = HashSet::new();
        paths.into_iter().filter(|path| seen.insert(path.clone())).collect()
    }

    pub(super) fn json_timestamp_at(credentials: &serde_json::Value, path: &[&str]) -> Option<i64> {
        let mut value = credentials;
        for segment in path {
            value = value.get(*segment)?;
        }
        Self::parse_credential_timestamp(value)
    }

    pub(super) fn parse_credential_timestamp(value: &serde_json::Value) -> Option<i64> {
        match value {
            serde_json::Value::Number(number) => number
                .as_i64()
                .or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok()))
                .or_else(|| number.as_f64().map(|value| value as i64))
                .map(Self::normalise_epoch_timestamp),
            serde_json::Value::String(value) => {
                let value = value.trim();
                if value.is_empty() {
                    return None;
                }

                if let Ok(number) = value.parse::<i64>() {
                    return Some(Self::normalise_epoch_timestamp(number));
                }

                chrono::DateTime::parse_from_rfc3339(value)
                    .ok()
                    .map(|timestamp| timestamp.timestamp())
            }
            _ => None,
        }
    }

    pub(super) fn normalise_epoch_timestamp(timestamp: i64) -> i64 {
        // Values past year 2286 in seconds are almost certainly millisecond
        // epochs (Claude stores `expiresAt` this way).
        if timestamp.abs() > 10_000_000_000 {
            timestamp / 1_000
        } else {
            timestamp
        }
    }

    pub(super) fn credential_logical_freshness(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> Option<i64> {
        let agent_paths: &[&[&str]] = match agent {
            AgentSoftware::Claude => &[
                &["claudeAiOauth", "expiresAt"],
                &["claudeAiOauth", "expires_at"],
                &["expiresAt"],
                &["expires_at"],
                &["updatedAt"],
                &["lastRefresh"],
            ],
            AgentSoftware::Codex => &[
                &["tokens", "expires_at"],
                &["tokens", "expiresAt"],
                &["oauth", "expires_at"],
                &["oauth", "expiresAt"],
                &["expires_at"],
                &["expiresAt"],
                &["last_refresh"],
                &["lastRefresh"],
            ],
            AgentSoftware::CursorCli | AgentSoftware::Cursor => &[
                &["cursorAuth", "expiresAt"],
                &["cursorAuth", "expires_at"],
                &["cursorAuth/expiresAt"],
                &["cursorAuth/expires_at"],
                &["expiresAt"],
                &["expires_at"],
                &["updatedAt"],
                &["lastRefresh"],
            ],
            AgentSoftware::Copilot => &[
                &["expiresAt"],
                &["expires_at"],
                &["updatedAt"],
                &["last_used_at"],
                &["lastRefresh"],
            ],
            // agy's `StoredToken` wraps a Go `oauth2.Token`, whose expiry is
            // the RFC 3339 `expiry` field:
            // https://pkg.go.dev/golang.org/x/oauth2#Token
            AgentSoftware::AntiGravity => &[&["token", "expiry"]],
            _ => &[],
        };

        agent_paths
            .iter()
            .chain(
                [
                    &["expires_at"][..],
                    &["expiresAt"][..],
                    &["expiry"][..],
                    &["expiration"][..],
                    &["expirationTime"][..],
                    &["expiration_time"][..],
                    &["updated_at"][..],
                    &["updatedAt"][..],
                    &["last_refresh"][..],
                    &["lastRefresh"][..],
                ]
                .iter(),
            )
            .filter_map(|path| Self::json_timestamp_at(credentials, path))
            .max()
    }

    pub(super) async fn credential_candidate_is_fresher(
        agent: AgentSoftware,
        candidate_credentials: &serde_json::Value,
        baseline_credentials: &serde_json::Value,
        candidate_path: &Path,
        baseline_path: &Path,
    ) -> bool {
        let candidate_freshness = Self::credential_logical_freshness(agent, candidate_credentials);
        let baseline_freshness = Self::credential_logical_freshness(agent, baseline_credentials);

        if let (Some(candidate), Some(baseline)) = (candidate_freshness, baseline_freshness) {
            if candidate != baseline {
                return candidate > baseline;
            }
        }

        let Some(candidate_mtime) = Self::modified_time(candidate_path).await else {
            return false;
        };
        let Some(baseline_mtime) = Self::modified_time(baseline_path).await else {
            return false;
        };

        candidate_mtime > baseline_mtime
    }

    pub(super) async fn has_multiple_active_accounts_for_agent(
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
    ) -> bool {
        let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
        if let Err(error) = registry.load().await {
            // The cause itself is withheld, as established by `3d48bd312`:
            // `ah_credentials::Error` renders its source, and `Error::Toml`
            // quotes the offending line of `accounts.toml` verbatim — a line
            // that can itself be a secret. `public_classification` is derived
            // from the variant, never from file content, so it keeps this WARN
            // actionable without turning the log into a disclosure channel.
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                error_kind = error.public_classification(),
                "Could not load credential registry while checking agent-home credential ownership"
            );
            return false;
        }

        registry.active_accounts_for_agent(&account.agent).await.len() > 1
    }

    pub(super) fn insert_json_identity(
        identities: &mut HashSet<String>,
        credentials: &serde_json::Value,
        path: &[&str],
    ) {
        if let Some(value) = ah_credentials::provider_headers::json_string_at(credentials, path) {
            let value = value.trim().to_ascii_lowercase();
            if !value.is_empty() {
                identities.insert(value);
            }
        }
    }

    pub(super) fn credential_account_identities(
        agent: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> HashSet<String> {
        let mut identities = HashSet::new();

        let common_paths: &[&[&str]] = &[
            &["account_id"],
            &["accountId"],
            &["user_id"],
            &["userId"],
            &["email"],
            &["login"],
            &["account", "id"],
            &["account", "email"],
            &["user", "id"],
            &["user", "email"],
        ];
        for path in common_paths {
            Self::insert_json_identity(&mut identities, credentials, path);
        }

        match agent {
            AgentSoftware::Claude => {
                for path in [
                    &["oauthAccount", "accountUuid"][..],
                    &["oauthAccount", "uuid"][..],
                    &["oauthAccount", "id"][..],
                    &["oauthAccount", "emailAddress"][..],
                    &["oauthAccount", "email"][..],
                    &["claudeAiOauth", "accountUuid"][..],
                    &["claudeAiOauth", "emailAddress"][..],
                    &["claudeAiOauth", "email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            AgentSoftware::Codex => {
                for path in [
                    &["chatgpt_account_id"][..],
                    &["oauth", "chatgpt_account_id"][..],
                    &["oauth", "account_id"][..],
                    &["tokens", "chatgpt_account_id"][..],
                    &["tokens", "account_id"][..],
                    &["tokens", "email"][..],
                    &["user", "email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                for path in [
                    &["cursorAuth", "accountId"][..],
                    &["cursorAuth", "userId"][..],
                    &["cursorAuth", "email"][..],
                    &["cursorAuth/accountId"][..],
                    &["cursorAuth/userId"][..],
                    &["cursorAuth/email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            AgentSoftware::Copilot => {
                for path in [
                    &["last_logged_in_user"][..],
                    &["last_logged_in_user", "login"][..],
                    &["last_logged_in_user", "email"][..],
                ] {
                    Self::insert_json_identity(&mut identities, credentials, path);
                }
            }
            _ => {}
        }

        identities
    }

    pub(super) fn account_identifier_matches(
        account: &ah_credentials::Account,
        identity: &str,
    ) -> bool {
        let identity = identity.trim();
        account
            .all_identifiers()
            .iter()
            .any(|identifier| identifier.eq_ignore_ascii_case(identity))
    }

    pub(super) async fn external_host_candidate_matches_account(
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
        baseline_credentials: &serde_json::Value,
        candidate_credentials: &serde_json::Value,
    ) -> bool {
        let candidate_identities =
            Self::credential_account_identities(account.agent, candidate_credentials);
        let baseline_identities =
            Self::credential_account_identities(account.agent, baseline_credentials);

        if !candidate_identities.is_empty()
            && !baseline_identities.is_empty()
            && candidate_identities.is_disjoint(&baseline_identities)
        {
            tracing::debug!(
                account = %account.name,
                agent = ?account.agent,
                "Ignoring host credential candidate because its account identity differs from the selected account"
            );
            return false;
        }

        if candidate_identities
            .iter()
            .any(|identity| Self::account_identifier_matches(account, identity))
        {
            return true;
        }

        if !candidate_identities.is_empty()
            && !baseline_identities.is_empty()
            && !candidate_identities.is_disjoint(&baseline_identities)
        {
            return true;
        }

        if Self::has_multiple_active_accounts_for_agent(credentials_config, account).await {
            tracing::debug!(
                account = %account.name,
                agent = ?account.agent,
                "Ignoring unattributed host credential candidate because multiple active accounts exist for this agent"
            );
            return false;
        }

        true
    }

    pub(super) async fn read_external_host_credentials_if_fresher(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
        current: &StoredAccountCredentialMaterial,
    ) -> anyhow::Result<Option<StoredAccountCredentialMaterial>> {
        // A projected registry is intentionally complete for this launch even
        // though it contains only one account. Consulting native host files at
        // this point could silently replace the explicitly staged credential
        // with unrelated ambient state, especially because the projected
        // registry cannot reveal that the source registry had other accounts.
        if std::env::var_os(CREDENTIALS_STORAGE_OVERRIDE_ENV).is_some() {
            return Ok(None);
        }

        // A shared-scope credential is exempt from refresh orchestration by
        // `CredentialKind`'s own definition: a static key or a long-lived
        // issued token (a `claude setup-token`, a Cursor key, a Copilot PAT)
        // is minted once and reused, so a FRESHER host file cannot carry a
        // newer lineage for it -- there is no lineage to carry.
        //
        // Importing one anyway is actively harmful, not merely redundant. The
        // host's native file is typically a RotatingToken, which
        // `CredentialKind` documents as "must never be shared live: each
        // executor owns its own lineage". Letting it win replaces a shareable
        // credential with a rotating one and then projects that single
        // rotating lineage into every managed home, so the first refresh by
        // any one agent invalidates the token every other agent is holding.
        //
        // Freshness alone cannot see this, and the inversion is
        // self-reinforcing: each refresh makes the host copy look more
        // authoritative than the setup token it displaced.
        //
        // An account whose kind is not recorded is NOT treated as shareable --
        // the unknown case keeps the previous freshness-only behaviour rather
        // than silently suppressing an import the operator may depend on.
        if account.credential_kind.is_some_and(|kind| kind.is_shared()) {
            tracing::debug!(
                account = %account.name,
                agent = ?account.agent,
                kind = account.credential_kind.map(|kind| kind.as_str()),
                "Not consulting host-native credentials: this account's credential kind is shared-scope and needs no refresh orchestration"
            );
            return Ok(None);
        }

        // agy's host token files are candidates for a no-account launch only.
        // Its `StoredToken` carries no account identity, so a host file could
        // never be attributed to the selected account, and with a single agy
        // account the unattributed rule below would let whatever host login
        // has the later expiry replace it. agy 1.4.x also keeps the host login
        // in the OS keyring, so a host file is a legacy or keyring-failure
        // leftover rather than a refresh of this account.
        if account.agent == AgentSoftware::AntiGravity {
            return Ok(None);
        }

        let mut selected: Option<(PathBuf, serde_json::Value)> = None;
        let ah_home = if self.home_isolation.enabled() {
            Some(self.build_home_dir(account.agent)?)
        } else {
            None
        };

        for candidate_path in Self::external_host_credential_candidate_paths(account.agent) {
            if candidate_path == current.credential_path {
                continue;
            }
            if ah_home.as_ref().is_some_and(|home| candidate_path.starts_with(home)) {
                continue;
            }

            let candidate_credentials = match Self::read_json_file_if_present(&candidate_path).await
            {
                Ok(Some(credentials)) => credentials,
                Ok(None) => continue,
                Err(error) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        path = %candidate_path.display(),
                        error = %error,
                        "Ignoring unreadable host credential candidate"
                    );
                    continue;
                }
            };

            let (baseline_path, baseline_credentials) = selected.as_ref().map_or(
                (&current.credential_path, &current.credentials),
                |(path, credentials)| (path, credentials),
            );

            if candidate_credentials == *baseline_credentials {
                continue;
            }
            // A held login's placeholder is never imported, however fresh.
            if ah_credentials::held_placeholder::is_placeholder_login(
                account.agent,
                &candidate_credentials,
            ) {
                tracing::debug!(
                    account = %account.name,
                    agent = ?account.agent,
                    path = %candidate_path.display(),
                    "Ignoring host credential candidate: it is a remote-proxy placeholder login"
                );
                continue;
            }

            if !Self::credential_shapes_compatible(
                account.agent,
                baseline_credentials,
                &candidate_credentials,
            ) {
                tracing::warn!(
                    account = %account.name,
                    agent = ?account.agent,
                    path = %candidate_path.display(),
                    "Ignoring host credential candidate because its provider/auth shape differs from the selected account"
                );
                continue;
            }

            if !Self::external_host_candidate_matches_account(
                credentials_config,
                account,
                baseline_credentials,
                &candidate_credentials,
            )
            .await
            {
                continue;
            }

            if !Self::credential_candidate_is_fresher(
                account.agent,
                &candidate_credentials,
                baseline_credentials,
                &candidate_path,
                baseline_path,
            )
            .await
            {
                continue;
            }

            selected = Some((candidate_path, candidate_credentials));
        }

        let Some((candidate_path, candidate_credentials)) = selected else {
            return Ok(None);
        };

        if account.encrypted {
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                source = %candidate_path.display(),
                "Host credentials are fresher than encrypted registry credentials, but automatic import requires an unlock passphrase; using them for this launch only"
            );
        } else {
            ah_credentials::storage::write_account_credentials(
                credentials_config,
                account,
                &candidate_credentials,
                None,
                None,
            )
            .await
            .with_context(|| {
                format!(
                    "Failed to import refreshed host credentials from '{}' into account '{}'",
                    candidate_path.display(),
                    account.name
                )
            })?;

            tracing::info!(
                account = %account.name,
                agent = ?account.agent,
                source = %candidate_path.display(),
                "Imported fresher host credentials into selected Agent Harbor account"
            );
        }

        Ok(Some(StoredAccountCredentialMaterial {
            credentials: candidate_credentials,
            origin: StoredAccountCredentialOrigin::HostHome(candidate_path.clone()),
            credential_path: candidate_path,
        }))
    }

    pub(super) async fn should_prefer_agent_home_credentials(
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
        candidate: AgentHomeCredentialCandidate<'_>,
    ) -> anyhow::Result<bool> {
        if candidate.registry_credentials == candidate.agent_home_credentials {
            return Ok(false);
        }

        match Self::read_agent_home_projection_marker(candidate.agent_home).await? {
            Some(marker) if !Self::projection_marker_matches_account(&marker, account) => {
                tracing::debug!(
                    account = %account.name,
                    marker_account = %marker.account_name,
                    agent = ?account.agent,
                    "Agent-home credentials belong to another projected account; registry credentials will be projected"
                );
                return Ok(false);
            }
            Some(_) => {}
            None => {
                if Self::has_multiple_active_accounts_for_agent(credentials_config, account).await {
                    tracing::debug!(
                        account = %account.name,
                        agent = ?account.agent,
                        "Agent-home credential projection marker is missing and multiple active accounts exist; registry credentials will be projected"
                    );
                    return Ok(false);
                }
            }
        }

        if !Self::credential_shapes_compatible(
            account.agent,
            candidate.registry_credentials,
            candidate.agent_home_credentials,
        ) {
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                "Ignoring newer-looking agent-home credentials because their provider/auth shape differs from the registry account"
            );
            return Ok(false);
        }

        if !Self::credential_candidate_is_fresher(
            account.agent,
            candidate.agent_home_credentials,
            candidate.registry_credentials,
            candidate.agent_home_credential_path,
            candidate.registry_credential_path,
        )
        .await
        {
            return Ok(false);
        }

        if account.encrypted {
            tracing::warn!(
                account = %account.name,
                agent = ?account.agent,
                storage = %credentials_config.storage_dir().map(|p| p.display().to_string()).unwrap_or_else(|_| "<unresolved>".to_string()),
                "Agent-home credentials are newer than encrypted registry credentials, but automatic re-import requires an unlock passphrase; using them for this launch only"
            );
            return Ok(true);
        }

        ah_credentials::storage::write_account_credentials(
            credentials_config,
            account,
            candidate.agent_home_credentials,
            None,
            None,
        )
        .await
        .with_context(|| {
            format!(
                "Failed to re-import refreshed credentials from '{}' into account '{}'",
                candidate.agent_home_credential_path.display(),
                account.name
            )
        })?;

        tracing::info!(
            account = %account.name,
            agent = ?account.agent,
            source = %candidate.agent_home_credential_path.display(),
            "Re-imported refreshed credentials from AH-managed agent home"
        );

        Ok(true)
    }

    pub(super) async fn read_stored_account_credentials_for_launch(
        &self,
        credentials_config: &ah_credentials::CredentialsConfig,
        account: &ah_credentials::Account,
    ) -> anyhow::Result<StoredAccountCredentialMaterial> {
        // An account the registry records as encrypted at rest has no passphrase
        // at launch; the unlocked vault holds the same credential (G9b).
        let registry_credentials =
            crate::credentials::vault_bridge::read_account_credentials_for_launch(
                credentials_config,
                account,
            )
            .await
            .context("Failed to read credentials from registry")?;
        let registry_credential_path = ah_credentials::storage::credential_file_path(
            credentials_config,
            &account.name,
            &account.agent,
            account.encrypted,
        )
        .context("Failed to resolve registry credential file path")?;

        // The AH-owned home whose native credential may be fresher than the
        // registry: the managed agent home, or for a host-home launch the
        // account's projection home while a launch is using it (a concurrent
        // launch of the same account, or this launch's own projection when
        // the proxy reads the account after the launch preflight refreshed
        // it). Its refreshes are re-imported by the same rules.
        let agent_home = if self.home_isolation.enabled() {
            Some(self.build_home_dir(account.agent)?)
        } else {
            Self::existing_host_home_projection(account)
        };
        let Some(agent_home) = agent_home else {
            let material = StoredAccountCredentialMaterial {
                credentials: registry_credentials,
                origin: StoredAccountCredentialOrigin::Registry,
                credential_path: registry_credential_path,
            };
            if let Some(host_material) = self
                .read_external_host_credentials_if_fresher(credentials_config, account, &material)
                .await?
            {
                return Ok(host_material);
            }
            return Ok(material);
        };
        let (agent_home_credential_path, agent_home_credentials) =
            match Self::freshest_agent_home_credentials(account.agent, &agent_home).await {
                Ok(Some(found)) => found,
                Ok(None) => {
                    let material = StoredAccountCredentialMaterial {
                        credentials: registry_credentials,
                        origin: StoredAccountCredentialOrigin::Registry,
                        credential_path: registry_credential_path,
                    };
                    if let Some(host_material) = self
                        .read_external_host_credentials_if_fresher(
                            credentials_config,
                            account,
                            &material,
                        )
                        .await?
                    {
                        return Ok(host_material);
                    }
                    return Ok(material);
                }
                Err(error) => {
                    tracing::warn!(
                        account = %account.name,
                        agent = ?account.agent,
                        agent_home = %agent_home.display(),
                        error = %error,
                        "Ignoring unreadable AH-managed agent-home credentials and projecting registry credentials"
                    );
                    let material = StoredAccountCredentialMaterial {
                        credentials: registry_credentials,
                        origin: StoredAccountCredentialOrigin::Registry,
                        credential_path: registry_credential_path,
                    };
                    if let Some(host_material) = self
                        .read_external_host_credentials_if_fresher(
                            credentials_config,
                            account,
                            &material,
                        )
                        .await?
                    {
                        return Ok(host_material);
                    }
                    return Ok(material);
                }
            };

        let material = if Self::should_prefer_agent_home_credentials(
            credentials_config,
            account,
            AgentHomeCredentialCandidate {
                registry_credentials: &registry_credentials,
                agent_home_credentials: &agent_home_credentials,
                agent_home: &agent_home,
                agent_home_credential_path: &agent_home_credential_path,
                registry_credential_path: &registry_credential_path,
            },
        )
        .await?
        {
            StoredAccountCredentialMaterial {
                credentials: agent_home_credentials,
                origin: StoredAccountCredentialOrigin::AgentHome(
                    agent_home_credential_path.clone(),
                ),
                credential_path: agent_home_credential_path,
            }
        } else {
            StoredAccountCredentialMaterial {
                credentials: registry_credentials,
                origin: StoredAccountCredentialOrigin::Registry,
                credential_path: registry_credential_path,
            }
        };

        if let Some(host_material) = self
            .read_external_host_credentials_if_fresher(credentials_config, account, &material)
            .await?
        {
            return Ok(host_material);
        }

        Ok(material)
    }

    /// Project credentials from the registry to the agent's home directory.
    ///
    /// If the same AH-managed home already contains a newer credential file for
    /// the same projected account, the home copy is treated as authoritative and
    /// re-imported into the registry. This preserves token refreshes performed by
    /// third-party agents during earlier sessions while still keeping writes out
    /// of the user's real HOME.
    pub(super) async fn copy_registry_credentials(
        &self,
        account: &ah_credentials::Account,
        agent_home: &Path,
    ) -> anyhow::Result<StoredAccountProjection> {
        use tokio::fs;

        let credentials_config = self.load_credentials_config()?;
        let material = self
            .read_stored_account_credentials_for_launch(&credentials_config, account)
            .await?;

        let target_path = Self::agent_home_credential_path(agent_home, account.agent);
        let mirror_paths: Vec<PathBuf> =
            Self::agent_home_credential_mirror_relative_paths(account.agent)
                .into_iter()
                .map(|relative| agent_home.join(relative))
                .collect();
        for path in std::iter::once(&target_path).chain(&mirror_paths) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).await?;
            }
            // agy's token files sit under `.gemini/`, which also holds agy's
            // own state; keep the whole chain owner-only (0700) before any
            // token is written into it. Other agents keep their layout.
            if account.agent == AgentSoftware::AntiGravity {
                Self::restrict_credential_parent_dirs(agent_home, path).await?;
            }
        }

        let credentials_for_agent_home = if account.agent == AgentSoftware::Grok {
            match ah_credentials::provider_headers::grok_credential_info(&material.credentials) {
                Some(credential) if credential.auth_mode == AgentAuthMode::ApiKey => {
                    serde_json::json!({})
                }
                _ => material.credentials.clone(),
            }
        } else if account.agent == AgentSoftware::Opencode {
            // OpenCode reads `auth.json` entries only; an account stored in
            // another accepted shape is written in that one.
            ah_agents::opencode::auth_content_from_account(&material.credentials)
                .map(serde_json::Value::Object)
                .unwrap_or_else(|| material.credentials.clone())
        } else if let Some(file) =
            Self::agent_home_file_from_stored(account.agent, &material.credentials)
        {
            file
        } else if account.agent == AgentSoftware::Claude
            && ah_credentials::provider_headers::claude_setup_token(&material.credentials).is_some()
        {
            // A setup-token is delivered as `CLAUDE_CODE_OAUTH_TOKEN` in the
            // launch environment, not as `.claude/.credentials.json` (whose
            // OAuth shape it does not have); never write the bare token there.
            serde_json::json!({})
        } else {
            material.credentials.clone()
        };
        if account.agent == AgentSoftware::Gemini {
            Self::project_gemini_oauth_files(agent_home, &material.credentials).await?;
        }

        match material.origin {
            StoredAccountCredentialOrigin::AgentHome(path)
                if path == target_path && credentials_for_agent_home == material.credentials =>
            {
                Self::set_owner_read_write_permissions(&target_path).await?;
            }
            StoredAccountCredentialOrigin::HostHome(path)
                if path == target_path && credentials_for_agent_home == material.credentials =>
            {
                Self::set_owner_read_write_permissions(&target_path).await?;
            }
            _ => {
                let credentials_json = serde_json::to_string_pretty(&credentials_for_agent_home)
                    .context("Failed to serialize credentials")?;

                Self::write_owner_only_file(&target_path, credentials_json.as_bytes())
                    .await
                    .context("Failed to write credentials to agent home")?;
            }
        }

        // Mirrors carry the same payload as the primary file (see
        // `agent_home_credential_mirror_relative_paths`). They are rewritten on
        // every projection so a stale copy left by an earlier account can never
        // be the one a stack of the agent reads.
        if !mirror_paths.is_empty() {
            let credentials_json = serde_json::to_string_pretty(&credentials_for_agent_home)
                .context("Failed to serialize credentials")?;
            for mirror_path in &mirror_paths {
                Self::write_owner_only_file(mirror_path, credentials_json.as_bytes())
                    .await
                    .with_context(|| {
                        format!(
                            "Failed to write credentials to agent home '{}'",
                            mirror_path.display()
                        )
                    })?;
            }
        }

        Self::write_agent_home_projection_marker(agent_home, account, &target_path).await?;

        tracing::info!(
            account = %account.name,
            agent = ?account.agent,
            target = %target_path.display(),
            "Projected stored account credentials to AH-managed agent home"
        );

        Ok(StoredAccountProjection {
            credential_path: target_path,
            credentials: material.credentials,
        })
    }
}
