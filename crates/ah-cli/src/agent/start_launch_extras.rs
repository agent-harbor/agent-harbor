// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch's Extensions and connectors: applying the effective Extension set
//! to the agent's configuration, injecting its credentials and starting its
//! connector egress broker (Department SaaS Connectors M7d), and the session
//! its connectors run in (`specs/Department-SaaS-Connectors.md` § "Every
//! connector call has a session", § "A launch with no session id").
//!
//! `AgentStartArgs::run` calls these while it builds the launch; they live
//! here to keep `start.rs` within the repository's file-size limit.

use super::*;

impl AgentStartArgs {
    /// Resolve, translate, materialize, and inject the effective Extension
    /// set at launch (EX4). Returns a teardown guard held for the session, or
    /// `None` when no Extensions are configured/requested (a strict no-op: no
    /// materialization, no vault access).
    ///
    /// Fails closed (bubbling through `run`'s `anyhow::Result`) — before any
    /// vault open — on an Extension the monotonic policy floor withholds, or a
    /// requested Extension that is missing/unresolvable, so a launch never partially
    /// injects. See `specs/Extensions.md` §"Per-Agent Translation" /
    /// §"Credential Integration".
    ///
    /// Department SaaS Connectors M7d: when the set (or the connectors a REST
    /// server's task launch handed over) holds credentialed connectors, the
    /// session's egress broker is started first, after the connector refusals
    /// and before anything is materialized, and held by the returned guard
    /// until the session ends; its host loopback port is returned for the
    /// sandbox to admit.
    ///
    /// Department SaaS Connectors § "Every connector call has a session": the
    /// session its connectors run in was settled before the session was bound
    /// ([`Self::register_connector_session`]); this registers none.
    pub(super) async fn apply_launch_extras(
        &self,
        agent_software: AgentSoftware,
        config: &mut AgentLaunchConfig,
    ) -> anyhow::Result<(
        Option<crate::agent::extensions_launch::ExtensionsTeardownGuard>,
        crate::agent::extensions_launch::ExtensionsSandboxPosture,
        Option<u16>,
        Vec<crate::agent::extensions_launch::ResolvedExtension>,
    )> {
        use crate::agent::extensions_launch::{
            self, ExtensionsProvenance, ExtensionsSandboxPosture, ExtensionsTeardownGuard,
            trust_tier_for_launch,
        };

        let unrestricted = || {
            (
                None,
                ExtensionsSandboxPosture::unrestricted(),
                None,
                Vec::new(),
            )
        };
        // M7f: no department patterns unless this launch's connectors declare
        // them below; a previous launch in this process leaves none behind.
        extensions_launch::export_department_shield_patterns(&[]);

        // M7d: the credentialed connectors a REST server's task launch handed
        // to this launch (the server materialized them; their credentials and
        // their broker are this process's). Read and consumed first, on every
        // path: the agent, and any launch it makes, is not handed this
        // session's connectors.
        let handed_off = extensions_launch::handed_off_connectors();
        std::env::remove_var(ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV);
        let handed_off = handed_off?;

        // Remote executors (devcontainer / VM / cloud) deliver + materialize the
        // effective Extension set INSIDE the executor where the agent runs (see
        // `run_vm_task` → `AH_EXTRAS_BUNDLE_BASE64` → the in-container
        // materialize hook), reusing the SAME resolve/translate/materialize. Skip
        // the LOCAL-executor materialization + credential injection here so a
        // remote launch neither pollutes the host working copy nor opens the
        // local vault; the effective-set credentials ride the cross-executor
        // vault sync, and the delivery fail-closes in `run_vm_task`.
        if self.is_remote_executor_launch() {
            // A remote executor runs no egress broker, so connectors handed
            // over for brokering cannot be served (decision G: never in
            // cleartext).
            if !handed_off.is_empty() {
                anyhow::bail!(
                    "refusing to launch: connector(s) {:?} were handed over for brokering, and \
                     a remote executor (--sandbox-profile {}) runs no connector egress broker \
                     (Department SaaS Connectors M7d)",
                    handed_off.iter().map(|item| item.extra.name()).collect::<Vec<_>>(),
                    self.sandbox_profile_name()
                );
            }
            return Ok(unrestricted());
        }

        // Resolve the effective Extension set (fail-closed) through the EX12 enablement
        // resolver over the merged `extensions` fragment + `--with`/`--without`. `None`
        // ⇒ strict no-op (no Extensions configured/requested). `merged` is the resolved
        // fragment (with the file-array bridge overlaid) — the source of the stored
        // per-extra `options` values threaded into materialization.
        let (per_scope, resolution, resolved, merged) = match self.resolve_effective_extras()? {
            Some(resolution) => resolution,
            None if handed_off.is_empty() => return Ok(unrestricted()),
            None => {
                // Every connector call has a session: obtained (from the
                // daemon when this launch has none) before anything is started
                // or written.
                let connector_session =
                    self.connector_launch_session(&handed_off, agent_software, config).await?;
                let (broker, _) = self
                    .start_connector_broker(&handed_off, connector_session.id(), config)
                    .await?;
                let injection = extensions_launch::apply_handed_off_connectors(
                    &handed_off,
                    config,
                    connector_session.id(),
                    broker.as_ref().map(|broker| broker.access()),
                )?;
                let mut guard = ExtensionsTeardownGuard::for_injected(injection.secrets);
                guard.run_from(handed_off.iter().map(|item| item.dir.clone()));
                let port = broker.as_ref().map(|broker| broker.port());
                if let Some(broker) = broker {
                    guard.hold(Box::new(broker));
                }
                return Ok((
                    Some(guard),
                    ExtensionsSandboxPosture::unrestricted(),
                    port,
                    Vec::new(),
                ));
            }
        };

        // EX7/EX8: derive the sandbox egress posture from the effective set's
        // trust tier. A third-party Extension (introduced by an untrusted workspace
        // scope) that declares `http`/`sse` MCP servers restricts the session's
        // egress to exactly those declared hosts (EX8 per-host allowlist,
        // enforced by the sandbox nftables ruleset on Linux); a third-party set
        // with no reachable MCP host keeps the coarse EX7 clamp (network off).
        // Applied by the caller before sandbox setup.
        let egress_hosts = extensions_launch::declared_egress_hosts(&resolved);
        let posture = ExtensionsSandboxPosture::for_tier(
            trust_tier_for_launch(&per_scope, &resolution, &resolved),
            egress_hosts,
        );
        for note in &posture.notes {
            tracing::info!(target: "ah::agent::extensions", "{note}");
        }

        // Department SaaS Connectors M7f (decision E): the connectors'
        // `shield_patterns` run in the session's LLM proxy. Resolved here,
        // before anything is materialized or injected: an unknown pattern name
        // refuses the launch, and so does a launch whose LLM traffic does not
        // pass through the shielding proxy while a connector declares one.
        let department_shield_patterns = extensions_launch::department_shield_for_launch(
            &resolved,
            &self.llm_traffic_route(agent_software),
        )?;

        let caps = agent_software.extra_translation_capability();
        let version = caps.verified_version;
        let root = config.working_dir.clone();

        // EX12/EX13: the per-Extension option override map threaded into the
        // translator — the stored per-scope `extensions.<name>.options.<key>` values
        // from the merged fragment with the per-task `--with name:key=value`
        // overrides layered on top — so an operator-selected option value reaches
        // the materialized skill / MCP artifact via `${options.<key>}`.
        let option_overrides =
            extensions_launch::build_launch_option_overrides(&merged, &resolved, &self.with_extras);

        // M7d (decisions F and G): the session's egress broker, bound to
        // exactly the credentialed connectors of this launch (and of a REST
        // server's hand-over), started before anything is materialized. A
        // credential that cannot be bound, or a broker that cannot start,
        // refuses the launch here.
        let broker_set: Vec<extensions_launch::ResolvedExtension> =
            resolved.iter().chain(handed_off.iter()).cloned().collect();
        // Department SaaS Connectors § "Every connector call has a session":
        // the session every connector of this launch (and of a REST server's
        // hand-over) runs in, obtained from the daemon when the launch has
        // none, before the broker starts or anything is materialized. A
        // registered session is held for the launch and settled with it; a
        // refusal below drops it unlaunched, which settles it as failed.
        let connector_session =
            self.connector_launch_session(&broker_set, agent_software, config).await?;
        let (connector_broker, vault_passphrase) =
            self.start_connector_broker(&broker_set, connector_session.id(), config).await?;
        let broker_access = connector_broker.as_ref().map(|broker| broker.access().clone());
        let connector_broker_port = connector_broker.as_ref().map(|broker| broker.port());

        // Materialize the native artifacts, then inject credentials from the
        // vault. If injection fails closed (missing/ambiguous secret, locked
        // vault, …) the just-materialized artifacts are torn down before the
        // error propagates, so a fail-closed launch never leaves stale
        // skill/MCP files on disk.
        let materialized = extensions_launch::materialize_apply_and_inject_with_options(
            &resolved,
            agent_software,
            version,
            &root,
            config,
            &option_overrides,
            // Each connector's gateway gets it as `--session`: its policy
            // decides the reads and every held proposal is bound to it.
            connector_session.id(),
            broker_access.as_ref(),
            |config| self.inject_launch_credentials(config, &resolved, vault_passphrase),
        )?;

        for diagnostic in &materialized.unsupported {
            tracing::warn!(target: "ah::agent::extensions", "{diagnostic}");
        }
        // The capture wrapper's command line carries them to the proxy
        // (`secret_shielding_launch_args`), and the wrapper step refuses the
        // launch if it cannot build a wrapper that does
        // (`prepare_agent_command_with_optional_request_capture`).
        debug_assert_eq!(
            materialized.department_shield_patterns,
            department_shield_patterns
        );
        extensions_launch::export_department_shield_patterns(&department_shield_patterns);
        if !department_shield_patterns.is_empty() {
            tracing::info!(
                target: "ah::agent::extensions",
                patterns = ?department_shield_patterns
                    .iter()
                    .map(|pattern| pattern.name())
                    .collect::<Vec<_>>(),
                "Connector shield patterns passed to the session's LLM proxy"
            );
        }

        // Effective-set provenance for audit (names, versions, credential
        // scopes; never secret material), written under the session's isolated
        // home so it is torn down with the session.
        let provenance = ExtensionsProvenance::from_resolved(agent_software, version, &resolved);
        let provenance_path =
            config.home_dir.join(".ah").join("extensions").join("effective-set.json");
        if let Err(error) = provenance.write_to(&provenance_path) {
            tracing::warn!(
                target: "ah::agent::extensions",
                error = %error,
                "Failed to write Extensions effective-set provenance"
            );
        }

        let effective: Vec<String> = resolved.iter().map(|item| item.reference.clone()).collect();
        tracing::info!(
            target: "ah::agent::extensions",
            extras = ?effective,
            agent = ?agent_software,
            "Resolved effective Extension set for launch"
        );

        let mut guard = ExtensionsTeardownGuard::new(&materialized);
        guard.run_from(broker_set.iter().map(|item| item.dir.clone()));
        if !handed_off.is_empty() {
            let injection = extensions_launch::apply_handed_off_connectors(
                &handed_off,
                config,
                connector_session.id(),
                broker_access.as_ref(),
            )?;
            guard.push_injected_secrets(injection.secrets);
        }
        // The broker ends with the session.
        if let Some(broker) = connector_broker {
            guard.hold(Box::new(broker));
        }

        // EX14: resolve AND materialize the per-role effective sets (session-loop
        // roles + `[[review_agents]]` + the launch `--role-with`/`--role-without`
        // flags) against the task's session-affecting set. Each role materializes
        // its own effective set = `UNION(task session set, role set) \
        // role.without` under a role-scoped root, torn down with the session.
        // Best-effort: a config/role hiccup never fails a launch whose per-task set
        // already resolved.
        self.apply_launch_role_extensions(
            &effective,
            agent_software,
            version,
            &root,
            &option_overrides,
            &mut guard,
        );

        Ok((Some(guard), posture, connector_broker_port, resolved))
    }

    /// EX14: resolve, record, AND materialize the per-role effective Extension sets for
    /// this launch.
    ///
    /// Folds the config-declared session-loop role config (`[roles.<role>]`) and
    /// the `[[review_agents]]` entries with the launch `--role-with` /
    /// `--role-without` selections, then resolves each role's effective set
    /// against `task_session` (the task's session-affecting Extension set) via the
    /// shared [`ah_extensions::role`] resolver:
    /// `UNION(task session set, role set) \ role.without`, with any
    /// non-`affects_sessions` Extension named for a role reported as ineligible.
    ///
    /// Best-effort and side-effect-free beyond logging: a config-load failure or a
    /// malformed CLI selection is logged, never propagated, so it cannot break a
    /// launch whose per-task effective set already resolved.
    pub(super) fn apply_launch_role_extensions(
        &self,
        task_session: &[String],
        agent_software: AgentSoftware,
        version: &str,
        task_root: &std::path::Path,
        option_overrides: &std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, String>,
        >,
        guard: &mut crate::agent::extensions_launch::ExtensionsTeardownGuard,
    ) {
        use crate::agent::extensions_launch::{self, DirExtensionStore};
        use ah_extensions::enablement::ExtensionFacts;

        // Load the merged config to read the role config sources. A load hiccup with
        // no CLI role flags is a strict no-op.
        let mut loaded_config = None;
        let (session_loop_roles, review_agents) = {
            let repo_path = self.session_repo_root();
            match crate::config::load_config(repo_path.as_deref(), None, None) {
                Ok(result) => {
                    let roles = (
                        crate::role_extensions::session_loop_roles_from_json(&result.resolved_json),
                        crate::role_extensions::review_agents_from_json(&result.resolved_json),
                    );
                    loaded_config = Some(result);
                    roles
                }
                Err(error) => {
                    if self.role_with_extras.is_empty() && self.role_without_extras.is_empty() {
                        return;
                    }
                    tracing::debug!(
                        target: "ah::agent::extensions",
                        error = %error,
                        "Config load failed while resolving per-role Extensions; using CLI role flags only"
                    );
                    (std::collections::BTreeMap::new(), Vec::new())
                }
            }
        };

        let roles = match crate::role_extensions::collect_role_extensions(
            &session_loop_roles,
            &review_agents,
            &self.role_with_extras,
            &self.role_without_extras,
        ) {
            Ok(roles) => roles,
            Err(error) => {
                tracing::warn!(
                    target: "ah::agent::extensions",
                    error = %error,
                    "Invalid --role-with/--role-without selection; skipping per-role Extensions"
                );
                return;
            }
        };
        if roles.is_empty() {
            return;
        }

        // Classify an Extension by loading its manifest from the store (an unresolvable
        // name is treated conservatively as session-affecting, matching the resolver).
        // The built-in Extensions resolve beneath the installed ones, through the
        // ah-lib chain the loaded configuration's trusted layers select.
        let store: Box<dyn ah_extensions::store::ExtensionStore> = match &loaded_config {
            Some(config) => Box::new(crate::extensions_resolve::resolution_store_over(
                config,
                self.extensions_store_roots(),
            )),
            None => Box::new(DirExtensionStore::new(self.extensions_store_roots())),
        };
        let facts = |name: &str| ExtensionFacts::from_store(&*store, name);

        let resolved =
            crate::role_extensions::resolve_launch_role_extensions(&roles, task_session, facts);
        for (role, out) in &resolved {
            tracing::info!(
                target: "ah::agent::extensions",
                role = %role,
                extras = ?out.effective,
                "Resolved per-role effective Extension set for launch"
            );
            for ineligible in &out.ineligible {
                tracing::warn!(
                    target: "ah::agent::extensions",
                    role = %role,
                    extra = %ineligible.extra,
                    "Per-role Extension rejected: {}",
                    ineligible.reason
                );
            }

            // Materialize this role's effective set under its own role-scoped root
            // and hold it on the session teardown guard. A role whose effective set
            // is identical to the task set (no role-specific additions/removals)
            // still materializes its own copy so the sub-agent runs with exactly
            // its resolved set. Best-effort: a materialization hiccup for one role
            // is logged, never fatal.
            if out.effective.is_empty() {
                continue;
            }
            match extensions_launch::materialize_role_extensions(
                role,
                &out.effective,
                store.as_ref(),
                agent_software,
                version,
                option_overrides,
                task_root,
            ) {
                Ok(role_materialized) => {
                    tracing::info!(
                        target: "ah::agent::extensions",
                        role = %role,
                        root = %role_materialized.root.display(),
                        artifacts = role_materialized.artifacts.len(),
                        "Materialized per-role effective Extension set"
                    );
                    let trusted = loaded_config.as_ref().is_none_or(|config| {
                        role_is_set_by_trusted_layers(&config.provenance, role, &review_agents)
                    });
                    guard.run_from(role_extension_dirs(
                        role,
                        &role_materialized.extensions,
                        task_session,
                        &self.role_with_extras,
                        trusted,
                    ));
                    guard.push_materialization(role_materialized.outcome, role_materialized.root);
                }
                Err(error) => tracing::warn!(
                    target: "ah::agent::extensions",
                    role = %role,
                    error = %error,
                    "Failed to materialize per-role Extension set; skipping role artifacts"
                ),
            }
        }
    }

    /// Resolve every credential target the resolved Extensions declare from the
    /// vault: `env` placeholders folded into `config.env_vars`, `file` targets
    /// written under the isolated home (0600), and `keychain` targets stored in
    /// the OS/session keystore. A **no-op** (opening no vault) when the effective
    /// set declared no credential of any kind — a skills-only set never touches
    /// the vault. Fails closed on an un-enrolled/locked vault or a
    /// missing/ambiguous secret; the caller ([`materialize_apply_and_inject`])
    /// tears down the materialized artifacts on any such failure, and the
    /// injector removes any secret it partially materialized.
    ///
    /// A connector's credentials are brokered (M7d): their targets receive
    /// `ah_broker_ref:<svc>:<cred>`, and the vault is opened only when some
    /// other Extension declares a credential, with `passphrase` (the one the
    /// broker's unlock used, if any) so the user is not asked twice.
    pub(super) fn inject_launch_credentials(
        &self,
        config: &mut AgentLaunchConfig,
        resolved: &[crate::agent::extensions_launch::ResolvedExtension],
        passphrase: Option<zeroize::Zeroizing<String>>,
    ) -> anyhow::Result<crate::agent::extensions_launch::CredentialInjection> {
        // A credential of ANY target kind (env/file/keychain) requires the vault;
        // a skills-only / MCP-only effective set declares none and stays a no-op.
        let has_credentials =
            resolved.iter().any(|item| !item.extra.manifest.credentials.is_empty());
        if !has_credentials {
            return Ok(crate::agent::extensions_launch::CredentialInjection::default());
        }
        if !crate::agent::extensions_launch::launch_needs_vault(resolved) {
            // Only connectors' credentials: placeholders, no vault.
            let injection =
                crate::agent::extensions_launch::inject_credentials_with(resolved, config, None)?;
            tracing::info!(
                target: "ah::agent::extensions",
                env_injected = injection.env_injected,
                secrets = injection.secrets.len(),
                "Materialized brokered connector credentials as broker placeholders"
            );
            return Ok(injection);
        }
        let (mut vault, _) = self.open_launch_vault(passphrase.map(|p| p.to_string()))?;
        let injection =
            crate::agent::extensions_launch::inject_credentials(resolved, config, &mut vault)?;
        tracing::info!(
            target: "ah::agent::extensions",
            env_injected = injection.env_injected,
            secrets = injection.secrets.len(),
            "Injected Extension credentials from the vault (env placeholders + file/keychain secrets)"
        );
        Ok(injection)
    }

    /// The session `set`'s connectors run in
    /// (`specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session"): this launch's own session id when it has one (`--session-id`,
    /// `AH_SESSION_ID`, or a sub-session report's, adopted by
    /// [`Self::bind_launch_session`] before this runs, or the one
    /// [`Self::register_connector_session`] had the daemon register). A set
    /// without a connector asks nothing; one with a connector and no session
    /// is refused, naming the connector, and never registers one here.
    pub(super) async fn connector_launch_session(
        &self,
        set: &[crate::agent::extensions_launch::ResolvedExtension],
        agent_software: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<crate::agent::connector_session::ConnectorLaunchSession> {
        crate::agent::connector_session::connector_launch_session(
            set,
            self.session_id.as_deref(),
            // A session this launch's launcher registered was matched to its
            // catalog workspace before the session was bound
            // (`Self::register_connector_session`).
            false,
            // Never asks the daemon: `Self::register_connector_session` gave a
            // launch with a connector its session before the session's
            // notification readers were bound to it, so a registration here
            // would split the run in two sessions. A launch that reached here
            // without one is refused, naming the connector.
            || -> anyhow::Result<crate::session_write::SessionWriteRoute> {
                anyhow::bail!(
                    "this launch's session was not registered before its notification readers \
                     were bound, and a connector's session is registered only then"
                )
            },
            &config.working_dir,
            agent_software,
        )
        .await
    }

    /// The session the connectors of this launch need, settled before the
    /// launch binds its session's notification readers
    /// ([`Self::bind_launch_session`]), so they bind to it
    /// (`specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session"; § "The agent runs in the registered session").
    ///
    /// Resolves the effective Extension set and the connectors a REST
    /// server's launch handed over (both read again, and acted on, by
    /// [`Self::apply_launch_extras`]) and, when they hold a connector:
    ///
    /// - with no session id (none given, none a sub-session report put in
    ///   `config`), has the daemon register one and returns it, for the caller
    ///   to run the agent in ([`Self::run_agent_in_registered_session`]);
    /// - with a session this launch's launcher registered (a recorded
    ///   `ah <agent>` launch's `--no-record` child, a detached launch's
    ///   child), has the daemon record on it the catalog workspace that
    ///   enrolled the checkout, as it does for a session it registers.
    ///
    /// A remote-executor launch delivers its connectors elsewhere and asks
    /// nothing here.
    pub(super) async fn register_connector_session(
        &self,
        agent_software: AgentSoftware,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<Option<crate::agent::connector_session::RegisteredConnectorSession>> {
        if self.is_remote_executor_launch() {
            return Ok(None);
        }
        let handed_off = crate::agent::extensions_launch::handed_off_connectors()?;
        let resolved = self
            .resolve_effective_extras()?
            .map(|(_, _, resolved, _)| resolved)
            .unwrap_or_default();
        let set: Vec<_> = resolved.into_iter().chain(handed_off).collect();
        // The session the launch runs as: a sub-session report's id in
        // `config` wins, as `Self::bind_launch_session` adopts it.
        let given = config
            .env_vars
            .iter()
            .find(|(key, _)| key == "AH_SESSION_ID")
            .map(|(_, id)| id.clone())
            .or_else(|| self.session_id.clone());
        let given_by_launcher =
            given.as_deref().is_some_and(crate::session_priority::registered_by_launcher);
        let mut session = crate::agent::connector_session::connector_launch_session(
            &set,
            given.as_deref(),
            given_by_launcher,
            crate::agent::connector_session::local_daemon_route,
            &config.working_dir,
            agent_software,
        )
        .await?;
        Ok(session.take_registration())
    }

    /// Run this launch's agent in `registered`, the session the daemon
    /// registered for its connectors (`specs/Department-SaaS-Connectors.md`
    /// § "The agent runs in the registered session"): the launch's session id
    /// becomes it, so every launch arm that hands the agent its session
    /// (`AH_SESSION_ID`) hands it this one, the same id each gateway was given
    /// as `--session`; and its row is the row this launch settles with the
    /// agent's end ([`Self::adopted_session_row`]), which also makes the launch
    /// wait for its agent instead of `exec`ing it. Returns the handle, for the
    /// caller to hold until the launch ends.
    ///
    /// Only a launch that had no session id registers one, so nothing else
    /// registered a row for it: neither a recorder (whose `--no-record` child
    /// is given the recorder's session) nor a launch's own priority row
    /// (registered only for a session a recorder names).
    pub(crate) fn run_agent_in_registered_session(
        &mut self,
        registered: crate::agent::connector_session::RegisteredConnectorSession,
        config: &mut AgentLaunchConfig,
    ) -> crate::agent::connector_session::RegisteredConnectorSession {
        let id = registered.id().to_string();
        config.env_vars.retain(|(key, _)| key != "AH_SESSION_ID");
        config.env_vars.push(("AH_SESSION_ID".to_string(), id.clone()));
        self.session_id = Some(id);
        // The row's stop-signal handling, watching it since the daemon held
        // it (installed before the registration was asked for): until the
        // launch takes it over to hand execution to its agent, a stop signal
        // (a passphrase prompt, the workspace's preparation) settles the row
        // and ends the launch, rather than end it by the signal's default
        // action with the row left `running`.
        let stop_signals = registered.stop_signals();
        if self.launch_stop_signals.is_none() {
            self.launch_stop_signals = stop_signals.clone();
        }
        self.adopted_session_row =
            Some(registered.adopted_row_location().with_stop_signals(stop_signals));
        registered
    }

    /// Start the session's connector egress broker for the credentialed
    /// connectors among `set` (Department SaaS Connectors M7d, decision F),
    /// after the connector refusals; `None` (no vault opened) when there are
    /// none. Returns the broker and the passphrase its vault unlock used, so
    /// the credential injection that follows need not ask again.
    ///
    /// The broker listens on the host's loopback; a Linux sandbox reaches it
    /// at its uplink's host address (`sandbox_core::SLIRP_HOST_ADDR`, the
    /// listener's port named as the launch's host-loopback exception). The
    /// broker is Unix-only: elsewhere a credentialed connector is refused.
    pub(super) async fn start_connector_broker(
        &self,
        set: &[crate::agent::extensions_launch::ResolvedExtension],
        session_id: Option<&str>,
        config: &AgentLaunchConfig,
    ) -> anyhow::Result<(ConnectorBrokerSlot, Option<zeroize::Zeroizing<String>>)> {
        crate::agent::extensions_launch::refuse_connectors_before_launch(
            set,
            session_id,
            cfg!(unix),
        )?;
        #[cfg(unix)]
        {
            use crate::agent::connector_broker_launch::{
                broker_ca_dir, start_session_connector_broker,
            };
            if !set.iter().any(|item| {
                crate::agent::extensions_launch::is_credentialed_connector(&item.extra.manifest)
            }) {
                return Ok((None, None));
            }
            #[cfg(target_os = "linux")]
            let reach =
                self.sandboxed().then_some(std::net::IpAddr::V4(sandbox_core::SLIRP_HOST_ADDR));
            #[cfg(not(target_os = "linux"))]
            let reach: Option<std::net::IpAddr> = None;
            let mut passphrase = None;
            let broker = start_session_connector_broker(
                set,
                || {
                    let (vault, how) = self.open_launch_vault(None)?;
                    passphrase = how.passphrase().map(|p| zeroize::Zeroizing::new(p.to_string()));
                    Ok(vault)
                },
                llm_api_proxy::connector_broker::ConnectorBrokerConfig::for_session()
                    .context("refusing to launch: the connector egress broker's CA")?,
                &broker_ca_dir(&config.home_dir),
                reach,
            )
            .await?;
            Ok((broker, passphrase))
        }
        #[cfg(not(unix))]
        {
            let _ = config;
            Ok((None, None))
        }
    }

    /// Open and unlock the device vault for a launch that hands credential
    /// material to a locally launched agent (or to the session's connector
    /// egress broker), gated on the native root of trust. `explicit` is a
    /// passphrase already in hand.
    pub(super) fn open_launch_vault(
        &self,
        explicit: Option<String>,
    ) -> anyhow::Result<(
        ah_vault::Vault,
        crate::credentials::vault_unlock::UnlockedHow,
    )> {
        open_launch_vault_with(
            &self.load_credentials_config()?,
            explicit,
            crate::credentials::vault_unlock::PromptPolicy::Always,
        )
    }
}

/// Whether no untrusted configuration layer sets the Extensions of `role`: its
/// `[roles.<role>]` table, or the `[[review_agents]]` list when `review_agents`
/// has an entry of that name. The trust is that of the Extension policy floor
/// (`ah_extensions::floor`).
fn role_is_set_by_trusted_layers(
    provenance: &config_core::provenance::Provenance,
    role: &str,
    review_agents: &[crate::role_extensions::ReviewAgent],
) -> bool {
    let table = format!("roles.{role}.");
    let is_review_agent = review_agents.iter().any(|agent| agent.name == role);
    provenance
        .winner
        .iter()
        .filter(|(key, _)| {
            key.starts_with(&table) || (is_review_agent && key.as_str() == "review_agents")
        })
        .all(|(_, scope)| provenance.trust_tier(*scope).is_trusted_for_extras_floor())
}

/// The folders of `role`'s Extensions that a sandbox may show. A privileged
/// Extension counts when the session runs it too (`task_session`), when the
/// launch's own `--role-with` names it for the role (`role_with`), or when the
/// role is `trusted` ([`role_is_set_by_trusted_layers`]).
fn role_extension_dirs(
    role: &str,
    extensions: &[crate::agent::extensions_launch::ResolvedExtension],
    task_session: &[String],
    role_with: &[String],
    trusted: bool,
) -> Vec<PathBuf> {
    use ah_extensions::floor::ref_identity;

    let chosen: Vec<String> = task_session
        .iter()
        .map(|reference| ref_identity(reference))
        .chain(
            role_with
                .iter()
                .filter_map(|selection| ah_extensions::role::parse_role_with(selection).ok())
                .filter(|(named, _)| named == role)
                .map(|(_, reference)| ref_identity(&reference)),
        )
        .collect();
    let mut dirs = Vec::new();
    for item in extensions {
        if trusted || !item.extra.is_privileged() || chosen.contains(&ref_identity(&item.reference))
        {
            dirs.push(item.dir.clone());
        } else {
            tracing::warn!(
                target: "ah::agent::extensions",
                role = %role,
                extra = %item.reference,
                "The folder of a privileged Extension that only an untrusted configuration layer \
                 adds to a role is not shown in the sandbox"
            );
        }
    }
    dirs
}

#[cfg(test)]
mod role_extension_dirs_tests {
    use super::*;
    use crate::agent::extensions_launch::ResolvedExtension;
    use crate::role_extensions::ReviewAgent;
    use config_core::provenance::{Provenance, Scope};

    fn extension(name: &str, part: &str) -> ResolvedExtension {
        let manifest =
            format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"a test\"\n{part}");
        ResolvedExtension {
            reference: name.to_string(),
            extra: ah_extensions::Extension::from_str(&manifest).expect("manifest"),
            dir: PathBuf::from("/store").join(name),
        }
    }

    fn with_a_server(name: &str) -> ResolvedExtension {
        let part = "[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"/bin/true\"\n";
        extension(name, part)
    }

    fn set_by(key: &str, scope: Scope) -> Provenance {
        let mut provenance = Provenance::default();
        provenance.winner.insert(key.to_string(), scope);
        provenance
    }

    #[test]
    fn a_role_of_a_repositorys_file_shows_no_privileged_extension_of_its_own() {
        let skill = extension("skill", "[[skills]]\npath = \"skills/skill.md\"\n");
        let set = [with_a_server("own"), with_a_server("sessions"), skill];
        let dirs = role_extension_dirs("planning", &set, &["sessions@1.0.0".into()], &[], false);
        assert_eq!(
            dirs,
            [
                PathBuf::from("/store/sessions"),
                PathBuf::from("/store/skill")
            ],
            "a role set by a repository shows what the session runs and what is not privileged"
        );
    }

    #[test]
    fn a_role_of_a_trusted_layer_shows_its_extensions() {
        let dirs = role_extension_dirs("planning", &[with_a_server("own")], &[], &[], true);
        assert_eq!(dirs, [PathBuf::from("/store/own")]);
    }

    #[test]
    fn the_launchs_own_selection_counts_for_its_role_only() {
        let role_with = ["planning:own".to_string()];
        let dirs =
            |role| role_extension_dirs(role, &[with_a_server("own")], &[], &role_with, false);
        assert_eq!(dirs("planning"), [PathBuf::from("/store/own")]);
        assert!(
            dirs("reviewer").is_empty(),
            "a selection for one role must not count for another"
        );
    }

    #[test]
    fn a_role_is_as_trusted_as_the_layers_that_set_it() {
        let trusted =
            |provenance: &Provenance, role: &str, review_agents: &[ReviewAgent]| -> bool {
                role_is_set_by_trusted_layers(provenance, role, review_agents)
            };
        let repository = set_by("roles.planning.extensions", Scope::Repo);
        assert!(
            !trusted(&repository, "planning", &[]),
            "a role that a repository sets must not be trusted"
        );
        assert!(trusted(&repository, "reviewer", &[]));
        let user = set_by("roles.planning.extensions", Scope::User);
        assert!(trusted(&user, "planning", &[]));

        let reviewers = set_by("review_agents", Scope::Repo);
        let migrations = ReviewAgent {
            name: "migrations".into(),
            ..ReviewAgent::default()
        };
        assert!(
            !trusted(&reviewers, "migrations", std::slice::from_ref(&migrations)),
            "a review agent that a repository sets must not be trusted"
        );
        assert!(trusted(&reviewers, "planning", &[migrations]));
    }
}
