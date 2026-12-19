// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The body of a launch: [`AgentStartArgs::run_launch`], which
//! [`AgentStartArgs::run`] calls with the settlement of the session it
//! registers.
//!
//! Moved out of `start.rs` unchanged to keep it within the repository's
//! file-size limit.

use super::*;

impl AgentStartArgs {
    /// [`Self::run`], which hands it the settlement of a session this launch
    /// registers ([`Self::run_agent_in_registered_session`]).
    pub(super) async fn run_launch(
        mut self,
        settlement: crate::agent::connector_session::RunSettlement,
    ) -> anyhow::Result<()> {
        // The token the recorder of this launch handed it for the launch
        // prompt (`specs/Configuration.md` § "The launch prompt of an
        // `assembly` launch"), taken out of this process's environment as it
        // is read, not only by the scrub further down (`INTERNAL_ENV_VARS`):
        // the agent's `--version` probes, and anything else this launch
        // starts before the scrub, must not inherit it either.
        let launch_prompt_token = std::env::var(ah_recorder::ipc::LAUNCH_PROMPT_TOKEN_ENV)
            .ok()
            .filter(|token| !token.is_empty());
        std::env::remove_var(ah_recorder::ipc::LAUNCH_PROMPT_TOKEN_ENV);
        if self.print_launch_secret_needs {
            let needs = self.launch_secret_needs()?;
            // The command's answer, on stdout (a server reads it); written through
            // `Write` so that a closed stdout is an error, not a panic
            // (specs/Logging-Guidelines.md).
            use std::io::Write as _;
            writeln!(
                std::io::stdout().lock(),
                "{}",
                serde_json::to_string(&needs)?
            )
            .context("writing the launch's secret needs to stdout")?;
            return Ok(());
        }
        // The sandbox spec, reduced once before any side effect (or taken
        // from the parent's `--resolved-sandbox-spec`): every sandbox decision
        // below reads it, never the flags (`specs/Sandboxing/Sandbox-Spec.md`
        // § Reduction at the edge). A direct launcher resolved it already,
        // with its implied selections.
        // It is lowered (and a field no launch path enforces refused) after
        // the policy floor and the argument validation, which report first.
        if self.resolved_sandbox.is_none() {
            let resolved = self.resolve_sandbox_spec(&[])?;
            self.adopt_sandbox(resolved)?;
        }
        if self.sandbox_selection.print_sandbox_spec {
            let spec = &self.resolved_sandbox.as_ref().expect("resolved above").spec;
            return crate::sandbox_selection::print_spec(spec);
        }
        // `--account` as `ah accounts list` prints it (`<agent>:<name>`) or
        // bare: reduced to the bare name every reader below takes, or refused
        // with the reason, before any side effect (a remote proxy would
        // otherwise refuse the label after a round trip). The label's agent
        // is kept beside it: it narrows the local lookup to that agent's
        // account (`select_launch_account`), and a remote proxy launch, whose
        // host resolves the name for the launched agent, refuses a label of
        // an account that cannot serve it. It never rewrites `--agent`: the
        // launch's agent follows the resolved account exactly as it does for
        // a bare name (`effective_agent_for_account` below). The ACP client's
        // bridged agent, when known, must be served by the label's account.
        manager_feed_launch_check(
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.manager_feed.as_ref(),
            self.direct_remote_base_url().is_some(),
            self.skips_host_workspace_prep_for_remote_sandbox(),
        )?;
        manager_feed_fork_check(self.manager_feed.as_ref(), &self.passthrough_args)?;
        acp_stdio_launch_check(
            self.acp_stdio,
            self.manager_feed.as_ref().is_some_and(|spec| {
                spec.role == ah_domain_types::manager_feed::ManagerFeedRole::Host
            }),
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.prompt.is_some(),
            self.model.is_some(),
            self.direct_remote_base_url().is_some(),
            self.skips_host_workspace_prep_for_remote_sandbox(),
        )?;
        prefix_normalization_launch_check(
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.prefix_normalization.as_ref(),
            self.direct_remote_base_url().is_some(),
            self.skips_host_workspace_prep_for_remote_sandbox(),
        )?;
        self.bind_explicit_account()?;
        // FC10: what a re-made launch needs if the agent meets a usage limit at
        // start (`crate::agent::limit_rollover`): the moves made so far, and
        // the environment before the scrub below and anything the launch sets
        // on itself.
        self.launch_affinity.limit_rollover_attempt =
            crate::agent::limit_rollover::take_rollover_attempt();
        self.launch_affinity.launch_env = crate::agent::limit_rollover::launch_environment();
        // Capture once: the workload environment deliberately loses AH_HOME and
        // AH_DAEMON_DB_PATH before sandbox construction and lifecycle callbacks.
        let report_store = crate::session_report::launch_reports_dir();
        // RAR4: the daemon session registry this launch reads its account
        // affinity and the live per-account load from.
        let daemon_db_path =
            crate::agent::session_affinity::LaunchAccountAffinity::daemon_db_path();
        let mut launch_preparation = crate::session_settle::LaunchPreparation::new(
            report_store.clone(),
            self.session_id.clone(),
        )
        .raising_at_handoff(settlement.agent_started_flag());
        // TPWI M17: the third-party-grant policy floor is resolved BEFORE any
        // side effect — including the remote dispatch immediately below, which
        // sends the task to a server. See `enforce_third_party_policy_floor`.
        self.enforce_third_party_policy_floor()?;

        // Remote Mode M1 (`specs/Remote-Mode.md` §4): a Direct API base URL makes
        // `ah agent start` a thin REST client. Dispatch the task to that remote
        // server and return BEFORE any local side effect — no cgroup delegation,
        // no credential/workspace preparation, no local/VM executor, and no
        // auto-daemonization. This must be the first thing `run()` does so the
        // bypass is structural: nothing below can spawn or consult a daemon.
        // The `--attach` / `--split` rules are checked first, so a refused
        // combination never creates a session on the server.
        let direct_remote = self.direct_remote_base_url();
        Self::validate_attach_flags(self.attach, self.attach_split, direct_remote.is_some())?;
        if let Some(base_url) = direct_remote {
            launch_preparation.handoff();
            let response = self.dispatch_direct_remote(&base_url).await?;
            self.print_direct_remote_response(&base_url, &response)?;
            if self.attach {
                return self.attach_to_created_session(&base_url, &response);
            }
            return Ok(());
        }

        // Enabled-Practices EP1: an Extension enablement that fails the final
        // resolution step (two providers of an exclusive slot, a missing
        // contract option, `depends_on`, `conflicts`) is a configuration error
        // reported before any session side effect. See
        // `enforce_extension_enablement_gate`.
        self.enforce_extension_enablement_gate()?;
        // Department SaaS Connectors M7f (decision E): a remote executor
        // cannot apply connector shield patterns, so such a launch is refused
        // here, before the executor is booted or anything is delivered; so is
        // a third-party session's credentialed connector (decision F3). See
        // `refuse_remote_executor_shield_patterns`.
        self.refuse_remote_executor_shield_patterns()?;
        // M8 E2b: a launch under a grant needs its token.
        self.refuse_unregistrable_third_party_launch()?;

        // Validate before acquiring an external execution boundary, but enter
        // the delegated scope before credentials, workspace preparation, or
        // recorder-environment scrubbing can create state that a re-exec would
        // lose or duplicate. The inner invocation consumes the private scope
        // marker here and carries this root through to sandbox construction.
        self.validate_args()?;

        self.lower_sandbox()?;

        // The session record stores the spec this session runs under and its
        // digest (`Sandbox-Spec.md` § Crossing process boundaries), so audit
        // and `ah session show` report what it actually ran under.
        if let (Some(session_id), Some(resolved)) = (&self.session_id, &self.resolved_sandbox) {
            if let Some(runs) = crate::run_sessions::RunSessions::open(session_id).await {
                runs.record_sandbox_spec(&resolved.spec).await;
            }
        }

        // `--branch <id>`: run **in** a branch `ah branch create` already made,
        // rather than provisioning a workspace of this launch's own. Resolved
        // here — after validation, before the cgroup scope, credentials or
        // workspace preparation — because everything below reads the branch
        // context out of the environment, and `--cwd` has to be the branch
        // before the workspace preparation decides whether it is already
        // isolated.
        //
        // The working directory is where the branch is *visible*: for a
        // `cow-overlay` clone that is the repository's own path, which this
        // launch reaches by re-running itself inside the branch's
        // path-preserving view (`settle_launch_workspace`, below).
        // A re-run inside a branch view dies with the launcher that started
        // it, including across the agent's `exec` (see
        // `ah_agents::launcher_lifecycle`).
        ah_agents::launcher_lifecycle::adopt_from_env();

        // A relative `--cwd` names a directory relative to where this launch
        // started. Resolve it once, here: everything below compares it with
        // absolute branch paths, and a launch re-run inside a branch view
        // starts somewhere else (see `rerun_arguments`).
        if let Some(cwd) = self.cwd.take() {
            self.cwd = Some(
                std::path::absolute(&cwd)
                    .with_context(|| format!("cannot resolve --cwd {}", cwd.display()))?,
            );
        }

        let attached_branch = match self.branch.clone() {
            Some(branch) => {
                let attached = crate::rest_branch_cmd::attach_to_branch(&branch).await?;
                self.cwd = Some(attached.working_directory.clone());
                Some(attached)
            }
            None => None,
        };

        #[cfg(target_os = "linux")]
        let delegated_cgroup_root = if self.sandboxed_locally() {
            Some(self.acquire_delegated_cgroup_root().await?)
        } else {
            None
        };
        // SDS7 review: the directory of the daemon this launch belongs to,
        // resolved as the daemon resolves its database. It must be resolved
        // now: `scrub_internal_env_vars` removes `AH_HOME` and
        // `AH_DAEMON_DB_PATH` from this process before the sandbox is built,
        // after which the sandbox could no longer tell which daemon's state
        // to hide and whose step-up factor file to protect.
        #[cfg(target_os = "linux")]
        let agent_harbor_daemon_dir = ah_server::recorder::default_daemon_db_path()
            .parent()
            .filter(|dir| dir.is_absolute())
            .map(Path::to_path_buf);

        // Where this launch runs. Settled here — after the delegated scope, so
        // a scope relaunch cannot prepare a second workspace, and before
        // credentials, Extensions or a desktop session, so a re-run inside a
        // branch view does not duplicate any of them. This either returns the
        // workspace this process prepared and owns, or (for a clone, which is
        // presented at the repository path) re-runs the launch inside the view
        // and exits with its status.
        #[cfg(target_os = "linux")]
        let delegated_scope = delegated_cgroup_root.as_deref();
        #[cfg(not(target_os = "linux"))]
        let delegated_scope: Option<&Path> = None;
        let (prepared_workspace, handed_over_workspace) =
            self.settle_launch_workspace(attached_branch, delegated_scope).await?;
        // A Git worktree this launch prepared is removed when the session
        // ends (specs/FS-Snapshots/Git-Based-Snapshots.md § "Cleanup"). Every
        // path below that runs the agent removes it itself; this guard
        // removes it when `run` returns before that, on an error between the
        // preparation and the agent's exit, and registers it for the stop
        // path, which ends the process without returning here
        // (`crate::agent::launch_wait::LAUNCH_WORKTREE`). Nothing else would: unlike
        // a ZFS clone, a Git worktree has no owner-liveness reaper.
        let _git_worktree_guard = GitWorktreeRemovedOnReturn::new(prepared_workspace.as_ref());
        // M8 E2b: before any process of the session.
        self.register_session_connector_record().await?;
        hold_before_spawn_for_tests().await;

        // Invariant: an isolated working-copy request must never silently run in
        // place in the operator's source tree. If no isolated (or handed-over)
        // workspace was prepared and this launch is not one of the legitimate
        // run-here cases, refuse rather than execute the agent against the
        // canonical checkout. See `isolated_launch_lacks_its_workspace`.
        {
            let effective_cwd = match &self.cwd {
                Some(cwd) => cwd.clone(),
                None => std::env::current_dir().context("Failed to get current directory")?,
            };
            let cwd_in_entered_branch =
                crate::branch_context::inherited_branch_view().is_some_and(|view| {
                    path_is_inside_entered_branch(&effective_cwd, view.visible_path())
                });
            if isolated_launch_lacks_its_workspace(
                prepared_workspace.is_some(),
                handed_over_workspace.is_some(),
                self.working_copy,
                self.skips_host_workspace_prep_for_remote_sandbox(),
                is_already_isolated_workspace(&effective_cwd),
                cwd_in_entered_branch,
            ) {
                anyhow::bail!(
                    "refusing to run an isolated working copy (--working-copy {}) in place at \
                     {}: no isolated workspace was prepared and this path is not an Agent Harbor \
                     isolated view, so the agent would run in the source tree. Fix the snapshot \
                     provider so a branch can be created (see `ah branch create`), or pass \
                     --working-copy in-place to run here deliberately.",
                    self.working_copy.as_str(),
                    effective_cwd.display(),
                );
            }
        }

        // Remote LLM proxy (milestone M5), decided before any account is
        // resolved, a continuation's re-binding below included: in remote
        // mode the account is one of the proxy host's (decision Q2), named by
        // `--account` or selected there (decisions Q33-Q34,
        // `specs/Remote-LLM-Proxy-Account-Selection.md`). The device's own
        // registry is not consulted, and nothing of it is projected into the
        // session home (decision Q12). Every remote-mode step lives in
        // `crate::agent::remote_llm_proxy`.
        //
        // Decision Q31: an agent listed in `llm-proxy.direct-agents`, and with
        // `llm-proxy.unserved-agents = "direct"` an agent the proxy serves no
        // account of, launch directly instead; both print a line saying so.
        //
        // Decision Q96: the ACP client is served as the agent its
        // `--acp-agent-cmd` bridges to; that agent's capture session and
        // account are the launch's.
        let remote_launch = crate::agent::remote_llm_proxy::resolve_for_launch(
            self.cwd.as_deref(),
            self.llm_api_proxy_url.as_deref(),
            self.agent,
            self.acp_agent_cmd.as_deref(),
            self.guest_network().as_ref(),
            true,
        )?;

        // SDS7: the launch's data-source grant (the daemon's
        // `AH_DATA_SOURCE_GRANT` and `--data-source`) and what it makes of the
        // configured directory sources: the ungranted ones are hidden, the
        // granted ones exposed, and the launch refused where the sandbox
        // cannot do either (`specs/Sensitive-Data-Sources.md` § "Directory
        // sources"). Resolved before the environment scrub removes the grant.
        {
            use crate::agent::data_source_grant as grant;
            let granted = grant::launch_grant(
                &self.data_sources,
                std::env::var(grant::DATA_SOURCE_GRANT_ENV).ok().as_deref(),
            )?;
            self.directory_exposure = grant::directory_exposure(
                &crate::data_access_cmd::configured_data_access_policy(),
                &granted,
                &self.data_sources_write,
            )?;
            grant::require_path_hiding_sandbox(&self.directory_exposure, self.sandbox_kind())?;
        }

        // The launch's account (remote or local), selected and recorded on the
        // session before anything of the agent is prepared. The same selection
        // serves every mode that starts an agent process
        // (`specs/ACP.md` § "Credentials"; `crate::agent::launch_credentials`).
        let LaunchAccountSelection {
            launch_affinity,
            session_record,
            repo_llm_policy,
            resolved_credentials,
        } = self.select_launch_account(remote_launch, daemon_db_path).await?;

        // Determine effective agent: account's agent type takes precedence if specified.
        // The ACP client stays the ACP client: its account is its bridged
        // agent's (`Self::credential_agent`), and the bridged agent is what
        // it runs.
        let agent_software = if self.agent == AgentSoftware::Acp {
            AgentSoftware::Acp
        } else {
            effective_agent_for_account(self.agent, &resolved_credentials)
        };

        tracing::info!(
            agent = ?agent_software,
            task_manager_socket = ?self.task_manager_socket,
            resolved_credentials = ?matches!(resolved_credentials, ResolvedCredentials::Account(_)),
            "AgentStartArgs::run() called"
        );

        // Desktop session lifecycle — must be created before agent starts
        // and kept alive until agent exits. When this goes out of scope,
        // Drop shuts down sway and cleans up.
        #[cfg(target_os = "linux")]
        let mut _desktop_lifecycle = if self.with_desktop.is_some() {
            let session_name = self.with_desktop.as_deref().filter(|s| *s != "auto");
            let lifecycle =
                crate::use_cmd::desktop::lifecycle::DesktopSessionLifecycle::new_agent_owned(
                    session_name,
                )?;
            tracing::info!(
                session_id = %lifecycle.session_id(),
                "Desktop session ready for agent"
            );
            Some(lifecycle)
        } else {
            None
        };
        // The variables the agent must not inherit from this process
        // (GuiAssert's `Session.envUnset`, specs/Computer-Use/GuiAssert-Substrate.md
        // § "Sessions"; empty on the native substrate and without a desktop).
        // Removed from the prepared agent command on both Linux launch paths
        // that keep the lifecycle alive: the namespace sandbox and spawn+wait.
        #[cfg(target_os = "linux")]
        let desktop_env_unset: Vec<String> = _desktop_lifecycle
            .as_ref()
            .map(crate::use_cmd::desktop::lifecycle::DesktopSessionLifecycle::env_unset)
            .unwrap_or_default();

        #[cfg(not(target_os = "linux"))]
        if self.with_desktop.is_some() {
            anyhow::bail!(
                "--with-desktop is only supported on Linux. \
                 Desktop automation requires a Wayland compositor (sway)."
            );
        }

        // Detect whether the task-manager-socket was inherited via env var
        // (set by the outer `ah agent record` process).  When it was, we
        // skip the direct-connection path because the recorder already has
        // a connection and the ACP-client forwarder will create another.
        let socket_from_recorder_env = self.task_manager_socket.is_some()
            && std::env::var_os("AH_TASK_MANAGER_SOCKET").is_some();

        // Get the agent executor from the abstraction layer
        let Some(agent) = local_agent_executor(agent_software) else {
            anyhow::bail!(
                "Cloud agent {} should be launched via ACP protocol with TypeScript adapters. \
                 Use 'ah task --agent {}' instead of 'ah agent start'.",
                agent_software.display_name(),
                agent_software.cli_arg()
            );
        };
        // What this launch runs, for the runner that started it, so its daemon
        // can tell when a newer executable is installed
        // (`specs/Live-Upgrades.md` § Detecting a pending upgrade). Only when
        // the runner named a file for it and this is its own child, and only
        // for an agent on this host: a devcontainer or VM runs its own
        // executable, which this host's resolution does not see. The version
        // is the session's own.
        if matches!(
            self.execution_target(),
            ExecutionTarget::Host | ExecutionTarget::LocalSandbox
        ) {
            ah_agents::agent_record::record_this_launch(agent_software, None);
        } else {
            // Nothing to record, but the claim is this launch's: no launch
            // under it may take the session's file.
            ah_agents::agent_record::decline_this_launch();
        }

        // Check if this ACP launch explicitly requested direct local socket
        // forwarding. Recorded sessions usually inherit AH_TASK_MANAGER_SOCKET
        // from the outer recorder; those should keep the daemon-mediated event
        // path unless a harness opts into direct forwarding.
        //
        // Remote LLM proxy (decision Q96): that path runs the bridged agent in
        // this process, outside the device relay, so a remote-mode launch takes
        // the standard path instead, whose `ah tui acp-client` runs under the
        // relay and carries the same direct route itself
        // (`ah_agents::acp::AcpAgent::prepare_launch`).
        // Never for `--acp-stdio`: in-process forwarding drives the agent
        // itself, and the caller must be handed its stdio.
        let is_acp_with_socket = should_use_acp_socket_forwarding(
            agent_software,
            self.task_manager_socket.is_some(),
            self.sandboxed(),
        ) && self.remote_llm_proxy.is_none()
            && !self.acp_stdio;

        let phase_clock = std::time::Instant::now();
        tracing::info!(
            target: "ah::agent::phases",
            phase = "start",
            elapsed_ms = 0u64,
            "Agent run starting"
        );

        // The workspace was settled at the top of `run`
        // (`settle_launch_workspace`); this phase marker keeps its place in the
        // timeline.
        tracing::info!(
            target: "ah::agent::phases",
            phase = "workspace_ready",
            elapsed_ms = phase_clock.elapsed().as_millis() as u64,
            provider = ?prepared_workspace.as_ref().map(|w| format!("{:?}", w.provider)),
            "Agent workspace prepared"
        );

        // When using agentharborfs-interpose workspace, inject the interpose shim so
        // the agent's file I/O goes through the AgentHarborFS overlay.
        if let Some(ref workspace) = prepared_workspace {
            if workspace.provider == ah_fs_snapshots::SnapshotProviderKind::AgentHarborFs
                && matches!(
                    self.fs_snapshots,
                    crate::tui::FsSnapshotsType::AgentHarborFsInterpose
                        | crate::tui::FsSnapshotsType::AgentHarborFs
                )
            {
                if let Some(shim_path) = crate::sandbox::find_agentharborfs_interpose_shim() {
                    let preload_var = if cfg!(target_os = "macos") {
                        "DYLD_INSERT_LIBRARIES"
                    } else {
                        "LD_PRELOAD"
                    };

                    // SBI-M4b sibling — AgentHarborFS static-binary LEAK guard. The
                    // agentharborfs-interpose shim rides LD_PRELOAD, which is a NO-OP on
                    // an LD_PRELOAD-immune (static / static-pie / Go, no PT_INTERP)
                    // agent such as grok — so injecting it here would silently let
                    // the agent's file writes LEAK to the host FS while the harness
                    // believes the overlay is active. Mirror the SBI-M4b gate: when
                    // the resolved agent binary is immune, DO NOT inject the no-op
                    // preload and either (hybrid) hand the AgentHarborFS socket to the
                    // in-tracee H5 file interpose, or fail loud (never leak).
                    // Dynamic agents fall straight through — byte-identical.
                    // @spec specs/Static-Binary-Command-Interception.md (SBI-M4b sibling)
                    #[cfg(unix)]
                    let static_immune =
                        ah_core::agent_binary::AgentBinary::from_agent_type(&agent_software)
                            .map(|b| {
                                ah_static_inject::is_ld_preload_immune_resolving_wrappers(&b.path)
                            })
                            .unwrap_or(false);
                    #[cfg(not(unix))]
                    let static_immune = false;

                    if static_immune {
                        // The interpose socket the shim would have used; hand it to
                        // the in-tracee H5 file policy under hybrid, else fail loud.
                        let interpose_socket = std::env::var("AGENTHARBORFS_INTERPOSE_SOCKET")
                            .ok()
                            .filter(|v| !v.is_empty());
                        let method = std::env::var("AH_STATIC_SYSCALL_INTERCEPTION_METHOD")
                            .ok()
                            .or_else(|| std::env::var("AH_STATIC_INTERCEPT").ok());
                        if method.as_deref() == Some("hybrid") {
                            if let Some(sock) = interpose_socket {
                                let prefix =
                                    std::env::var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT")
                                        .ok()
                                        .filter(|v| !v.is_empty())
                                        .unwrap_or_else(|| "/".to_string());
                                std::env::set_var("AH_H5_FS_INTERPOSE_SOCKET", &sock);
                                std::env::set_var("AH_H5_FS_INTERPOSE_PREFIX", &prefix);
                                tracing::info!(
                                    target: "ah::agent::agentharborfs",
                                    socket = %sock,
                                    prefix = %prefix,
                                    "AgentHarborFS interpose: static agent — routing file mutations \
                                     to the in-tracee H5 policy (hybrid) instead of the no-op \
                                     LD_PRELOAD shim"
                                );
                            } else {
                                tracing::warn!(
                                    target: "ah::agent::agentharborfs",
                                    "AgentHarborFS interpose requested for a static agent under hybrid, \
                                     but AGENTHARBORFS_INTERPOSE_SOCKET is unset — no endpoint to \
                                     forward to; skipping the no-op preload"
                                );
                            }
                        } else {
                            anyhow::bail!(
                                "AgentHarborFS file-interposition (--fs-snapshots agentharborfs-interpose) was \
                                 requested for a static / LD_PRELOAD-immune agent ({agent_software:?}), \
                                 but the agentharborfs-interpose shim rides LD_PRELOAD and cannot load into \
                                 it — the agent's file writes would LEAK to the host FS. Re-run with \
                                 `--static-syscall-interception-method hybrid` so the in-tracee H5 \
                                 file policy forwards the agent's file mutations to the AgentHarborFS \
                                 overlay endpoint."
                            );
                        }
                    } else {
                        std::env::set_var(preload_var, prepend_path_var(preload_var, &shim_path));
                        tracing::info!(
                            target: "ah::agent::agentharborfs",
                            shim = %shim_path.display(),
                            "Injecting AgentHarborFS interpose shim via {preload_var}"
                        );
                    }
                } else {
                    tracing::warn!(
                        "AgentHarborFS interpose shim not found; file I/O interposition disabled. \
                         Build with: cargo build -p agentharborfs-interpose-shim"
                    );
                }
            }
        }

        // Agent child processes and their scripts must be able to invoke
        // `ah` subcommands. When PATH already reaches this build through a
        // link (the Home Manager profile), the agent keeps that route and
        // loses the store directories that pin this build (the Nix wrapper
        // prepends its own): after the host upgrades, the link reaches the
        // host's current `ah` (issue
        // 2026-11-02-an-agent-session-keeps-calling-the-ah-it-was-launched-with-after-the-host-upgrades).
        // Otherwise the directory of the running `ah` is prepended, as before.
        if let Ok(exe) = std::env::current_exe() {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let identity = crate::daemon::identity_executable().ok();
            match path_reaching_ah_through_a_link(&path, &exe, identity.as_deref()) {
                Some(unpinned) => std::env::set_var("PATH", unpinned),
                None => {
                    if let Some(exe_dir) = exe.parent() {
                        std::env::set_var("PATH", prepend_path_var("PATH", exe_dir));
                    }
                }
            }
        }

        // Build the selected-account projection before proxy preparation so a
        // selected Claude account can refresh before the proxy captures provider
        // credentials. This is required for local and remote proxy launches.
        //
        // Remote LLM proxy (milestone M5): decided before account resolution
        // above, so `resolved_credentials` is the environment fallback and no
        // device-side provider credential is projected into the session home
        // (the proxy injects the credential, decision Q12).
        let (mut config, projected_account) = self
            .build_agent_config_projecting(agent_software, &resolved_credentials)
            .await?;
        // The ACP client's bridged adapter reads no projected credential
        // file: it gets the selected account as an ACP server's adapter does
        // (`specs/ACP.md` § "Credentials").
        if agent_software == AgentSoftware::Acp && projected_account.is_some() {
            config = self.hand_selected_account_to_bridged_adapter(config).await?;
        }
        // Account Limits Dashboard AL2b: what the capture wrapper's limit
        // recorder is handed. Resolved here, once the projection shows which
        // stored account the agent's traffic carries, and before the
        // environment scrub below hides the daemon database's coordinates.
        self.launch_affinity.account_limits_recording = self
            .account_limits_recording_for_launch(agent_software, projected_account.as_deref())
            .await;
        if self.remote_llm_proxy.is_some() {
            config = crate::agent::remote_llm_proxy::launch_config(config);
        }

        // The session's notification readers are bound to it here, while
        // `AH_HOME` and `AH_DAEMON_DB_PATH` still name its database: the scrub
        // below removes them from the agent, so a reader that looked for them
        // would find nothing on most launch paths.
        // Department SaaS Connectors § "Every connector call has a session":
        // a launch with a connector and no session id runs its agent in a
        // session the daemon registers for it, and a session this launch's
        // launcher registered is matched to the catalog workspace that
        // enrolled the checkout. Done here, before the session's notification
        // readers are bound to it below, so they bind to that session.
        // `Self::run` settles it from the launch's result.
        if let Some(registered) = self.register_connector_session(agent_software, &config).await? {
            settlement.hold(self.run_agent_in_registered_session(registered, &mut config));
        }
        let session_binding = self.bind_launch_session(
            &config,
            crate::agent::monitor::session_database_path(),
            &crate::agent::monitor::authenticated_org(),
        );
        // After the session id is adopted, before the arguments are read below.
        config = self.recover_lost_execution(agent_software, config)?;

        // Agent notification channel M4 (`native-hook`): for an agent with a
        // hook contract, ask its adapter to install the notification hook.
        // The adapter installs it only for an agent version the contract was
        // verified against, so the version is detected here and handed over.
        //
        // The hook's drain advances a cursor in the daemon database, a write a
        // sandbox may deny the agent (the static Linux posture always does).
        // So a launch that builds a local sandbox — Linux's, or macOS's
        // Seatbelt profile, which hides the daemon database (§5.2) — and
        // spawns and waits on the agent, which keeps this process alive for
        // the whole session, serves a drain endpoint scoped to exactly this
        // session from outside the sandbox and binds the hook to it
        // (`crate::notification_drain`). It is bound here, before the hook is
        // installed, because its path is part of the install-time binding; the
        // sandbox arm below carries its directory in (Linux) or admits a
        // connect to exactly its socket (macOS), and it is dropped — the
        // socket and its directory removed — when the agent ends. Every other
        // arm `exec`s or does not sandbox, so its hook keeps the database
        // route the agent's own privileges allow.
        //
        // An enclosing launcher may already host one: `ah sandbox` binds a
        // drain endpoint outside the sandbox it builds (the static posture's
        // only launcher), and this process — inside that sandbox — could not
        // serve the drain itself, because its own write is denied too. So an
        // endpoint handed down for exactly this session is reused, and wins
        // over binding one here (`crate::notification_drain`, "Hosted by the
        // launcher that builds the sandbox"). Read before the scrub below
        // removes the hand-off names from the agent.
        let inherited_drain_socket = session_binding.as_ref().and_then(|binding| {
            crate::notification_drain::inherited_endpoint(binding.session_id(), |name| {
                std::env::var(name).ok()
            })
        });
        // The same for the Active Proxy note's `proxy-inject` endpoint (M5):
        // an enclosing `ah sandbox` hosts one beside the hook's, for the
        // transparent-capture proxy that runs in the sandbox with the agent.
        let inherited_proxy_drain_socket = session_binding.as_ref().and_then(|binding| {
            crate::notification_drain::inherited_endpoint_for(
                crate::notification_drain::DrainReader::ProxyInject,
                binding.session_id(),
                |name| std::env::var(name).ok(),
            )
        });
        // And the session's own monitor's endpoint (M5), which an enclosing
        // `ah sandbox` hosts beside them for a monitor in its sandbox.
        let inherited_monitor_socket = session_binding.as_ref().and_then(|binding| {
            crate::notification_drain::inherited_endpoint_for(
                crate::notification_drain::DrainReader::Monitor,
                binding.session_id(),
                |name| std::env::var(name).ok(),
            )
        });
        let session_binding = match inherited_drain_socket.as_deref() {
            Some(socket) => reuse_inherited_drain_endpoint(session_binding, socket),
            None => session_binding,
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let (session_binding, notification_drain_endpoint) = if inherited_drain_socket.is_none()
            && self.sandboxed_locally()
            && matches!(agent_software, AgentSoftware::Codex | AgentSoftware::Gemini)
        {
            bind_notification_drain_endpoint(session_binding)
        } else {
            (session_binding, None)
        };
        if let Some(hook) = notification_hook_launch(
            agent_software,
            agent.as_ref(),
            std::env::current_exe().ok(),
            session_binding.clone(),
        )
        .await
        {
            config = config.notification_hook(hook);
        }

        // Agent notification channel M9 (`native-stream`): for an agent whose
        // background stream-watching tool is verified, the LLM API proxy the
        // session passes starts `ah agent notifications` under that tool on the
        // first request. Resolved here, while the binding is at hand; handed
        // to the proxy below (managed proxy) or by the capture wrapper.
        //
        // The agent is launched for it too: the adapter starts the conversation
        // under the id the spec pinned and allows the bootstrapped command,
        // alone or with further arguments such as the re-arm's `--since`
        // (`AgentLaunchConfig::monitor_bootstrap`). A remote-mode
        // launch (decided above) has no local MITM to start it.
        let proxied = self.launch_is_proxied(agent_software);
        // A one-shot launch (`claude -p`, `codex exec`, `--non-interactive`,
        // ...) takes one turn and exits, and its output is its caller's
        // result. Nothing may give it another turn or add Agent Harbor text to
        // its answer (`specs/CLI/direct-launchers.md` § "One-shot launches
        // end after the answer"): the monitor bootstrap leaves a watch running
        // whose expiry and events Claude Code's print mode answers with more
        // turns (the second fleet matrix measured 77 s of them after "hi"), the
        // proxy note appends to the answer, and TUI injection types a new
        // turn. Only the notification hook, which adds context to a tool call
        // of the running turn, stays.
        let one_shot = self.launch_is_one_shot(agent_software);
        let turn_delivery = proxied && !one_shot;
        if one_shot && proxied {
            tracing::info!(
                component = "ah-cli",
                operation = "one_shot_delivery",
                agent = agent.name(),
                "a one-shot launch gets no monitor bootstrap, proxy note or TUI injection"
            );
        }
        self.monitor_bootstrap = match monitor_bootstrap_for_launch(
            agent_software,
            agent.as_ref(),
            std::env::current_exe().ok(),
            session_binding.as_ref(),
            turn_delivery,
            config.notification_hook.as_ref().map(|hook| hook.agent_version.clone()),
            launch_own_conversation(agent_software, &config.passthrough_args),
        )
        .await
        {
            Some((mut spec, launch)) => {
                spec.rearm = configured_monitor_rearm_bounds(self.session_repo_root().as_deref())?;
                config = config.monitor_bootstrap(launch);
                Some(spec)
            }
            None => None,
        };
        self.attribute_launch_transcript(agent_software, &config);
        // Agent notification channel M5 (`proxy-inject`): for an agent with
        // neither of the native tiers, the proxy appends the session's queued
        // events to its responses as an Agent Harbor note.
        self.proxy_note = proxy_note_for_launch(
            agent_software,
            agent.as_ref(),
            session_binding.as_ref(),
            turn_delivery,
            config
                .notification_hook
                .as_ref()
                .map(|hook| hook.agent_version.clone())
                .or_else(|| {
                    self.monitor_bootstrap.as_ref().map(|spec| Some(spec.agent_version.clone()))
                }),
        )
        .await;
        // Agent notification channel M6 (`inject-next-turn` /
        // `inject-mid-turn`): for a session whose traffic passes no proxy and
        // that no native tier reaches, the recorder that owns the agent's PTY
        // types queued events into the agent's input at its prompt boundary
        // (Codex: into the running turn, through its steer path). Decided
        // here from the same `proxied` the note's decision used, so the two
        // are never both armed; handed to the recorder below, before the
        // agent starts.
        let mut tui_inject = tui_inject_for_launch(
            agent_software,
            agent.as_ref(),
            session_binding.as_ref(),
            proxied || std::env::var("AH_REQUEST_CAPTURE_ACTIVE").ok().as_deref() == Some("1"),
            !one_shot,
            config.uses_isolated_home(),
            config.notification_hook.as_ref().map(|hook| hook.agent_version.clone()),
        )
        .await;
        self.attach_idle_backstop(
            &mut tui_inject,
            agent.as_ref(),
            !one_shot,
            config.uses_isolated_home(),
        )
        .await?;
        let tui_inject_armed =
            tui_inject.as_ref().is_some_and(|decision| decision.boundary.is_some());
        // The launch prompt typed as a user message of its own
        // (`specs/Configuration.md` § "The launch prompt of an `assembly`
        // launch"): for an interactive launch of an agent with no
        // system-prompt channel, the first turn carries the session preamble
        // alone and the recorder that owns the agent's terminal types the
        // prompt once that turn has ended, exactly as the user would. Only
        // where the recorder can observe that boundary (the agent's verified
        // TUI contract); handed to the recorder below, before the agent
        // starts.
        let recorder_socket = std::env::var_os("AH_RECORDER_IPC_SOCKET")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let mut typed_launch_prompt = None;
        if recorder_socket.is_some() && launch_prompt_token.is_some() {
            if let Some(first_turn) =
                self.first_turn_before_typed_launch_prompt(agent_software, &config, one_shot)?
            {
                let version = match tui_inject.as_ref() {
                    Some(decision) if decision.agent_version.is_some() => {
                        decision.agent_version.clone()
                    }
                    _ => match config.notification_hook.as_ref() {
                        Some(hook) => hook.agent_version.clone(),
                        None => {
                            probe_agent_version(agent.as_ref(), AGENT_VERSION_PROBE_TIMEOUT).await
                        }
                    },
                };
                match launch_prompt_turn_signal(
                    agent_software,
                    version.as_deref(),
                    config.uses_isolated_home(),
                ) {
                    Ok(signal) => typed_launch_prompt = Some((first_turn, signal)),
                    Err(reason) => tracing::info!(
                        component = "ah-cli",
                        operation = "launch_prompt",
                        agent = agent.name(),
                        reported_version = version.as_deref().unwrap_or_default(),
                        %reason,
                        "the recorder cannot tell when the agent's first turn ends, so the \
                         launch prompt stays in that turn, behind the session preamble"
                    ),
                }
            }
        }
        // The hooks that tell the recorder where the agent's turns end, in the
        // agent's own format (Claude Code's come with its snapshot hooks):
        // for TUI injection, and for a launch prompt the recorder types.
        let turn_signal = typed_launch_prompt.as_ref().map(|(_, signal)| *signal).or_else(|| {
            tui_inject
                .as_ref()
                .filter(|_| tui_inject_armed)
                .and_then(|decision| {
                    ah_agents::notification_capability::tui_injection_row(&decision.agent)
                })
                .map(|row| row.hooks)
        });
        if let (Some(ah_agents::notification_capability::TuiTurnSignal::Install(format)), Ok(ah)) =
            (turn_signal, ah_full_path())
        {
            config = config.turn_hooks(ah_agents::notification_capability::TurnHookLaunch::new(
                ah, format,
            ));
        }
        // A transparent-capture proxy inside the local sandbox cannot write
        // the daemon database, so its note claims events through a drain
        // endpoint outside: the one an enclosing `ah sandbox` handed down,
        // else one bound here.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut proxy_note_drain_endpoint = None;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let proxy_runs_in_local_sandbox =
            self.sandboxed_locally() && self.request_capture_should_wrap_agent(agent_software);
        if let Some(spec) = self.proxy_note.as_mut() {
            if let Some(socket) = inherited_proxy_drain_socket.as_ref() {
                tracing::info!(
                    component = "ah-cli",
                    operation = "proxy_note",
                    session_id = %spec.session_id,
                    socket = %socket.display(),
                    "the proxy note claims through the drain endpoint its enclosing launcher hosts"
                );
                spec.endpoint = Some(socket.clone());
            } else {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if proxy_runs_in_local_sandbox {
                    proxy_note_drain_endpoint = bind_proxy_note_drain_endpoint(spec);
                }
            }
        }

        // The session's own `ah agent notifications` runs inside the agent's
        // sandbox, which may deny it the database write, and the note and the
        // monitor bootstrap rely on the rows it writes (presence, and before
        // every write how far it is about to deliver) to never deliver one
        // event twice or start a second monitor. So it records them through a
        // monitor drain endpoint bound outside the sandbox: the one an
        // enclosing `ah sandbox` hands down, else, for this arm's own local
        // sandbox (Linux, or macOS's Seatbelt profile), one bound here. It reaches the monitor through the
        // agent's environment. A session whose monitor would have neither
        // that route nor the database write gets no note: delivering it would
        // duplicate every event the monitor streams.
        //
        // Every sandbox also hides the daemon database from the agent
        // (`specs/Sensitive-Data-Sources.md` § "The sandbox removes every other
        // path"; on macOS `specs/Sandboxing/Local-Sandboxing-on-macOS.md`
        // §5.2), so the session's own monitor inside this arm's local sandbox
        // reads its queue through the same endpoint too: the arm binds one for
        // every session it sandboxes, not only for one with a note.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut monitor_drain_endpoint = None;
        let own_monitor_is_sandboxed =
            cfg!(any(target_os = "linux", target_os = "macos")) && self.sandboxed_locally();
        let monitor_socket = if self.proxy_note.is_some()
            || self.monitor_bootstrap.is_some()
            || tui_inject_armed
            || own_monitor_is_sandboxed
        {
            match inherited_monitor_socket.clone() {
                Some(socket) => Some(socket),
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                None if self.sandboxed_locally() => {
                    monitor_drain_endpoint =
                        session_binding.as_ref().and_then(bind_monitor_drain_endpoint);
                    monitor_drain_endpoint
                        .as_ref()
                        .map(|endpoint| endpoint.socket_path().to_path_buf())
                }
                None => None,
            }
        } else {
            None
        };
        match (monitor_socket.as_ref(), session_binding.as_ref()) {
            (Some(socket), Some(binding)) => {
                config = config
                    .env(
                        crate::notification_drain::ENV_NOTIFICATION_MONITOR_SOCKET,
                        socket.to_string_lossy().into_owned(),
                    )
                    .env(
                        crate::notification_drain::ENV_NOTIFICATION_DRAIN_SESSION_ID,
                        binding.session_id(),
                    );
            }
            _ => {
                // Only the local sandbox (Linux's, or macOS's Seatbelt
                // profile) is one this arm builds around the agent with the
                // database hidden; the other arms leave the agent this
                // process's own access (`own_monitor_can_record`).
                let agent_in_local_sandbox =
                    cfg!(any(target_os = "linux", target_os = "macos")) && self.sandboxed_locally();
                if let Some(spec) = self.proxy_note.as_ref() {
                    if !own_monitor_can_record(agent_in_local_sandbox, &spec.database).await {
                        tracing::warn!(
                            component = "ah-cli",
                            operation = "proxy_note",
                            session_id = %spec.session_id,
                            "the session's own ah agent notifications could record neither its \
                             presence nor its deliveries (no monitor endpoint, and the daemon \
                             database is not writable here), so the Active Proxy note is \
                             withheld: it would deliver every event the monitor streams"
                        );
                        self.proxy_note = None;
                        #[cfg(any(target_os = "linux", target_os = "macos"))]
                        {
                            proxy_note_drain_endpoint = None;
                        }
                    }
                }
                // TUI injection relies on the same rows: its claims are
                // refused while the session's own monitor is attached and skip
                // what it delivered. A monitor that can record nothing would
                // stream every event the recorder also types, so the session
                // is declined instead (and the decision says why).
                if let (true, Some(binding), Some(decision)) = (
                    tui_inject_armed,
                    session_binding.as_ref(),
                    tui_inject.as_mut(),
                ) {
                    if !own_monitor_can_record(agent_in_local_sandbox, binding.database()).await {
                        let reason = "the session's own ah agent notifications could record neither \
                                      its presence nor its deliveries (no monitor endpoint, and \
                                      the daemon database is not writable here), so TUI \
                                      injection is withheld: it would deliver every event the \
                                      monitor streams";
                        tracing::warn!(
                            component = "ah-cli",
                            operation = "tui_inject",
                            session_id = %decision.session_id,
                            "{reason}"
                        );
                        decision.boundary = None;
                        decision.reason = Some(reason.to_string());
                    }
                }
            }
        }
        // Hand the decision to the recorder that owns the agent's PTY now,
        // before the agent starts: the recorder accepts one decision per
        // recording, and its IPC socket is reachable from the agent.
        let tui_inject_accepted = match tui_inject.as_ref() {
            Some(decision) => send_tui_inject_decision(decision, recorder_socket.clone()).await,
            None => false,
        };
        // The launch prompt, to the same recorder and also before the agent
        // starts. Once the recorder holds it, the first turn is the session
        // preamble alone; the steps below that put more launch-time text in
        // front of the turn (the notification section, the request broker's
        // preambles, first-turn instructions) still do.
        if let (Some((first_turn, _)), Some(typed)) =
            (typed_launch_prompt.take(), self.prompt.as_deref())
        {
            if hand_launch_prompt_to_recorder(
                typed,
                recorder_socket.clone(),
                launch_prompt_token.as_deref(),
            )
            .await
            {
                config.prompt = Some(first_turn);
                // The prompt's hold starts when the agent does
                // (`report_agent_start_to_recorder`).
                self.launch_prompt_recorder =
                    recorder_socket.clone().zip(launch_prompt_token.clone());
            }
        }

        // ANC-AREQ4: the session prompt's notification section, for the tier
        // the readers armed above deliver at — now that every one of them is
        // decided (the note and TUI injection can still be withheld just
        // above) and before the agent starts.
        let armed_readers = crate::agent::notification_prompt::ArmedReaders {
            monitor_bootstrap: self.monitor_bootstrap.is_some(),
            verified_hook: config
                .notification_hook
                .as_ref()
                .is_some_and(|hook| notification_hook_is_verified(agent_software, hook)),
            proxy_note: self.proxy_note.is_some(),
            tui: tui_inject
                .as_ref()
                .filter(|_| tui_inject_accepted)
                .and_then(|decision| decision.boundary),
        };
        self.deliver_notification_section(&mut config, armed_readers.tier())?;

        // Handle LLM API proxy configuration. In remote mode the flag names
        // the remote proxy (decision Q5), which `remote_llm_proxy` serves.
        if let (Some(proxy_url), None) = (&self.llm_api_proxy_url, &self.remote_llm_proxy) {
            // Account Limits Dashboard AL26: the prepared session's limit
            // recorder reports breakage over the daemon's outbox route while
            // reporting is on, with this launch's connection-bound GUI token
            // (the lease a capture wrapper on the host uses, AL22). Only a
            // launch that records limits (a registry account) asks for one,
            // and only for a proxy on this host (the token travels over plain
            // HTTP; `proxy_may_report_breakage`), so no token is minted for a
            // proxy that may not receive it.
            if self.launch_affinity.breakage_outbox_lease.is_none()
                && self.launch_affinity.registry.is_some()
                && Self::proxy_may_report_breakage(proxy_url)
            {
                self.launch_affinity.breakage_outbox_lease =
                    crate::breakage_reports_cmd::breakage_outbox_lease_for_launch().await;
            }
            let session_api_key = Self::prepare_proxy_session_for_launch_with(
                agent_software,
                &config,
                |path| async move {
                    ah_agents::claude::refresh_oauth_token_if_expired(&path).await
                },
                || {
                    self.prepare_proxy_session(
                        proxy_url,
                        agent.as_ref(),
                        agent_software,
                        &resolved_credentials,
                        repo_llm_policy.as_ref(),
                    )
                },
            )
            .await?;
            config = config.api_server(proxy_url.clone());
            config = config.api_key(session_api_key);
        }

        // RAR4: a resumed session's credentials (and its proxy, seeded with
        // the persisted policy) are in place — Resuming -> Live.
        if self.launch_affinity.rebound_account.is_some() {
            if let Some(record) = session_record.as_ref() {
                launch_affinity.mark_live(&record.id).await;
            }
        }

        // Request broker (M3 sudo + EG0/EG2a domain): the ONE guest↔host request
        // socket. Armed when the sudo vertical (flags/config/env) OR the domain
        // knob (`--allow-dynamic-domains` / `AH_NET_ALLOW_DYNAMIC_DOMAINS` /
        // `[network] allow-dynamic-domains`) is on. It binds one socket serving
        // BOTH `request-sudo` and `request-domain`, prepends the `sudo` shim to
        // PATH (sudo only), exports the socket + `AH_SUDO_*`/`AH_NET_*` markers,
        // and injects the privileged-commands + network-access preambles (each
        // gated on its vertical). The returned guard disarms + cleans up on
        // session end (drop). Disarmed (the default) ⇒ no-op, agent unchanged.
        // The unified sudo+egress broker depends on Unix-domain sockets,
        // `SO_PEERCRED`/`getpeereid` peer verification, and inherited-fd
        // resolver control channels. On Windows the `ah-sudo-broker` stubs
        // return `Unsupported` at runtime for any arm attempt, so skip the
        // arming step entirely rather than always failing closed here.
        #[cfg(unix)]
        let _sudo_broker_guard = self.arm_sudo_broker(&mut config)?;

        // Extensions (EX4): resolve the effective Extension set from the layered config
        // (`[extensions] default`) plus the `--with`/`--without` launch flags,
        // materialize the per-agent artifacts on the local executor, inject the
        // required vault credentials into the child env, and arm teardown for
        // session end. This is a strict no-op when no Extensions are configured or
        // requested, and it fails closed (bubbling through `run`) — before any
        // vault open — on a withheld or unresolvable Extension, so a launch never
        // partially injects. The returned guard removes materialized artifacts
        // on drop (session end), mirroring the sudo-broker guard above.
        //
        // The spawn-and-wait paths (ACP / devcontainer / VM / local sandbox)
        // `return` normally, so the guard's `Drop` runs teardown for them. The
        // foreground exec/exit paths never unwind (`exec` replaces the image, or
        // the process spawns-waits-and-`process::exit`s), bypassing `Drop`. Those
        // spawn-wait-exit sites call `teardown_now()` explicitly after the child
        // exits and before `process::exit` (see the desktop path below and
        // `run_prepared_command_and_exit`), so a foreground launch also leaves a
        // clean tree. Keep the guard mutable and in scope so those sites reach it.
        let (mut extras_teardown_guard, extras_sandbox_posture, connector_broker_port, resolved) =
            self.apply_launch_extras(agent_software, &mut config).await?;
        // SAC-M2 (`crate::agent_config_launch`): fails before the agent starts
        // on an undeliverable `required` item; teardown follows the agent.
        self.attach_agent_config(
            agent_software,
            agent.as_ref(),
            &resolved,
            &mut config,
            &mut extras_teardown_guard,
        )
        .await?;
        // The broker's port is admitted by the Linux and macOS sandboxes; no
        // other platform runs a broker.
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let _ = connector_broker_port;

        // EX7/EX8: the effective `allow_network` after the trust-tier posture.
        // A third-party Extension set narrows network egress; this can only ever
        // narrow, never widen, the requested `--allow-network`.
        //
        // Linux realizes the EX8b DNS-informed dynamic per-host allowlist
        // (deny-by-default nftables `output` chain with dynamic timeout sets +
        // an in-netns filtering DNS resolver in the session netns), so a
        // third-party set with declared `http`/`sse` MCP hosts keeps network on
        // but restricted to those hosts. `resolve_extras_egress` passes the HOST
        // allowlist through (the in-netns resolver resolves them dynamically and
        // tracks CDN rotation), rather than pre-resolving to static IPs.
        // Platforms without a per-host egress primitive (macOS: SBPL
        // `network-outbound` is IP-literal, no SNI) collapse any restricted
        // posture to the coarse clamp instead of faking per-host enforcement.
        #[cfg(target_os = "linux")]
        let (extras_effective_allow_network, extras_egress_allowlist_hosts) =
            self.resolve_extras_egress(&extras_sandbox_posture)?;
        // macOS and Windows consume the coarse "any-network" clamp: neither has
        // a per-host egress primitive (macOS SBPL `network-outbound` is
        // IP-literal with no SNI; the Windows interpose hooks in
        // `ah-sandbox-interpose-shim/src/hooks_net.rs` classify a destination
        // only as loopback / not-loopback), so a restricted posture collapses
        // to the coarse clamp on both rather than faking per-host enforcement.
        //
        // macOS consumes it in `configure_macos_launcher`; Windows consumes it
        // in the Job-Object sandbox branch below, where it selects the
        // `AH_SANDBOX_NET_POLICY` handed to the injected interpose shim.
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let extras_effective_allow_network = extras_sandbox_posture
            .coarse_effective_allow_network(self.sandbox_settings.effective_allow_network());
        // Linux binds its own `extras_effective_allow_network` above from
        // `resolve_extras_egress`, so the posture is consumed on every platform
        // that has a sandbox launcher. Keep the binding alive for any other
        // target so the destructure above stays warning-free.
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        let _ = &extras_sandbox_posture;

        // If --with-desktop is set, generate MCP config and inject env vars
        #[cfg(target_os = "linux")]
        if let Some(ref mut lifecycle) = _desktop_lifecycle {
            // Inject desktop environment variables into the agent config
            for (key, value) in lifecycle.env_pairs() {
                config = config.env(key, value);
            }

            // Generate and inject MCP config for desktop automation
            let mcp_config_path = lifecycle.generate_mcp_config()?;
            // Load the generated MCP config and merge servers into the config
            match ah_agents::mcp_config::load_mcp_config_file(&mcp_config_path) {
                Ok(servers) => {
                    for server in servers {
                        config = config.mcp_server(server);
                    }
                    tracing::info!("Desktop automation MCP server added to agent config");
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "Failed to load generated desktop MCP config; continuing without it"
                    );
                }
            }

            // If --use-desktop-skill is set, add the skill to the config
            // so the agent gets best-practice usage guidelines for the tools
            if self.use_desktop_skill {
                if agent.supports_skills() {
                    match self.ah_lib.skill("Desktop-Automation") {
                        Ok(content) => {
                            config = config.skill(ah_agents::SkillConfig {
                                name: "desktop-automation".to_string(),
                                content,
                            });
                            tracing::info!("Desktop skill file will be installed for this agent");
                        }
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "Failed to load desktop automation skill from ah-lib; continuing without it"
                            );
                        }
                    }
                } else {
                    tracing::info!(
                        "Agent does not support skills; desktop automation available via MCP tools only"
                    );
                }
            }
        }

        tracing::info!(
            target: "ah::agent::phases",
            phase = "command_start",
            elapsed_ms = phase_clock.elapsed().as_millis() as u64,
            "Agent execution starting"
        );

        let agent_home_cleanup =
            self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
        let vm_session_daemon_context = if self.sandboxed_in_guest() {
            Some(vm_session_daemon_context_from_current_env())
        } else {
            None
        };

        // WHERE THE FORK CAPABILITY'S SERVER WILL BE FOUND, captured before the
        // scrub because the scrub is what takes it away (agentic-UX M10).
        //
        // The path, not its contents: on a cold home the monitoring daemon has
        // not written this file yet, and an eager read answers "no daemon" and
        // leaves the launch with no fork capability at all. The path is fixed by
        // the launch; only the contents arrive late. See
        // `crate::session_fork::ForkServer`.
        //
        // `AH_HOME` and `AH_DAEMON_*` are removed one line below — deliberately,
        // so an untrusted agent cannot reach the substrate's state by name. The
        // measured consequence for the agent: its own
        // `ah session moment $AH_SESSION_ID` resolves whichever daemon the
        // ambient `HOME` names and answers `404 Session Not Found`, and inside
        // the sandbox it cannot reach a daemon at all.
        //
        // Both captures are `target_os = "linux"` because their only consumer
        // is the Linux local-sandbox arm below, the one arm that builds the
        // agent's environment from an allowlist and so has to bind or forward
        // the endpoint itself. The macOS arm applies the command's environment
        // to this process, so an inherited endpoint reaches its agent without
        // help; the Windows arm has no endpoint to forward, because the fork
        // endpoint is a Unix-domain socket (`crate::session_fork` binds it only
        // under `#[cfg(unix)]`).
        #[cfg(target_os = "linux")]
        let session_fork_pid_file = crate::daemon::resolve_active_pid_file_path();
        // The endpoint this launch was handed, if any. Not scrubbed, because
        // unlike `AH_HOME` handing it to the agent is the point of it existing;
        // read here so the sandbox arm can forward it after its allowlist.
        #[cfg(target_os = "linux")]
        let inherited_session_fork_socket = crate::session_fork::endpoint_from_env();

        // The outer recorder already owns the daemon's sequence counter.
        // Give the Harbor ACP wrapper the direct route so metadata (e.g.
        // `model_selected`) joins that recording without a second sequenced
        // producer: to the recorder's socket when it is the daemon's own, and
        // otherwise to the daemon's own socket in its place (see
        // `recorded_acp_requests_direct_route` for why the recorder's other
        // socket cannot serve), naming that daemon so the wrapper waits for
        // its socket only while it is running or starting. Decided here, before
        // `scrub_internal_env_vars` removes the daemon coordinates the
        // decision reads; only a recorded ACP launch reads the daemon's PID
        // file for it. The wrapper strips both variables before spawning the
        // vendor process. The route's daemon is this launch's own: one
        // inherited from an enclosing launch must never reach the wrapper.
        std::env::remove_var(
            ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
        );
        std::env::remove_var(
            ah_core::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV,
        );
        for key in ah_core::task_manager_wire::AcpClientDaemon::ENV_KEYS {
            std::env::remove_var(key);
        }
        if agent_software == AgentSoftware::Acp && socket_from_recorder_env {
            let daemon_pid_file = recording_daemon_pid_file();
            let daemon_control_sock = recording_daemon_control_socket();
            let daemon_sockets = observe_daemon_task_manager_sockets(
                &daemon_pid_file,
                ah_core::task_manager_wire::task_manager_socket_candidates(),
            );
            let route = recorded_acp_event_route(
                direct_task_manager_route_requested(),
                recorded_acp_requests_direct_route(
                    agent_software,
                    socket_from_recorder_env,
                    self.task_manager_socket.as_deref(),
                    &daemon_sockets.candidates,
                ),
                daemon_pid_file,
                daemon_control_sock,
                &daemon_sockets,
            );
            match &route {
                RecordedAcpEventRoute::DirectAsRequested => tracing::info!(
                    socket = ?self.task_manager_socket,
                    "Recorded ACP launch keeps the direct task-manager event route its caller \
                     requested"
                ),
                RecordedAcpEventRoute::DirectToDaemon {
                    daemon_pid_file,
                    daemon_observed,
                } => {
                    name_direct_route_daemon(daemon_pid_file, *daemon_observed);
                    tracing::info!(
                        socket = ?self.task_manager_socket,
                        daemon_pid_file = %daemon_pid_file.display(),
                        daemon_observed,
                        "Recorded ACP launch uses the direct event route to the daemon's \
                         task-manager socket"
                    );
                }
                RecordedAcpEventRoute::DirectToDaemonSocket {
                    daemon_pid_file,
                    daemon_socket,
                    daemon_observed,
                } => {
                    name_direct_route_daemon(daemon_pid_file, *daemon_observed);
                    // The wrapper's `--task-manager-socket`; the recorder
                    // keeps its own.
                    config = config.task_manager_socket(daemon_socket.clone());
                    tracing::info!(
                        recorder_socket = ?self.task_manager_socket,
                        daemon_socket = %daemon_socket.display(),
                        daemon_pid_file = %daemon_pid_file.display(),
                        "Recorded ACP launch uses the direct event route to the daemon's own \
                         task-manager socket: the recorder's socket is not the daemon's"
                    );
                }
                RecordedAcpEventRoute::DaemonClient { daemon } => {
                    // Not `AH_HOME` or `AH_DAEMON_*`: those are scrubbed
                    // below and stay scrubbed. Only the two coordinates the
                    // wrapper's discovery needs, in variables the wrapper
                    // strips before the vendor process
                    // (`ACP_AGENT_FORBIDDEN_ENV_KEYS`).
                    for (key, value) in daemon.env_pairs() {
                        std::env::set_var(key, value);
                    }
                    tracing::info!(
                        socket = ?self.task_manager_socket,
                        daemon_sockets = ?daemon_sockets,
                        daemon_pid_file = %daemon.pid_file.display(),
                        "Recorded ACP launch keeps the daemon-client event route: no \
                         task-manager socket of the daemon's can serve it (the daemon \
                         advertises none, or no daemon is running or being started)"
                    );
                }
            }
        }

        // AQ6: where the local daemon a browser session is asked of lives,
        // resolved from this process's `AH_HOME` (and the rest of its
        // environment, which a daemon it has to start inherits) before the
        // scrub below removes it; resolved after, it would name the default
        // daemon of this user instead of this launch's.
        let browser_daemon_options = self
            .direct_browser_profiles()
            .map(|_| crate::rest_cli::observer_local_daemon_ensure_options());

        // §5.2 (specs/Sandboxing/Local-Sandboxing-on-macOS.md): Agent
        // Harbor's own state, which the macOS sandbox arm below hides from the
        // workload. Resolved from this process's `AH_HOME`,
        // `AH_DAEMON_DB_PATH`, `HOME` and the session's database before the
        // scrub removes the first two (`scrub_internal_env_vars_after`); the
        // agent's managed `HOME` replaces the user's only in the agent's own
        // environment.
        // The daemon's control and ACP sockets, which the macOS sandbox arm
        // never admits a connect to even when a task-manager socket it is
        // handed names one (`macos_sandbox_task_manager_sockets`). Resolved,
        // like the hidden state, before the scrub removes the daemon
        // coordinates they are read from.
        #[cfg(target_os = "macos")]
        let daemon_private_sockets = if self.sandboxed() {
            recording_daemon_private_sockets()
        } else {
            Vec::new()
        };
        #[cfg(target_os = "macos")]
        let hidden_state_paths = scrub_internal_env_vars_after(|| {
            if self.sandboxed() {
                crate::sandbox::agent_harbor_hidden_state_paths(
                    &session_binding
                        .as_ref()
                        .map(|binding| binding.database().to_path_buf())
                        .into_iter()
                        .chain(crate::agent::monitor::session_database_path().ok())
                        .collect::<Vec<_>>(),
                )
            } else {
                Vec::new()
            }
        });
        #[cfg(not(target_os = "macos"))]
        scrub_internal_env_vars_after(|| ());
        self.export_developer_cache_env();

        // If ACP with socket forwarding, use the special path
        if is_acp_with_socket {
            tracing::info!("Using ACP socket forwarding path");

            // Override working directory if we prepared an isolated workspace
            let config = if let Some(ref workspace) = prepared_workspace {
                tracing::info!(
                    "Using isolated workspace at: {} (mode: {:?}, provider: {:?})",
                    workspace.exec_path.display(),
                    workspace.working_copy,
                    workspace.provider
                );
                config.working_dir(workspace.exec_path.clone())
            } else {
                config
            };

            // A re-run inside the view of a workspace its outer launch
            // prepared reports that workspace too: the REST executor and the
            // test harness learn the branch path from the event, whichever
            // process prepared it.
            let reported_workspace = prepared_workspace.as_ref().or(handed_over_workspace.as_ref());
            // The agent runs from here: the stop-signal handling of a row this
            // launch registered stops acting (no signal settles the row `stopped`
            // or ends the launch before its cleanup; `Self::run` settles it from
            // the result), and its own handling (`retire_agents_on_termination_signals`) acts on
            // stop signals from here, through `signal-hook-registry`'s handler, which
            // is left in place.
            self.release_launch_stop_signals(false).await;
            launch_preparation.handoff();
            let result = self.run_acp_with_socket_forwarding(config, reported_workspace).await;

            tracing::info!(
                target: "ah::agent::phases",
                phase = "command_end",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                success = result.is_ok(),
                "Agent execution finished"
            );

            if let Err(ref e) = result {
                tracing::error!("ACP socket forwarding failed: {:?}", e);
            }

            // Clean up the prepared workspace after the ACP session completes
            let cleanup_result = if let Some(workspace) = prepared_workspace {
                cleanup_prepared_workspace(&workspace).await
            } else {
                tracing::debug!("No prepared workspace to clean up (in-place mode)");
                Ok(())
            };
            let result = combine_agent_execution_and_workspace_cleanup(result, cleanup_result);

            if let Some(home_dir) = agent_home_cleanup {
                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &home_dir,
                )
                .await;
            }

            tracing::info!(
                target: "ah::agent::phases",
                phase = "cleanup_done",
                elapsed_ms = phase_clock.elapsed().as_millis() as u64,
                "Agent cleanup completed"
            );

            return result;
        }

        tracing::info!("Using standard exec path (no socket forwarding)");

        // Override working directory if we prepared an isolated workspace
        if let Some(ref workspace) = prepared_workspace {
            tracing::info!(
                "Using isolated workspace at: {} (mode: {:?}, provider: {:?})",
                workspace.exec_path.display(),
                workspace.working_copy,
                workspace.provider
            );
            config = config.working_dir(workspace.exec_path.clone());
        }

        // Devcontainer sandbox: handle separately from local/VM sandbox paths.
        // When --sandbox --sandbox-type devcontainer is specified, the agent runs
        // entirely inside a devcontainer with the REST access point managing execution.
        if self.execution_target() == ExecutionTarget::Devcontainer {
            tracing::info!("Devcontainer sandbox mode enabled");
            let agent_home_cleanup =
                self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
            // The agent runs from here: the stop-signal handling of a row this
            // launch registered stops acting (no signal settles the row `stopped`
            // or ends the launch before its cleanup; `Self::run` settles it from
            // the result), and the launcher responds to a stop signal as it did
            // without that handling (the default action, or the arm's own forwarder).
            self.release_launch_stop_signals(true).await;
            launch_preparation.handoff();
            let result = self
                .run_in_devcontainer(
                    config,
                    agent_software,
                    socket_from_recorder_env,
                    vm_session_daemon_context.clone(),
                )
                .await;
            // Clean up the prepared workspace after devcontainer execution completes
            let cleanup_result = match prepared_workspace {
                Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                None => Ok(()),
            };
            let result = combine_agent_execution_and_workspace_cleanup(result, cleanup_result);
            if let Some(home_dir) = agent_home_cleanup {
                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &home_dir,
                )
                .await;
            }
            return result;
        }

        // VM sandbox: handle separately from local sandbox paths.
        // When --sandbox --sandbox-type vm is specified, the agent runs inside a
        // virtual machine with the REST access point managing execution.
        if self.execution_target() == ExecutionTarget::Vm {
            tracing::info!("VM sandbox mode enabled");
            let agent_home_cleanup =
                self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
            // The agent runs from here: the stop-signal handling of a row this
            // launch registered stops acting (no signal settles the row `stopped`
            // or ends the launch before its cleanup; `Self::run` settles it from
            // the result), and the launcher responds to a stop signal as it did
            // without that handling (the default action, or the arm's own forwarder).
            self.release_launch_stop_signals(true).await;
            launch_preparation.handoff();
            let result = self
                .run_in_vm(
                    config,
                    agent_software,
                    socket_from_recorder_env,
                    vm_session_daemon_context.clone(),
                )
                .await;
            // Clean up the prepared workspace after VM execution completes
            let cleanup_result = match prepared_workspace {
                Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                None => Ok(()),
            };
            let result = combine_agent_execution_and_workspace_cleanup(result, cleanup_result);
            if let Some(home_dir) = agent_home_cleanup {
                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &home_dir,
                )
                .await;
            }
            return result;
        }

        // Execute the agent (replace current process)
        if self.sandboxed() {
            tracing::info!("Sandbox mode enabled, preparing sandboxed execution");

            // AQ6: a sandboxed launch granted a browser profile gets a
            // session of the local daemon for its agent's `ah browser`, as a
            // launch of the daemon's executor does. Held until this process
            // exits: the session ends when the connection closes.
            //
            // The browser's network is `public` or `none`: a Linux sandbox
            // whose egress Extensions restrict to a host allowlist reaches less
            // than the public network, so its browser gets none rather than
            // more than the sandbox.
            #[cfg(target_os = "linux")]
            let browser_allow_network = direct_browser_session_network(
                extras_effective_allow_network,
                &extras_egress_allowlist_hosts,
            );
            #[cfg(not(target_os = "linux"))]
            let browser_allow_network =
                direct_browser_session_network(extras_effective_allow_network, &[]);
            let _browser_session = match browser_daemon_options {
                Some(options) => {
                    self.start_direct_browser_session(options, browser_allow_network).await
                }
                None => None,
            };
            // A launch of the daemon's executor holds its session's token
            // already; the daemon reads the session's network from the stored
            // request, so a sandbox without the browser's network must be
            // reported before the agent starts (fail closed: whatever the
            // launch asked for), or the launch does not start the agent.
            if executor_session_must_narrow_browser_network(
                browser_allow_network,
                _browser_session.is_some(),
            ) {
                self.narrow_executor_session_browser_network().await?;
            }

            #[cfg(target_os = "macos")]
            {
                use ah_macos_launcher::MmapExecPolicy;

                // Remote mode: the relay runs in here with the agent, and a
                // Seatbelt profile without the network has no room for it
                // (decision Q93, macOS). Refuse before the relay command is
                // prepared.
                if self.remote_llm_proxy.is_some() {
                    if let Some(refusal) = crate::agent::remote_llm_proxy::macos_seatbelt_refusal(
                        true,
                        extras_effective_allow_network,
                    ) {
                        anyhow::bail!(refusal);
                    }
                }

                // MACSB-AREQ1 (specs/Sandboxing/Local-Sandboxing-on-macOS.md):
                // the launch's own temporary directory, private to this user
                // and to this launch, in the user's temporary root whatever
                // this process's `TMPDIR` is. It is removed when the launch
                // ends (below, or by its `Drop` if the launch fails before
                // the agent starts).
                let private_tmp = ah_core::launch_temp_dir::PrivateLaunchTempDir::create()
                    .context(
                        "Failed to create the sandboxed launch's private temporary directory",
                    )?;

                // Prepare command to get env vars and args
                // The secrets file the wrapper's arguments name, if any, kept to
                // the end of this launch (see `ShieldSecretsFile`).
                let (cmd, capture_wrapped, _shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;

                // Resolved before the agent's environment (its managed HOME,
                // its PATH) replaces this process's, as the executor resolved
                // the agent.
                let agent_exec_dirs = crate::sandbox::agent_exec_dirs(agent_software);

                // Apply environment variables to current process so they propagate
                for (key, val) in cmd.as_std().get_envs() {
                    if let Some(val_str) = val {
                        std::env::set_var(key, val_str);
                    } else {
                        std::env::remove_var(key);
                    }
                }
                // After the command's own environment, so nothing the agent
                // or a wrapper was given names another temporary directory.
                for (key, value) in private_tmp.env_vars() {
                    std::env::set_var(key, value);
                }

                // Extract program and args
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> = cmd
                    .as_std()
                    .get_args()
                    .map(|s: &std::ffi::OsStr| s.to_string_lossy().to_string())
                    .collect();

                // Construct full command vector (program + args)
                let mut full_cmd = vec![program];
                full_cmd.extend(args);
                // LRC-AREQ6: a capture wrapper in here binds no socket and
                // only connects to the recorder's notification sink, so the
                // profile allows connecting to exactly that socket.
                let mut unix_socket_allow: Vec<std::path::PathBuf> = if capture_wrapped {
                    std::env::var_os(ah_core::expected_events_client::NOTIFICATION_SINK_ENV)
                        .filter(|sink| !sink.is_empty())
                        .map(std::path::PathBuf::from)
                        .into_iter()
                        .flat_map(|sink| {
                            let canonical = sink.canonicalize().ok().filter(|c| *c != sink);
                            std::iter::once(sink).chain(canonical)
                        })
                        .collect()
                } else {
                    Vec::new()
                };

                // M6 (specs/Agent-Notification-Channel.md § "A launched
                // sub-session and its supervisor", ANC-AREQ1): the
                // append-only endpoint a sandboxed sub-session reaches its
                // supervisor through, bound by this process, which stays
                // outside the profile for as long as the agent runs. As on
                // Linux, the supervisor's ledger is never named to the agent:
                // the coordinates that locate it are removed from the
                // environment the agent inherits (the Linux arm's closed
                // allowlist drops them), and the agent is given the endpoint
                // instead, with a connect allowance for exactly its socket.
                // Bound before the ledger coordinates are removed, because
                // the supervisor's database is read from them.
                let supervisor_notify_endpoint = self.bind_supervisor_notify_endpoint(&config);
                for name in [
                    crate::session_progress::ENV_SUPERVISOR_DAEMON_DB_PATH,
                    "AH_HOME",
                    "AH_DAEMON_DB_PATH",
                    crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
                ] {
                    std::env::remove_var(name);
                }
                // The launcher hands its own log file to the processes it
                // starts (`AH_LOG_FILE`), and the capture wrapper passes it
                // on to the agent. Under the profile that file is not
                // writable (it may even sit in `AH_HOME` beside the
                // supervisor's ledger, as a review's `daemon.log` does), and
                // an `ah` that cannot open its log refuses to run, so `ah
                // agent issue` inside failed with "opening log lock". The
                // workload's own Agent Harbor processes log to their standard
                // location instead, `$HOME/Library/Logs` of the workload's
                // `HOME`, which the profile grants (`configure_macos_launcher`
                // and the agent's home below).
                std::env::remove_var(ah_logging::AH_LOG_FILE_ENV);
                // The private directory of every endpoint the agent is
                // handed, carried in read-only (`LauncherConfig::deny_write`)
                // as the Linux arm carries it: the agent connects to the
                // socket, but cannot unlink it and bind a listener of its own
                // in its place, which the `TMPDIR` write allowance the
                // sockets sit under would otherwise permit.
                let mut endpoint_dirs_read_only: Vec<PathBuf> = Vec::new();
                let mut carry_read_only = |socket: &Path| {
                    if let Some(dir) = socket.parent() {
                        for form in crate::sandbox::seatbelt_path_forms(dir) {
                            if !endpoint_dirs_read_only.contains(&form) {
                                endpoint_dirs_read_only.push(form);
                            }
                        }
                    }
                };
                if let Some(endpoint) = supervisor_notify_endpoint.as_ref() {
                    carry_read_only(endpoint.socket_path());
                    let socket = endpoint.socket_path().to_path_buf();
                    tracing::info!(
                        socket = %socket.display(),
                        "macOS sandbox: naming the supervisor notification endpoint to the agent"
                    );
                    std::env::set_var(
                        crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET,
                        &socket,
                    );
                    if let Some(canonical) = socket.canonicalize().ok().filter(|c| *c != socket) {
                        unix_socket_allow.push(canonical);
                    }
                    unix_socket_allow.push(socket);
                }
                // The notification channel's endpoints, bound outside the
                // profile above (or handed down by an enclosing launcher for
                // exactly this session): the hook's drain, the Active Proxy
                // note's `proxy-inject` drain and the session's own monitor's.
                // The profile hides the daemon database (§5.2), so these
                // sockets are the only route the hook, the transparent-capture
                // proxy and `ah agent notifications` inside have to the session's
                // queue. Each is admitted by its exact path, as the Linux arm
                // carries exactly each endpoint's private directory.
                let notification_sockets: Vec<PathBuf> = [
                    notification_drain_endpoint
                        .as_ref()
                        .map(|endpoint| endpoint.socket_path().to_path_buf())
                        .or_else(|| inherited_drain_socket.clone()),
                    proxy_note_drain_endpoint
                        .as_ref()
                        .map(|endpoint| endpoint.socket_path().to_path_buf())
                        .or_else(|| inherited_proxy_drain_socket.clone()),
                    monitor_socket.clone(),
                ]
                .into_iter()
                .flatten()
                .collect();
                for socket in notification_sockets {
                    tracing::info!(
                        socket = %socket.display(),
                        "macOS sandbox: admitting a connect to a notification channel endpoint"
                    );
                    carry_read_only(&socket);
                    for form in crate::sandbox::seatbelt_path_forms(&socket) {
                        if !unix_socket_allow.contains(&form) {
                            unix_socket_allow.push(form);
                        }
                    }
                }
                // The task-manager sockets the workload is handed: the
                // recorder's (`--task-manager-socket` or
                // `AH_TASK_MANAGER_SOCKET`) and the agent's own
                // `--task-manager-socket` (`config`), which on the direct
                // route to the daemon's own socket is the daemon's
                // (`specs/ACP.md` § "Which daemon a recorded launch reports
                // to"). Each is admitted by its exact path and its resolved
                // form, and carried read-only by that exact path, not its
                // directory: the daemon's lies in `$AH_HOME` beside the
                // agent's writable managed home, which a directory carry
                // would seal. The daemon's control and ACP sockets are never
                // admitted (`macos_sandbox_task_manager_sockets`).
                let recorder_task_manager_socket = self
                    .task_manager_socket
                    .clone()
                    .or_else(|| std::env::var_os("AH_TASK_MANAGER_SOCKET").map(PathBuf::from));
                let task_manager_socket_forms = macos_sandbox_task_manager_sockets(
                    recorder_task_manager_socket.as_deref(),
                    config.task_manager_socket.as_deref(),
                    &daemon_private_sockets,
                );
                for form in &task_manager_socket_forms {
                    tracing::info!(
                        socket = %form.display(),
                        "macOS sandbox: admitting a connect to a task-manager socket the workload \
                         is handed"
                    );
                    if !unix_socket_allow.contains(form) {
                        unix_socket_allow.push(form.clone());
                    }
                }

                // MACSB-AREQ2 (specs/Sandboxing/Local-Sandboxing-on-macOS.md):
                // the network-denied profile still lets the workload connect
                // to the capture wrapper's listener (bound here, below) and
                // to its model endpoints, and to nothing else. Seatbelt names a remote
                // host only as `*`, so a loopback endpoint is admitted by its
                // port and a remote one through the host-side relay, whose
                // loopback port is admitted instead. A captured agent talks
                // only to the wrapper's listener; the endpoints are where the
                // wrapper connects (its routes). An uncaptured agent's are
                // its own (EG3's source order).
                let model_endpoint_urls: Vec<String> = if capture_wrapped {
                    crate::agent_launchers::route_upstreams_in_args(&full_cmd)
                } else {
                    let launch_env: Vec<(String, String)> = std::env::vars().collect();
                    llm_endpoint_urls(
                        config.api_server.as_deref(),
                        &launch_env,
                        egress_agent_software(agent_software, self.acp_agent_cmd.as_deref()),
                    )
                };
                let model_endpoints =
                    crate::agent::model_egress::classify_model_endpoints(&model_endpoint_urls);
                let mut loopback_tcp_ports = model_endpoints.loopback_ports.clone();
                // M7d: the session's connector egress broker (its proxy
                // secret keeps every other local process out).
                loopback_tcp_ports.extend(connector_broker_port);
                // The capture wrapper's MITM listener, bound here, outside
                // the profile (which admits no bind: Seatbelt cannot confine
                // one to loopback), and handed to the wrapper on the
                // descriptor its arguments name. This process holds the
                // socket from the bind until the agent ends, so the port the
                // profile names is never free for another process to take.
                let wrapper_listener = match capture_wrapped
                    .then(|| crate::agent_launchers::mitm_listen_fd_in_args(&full_cmd))
                    .flatten()
                {
                    Some(fd) => {
                        let listener =
                            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                                .context(
                                    "Failed to bind the capture wrapper's loopback listener",
                                )?;
                        loopback_tcp_ports.push(listener.local_addr()?.port());
                        Some((listener, fd))
                    }
                    None => {
                        if capture_wrapped {
                            tracing::warn!(
                                "macOS sandbox: the capture wrapper was given no listener, so \
                                 the agent will not be able to reach it"
                            );
                        }
                        None
                    }
                };
                let model_egress_relay =
                    if extras_effective_allow_network || model_endpoints.remote.is_empty() {
                        None
                    } else {
                        let relay = crate::agent::model_egress::ModelEgressRelay::start(
                            model_endpoints.remote.clone(),
                        )
                        .context("Failed to start the sandbox's model egress relay")?;
                        loopback_tcp_ports.push(relay.port());
                        let existing_no_proxy =
                            std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")).ok();
                        for (key, value) in relay.proxy_env(existing_no_proxy.as_deref()) {
                            std::env::set_var(key, value);
                        }
                        // A captured agent talks only to the wrapper: the
                        // relay is the wrapper's way to its upstreams, and an
                        // agent that honours the proxy variables would
                        // otherwise tunnel to its provider past the capture.
                        if capture_wrapped {
                            crate::agent_launchers::clear_relay_proxy_env_for_wrapped_agent(
                                &mut full_cmd,
                            );
                        }
                        Some(relay)
                    };
                tracing::info!(
                    target: "ah::sandbox::network",
                    endpoints = ?model_endpoint_urls,
                    loopback_ports = ?loopback_tcp_ports,
                    relay = ?model_egress_relay.as_ref().map(|relay| relay.proxy_url()),
                    allow_network = extras_effective_allow_network,
                    "macOS sandbox: model egress (MACSB-AREQ2)"
                );

                tracing::debug!(
                    "macOS sandbox: configuring launcher with working_dir = {:?}",
                    config.working_dir
                );
                // The agent behind Agent Harbor's wrappers, and `ah`'s own
                // directory (`crate::sandbox::agent_exec_dirs`).
                let extra_exec_allowlist: Vec<std::path::PathBuf> = agent_exec_dirs;

                // The resolved spec's writable paths (`--mount-rw` and
                // `sandbox.rw-paths`, reduced once at the edge), as on Linux.
                // SDS7: a directory data source granted read-write is a write
                // carve-out like them.
                let projection_exposure = host_home_projection::sandbox_projection_exposure();
                let macos_mount_rw: Vec<PathBuf> = self
                    .sandbox_rw_paths()
                    .into_iter()
                    .chain(self.directory_exposure.read_write.iter().cloned())
                    .chain(
                        projection_exposure
                            .iter()
                            .flat_map(|exposure| exposure.writable_homes.iter().cloned()),
                    )
                    .collect();
                let mut launcher_config = crate::sandbox::configure_macos_launcher(
                    full_cmd,
                    extras_effective_allow_network,
                    Some(&config.working_dir),
                    None,
                    &macos_mount_rw,
                    MmapExecPolicy::Allow,
                    &[],
                    &[],
                    &unix_socket_allow,
                    &extra_exec_allowlist,
                );
                // SDS7: every directory data source the session is not granted is
                // denied like Agent Harbor's own state (Seatbelt denies by rule, so
                // files created later are covered too).
                // The projection root is denied like a hidden data source; the
                // launch's own home, a write allowance inside it, is re-opened
                // (`ah_sandbox_macos::SbplBuilder`).
                if let Some(exposure) = &projection_exposure {
                    launcher_config = exposure.deny_hidden_root(launcher_config);
                }
                for path in &self.directory_exposure.hidden {
                    launcher_config =
                        launcher_config.deny_read(path.to_string_lossy().into_owned());
                }
                // §5.2: Agent Harbor's own state is hidden in every profile and
                // cannot be un-hidden. Each rule denies reading and writing the
                // path and pins its ancestors against renaming
                // (`ah_sandbox_macos::SbplBuilder::deny_read_subpath`); a
                // write grant nested strictly inside one (a capture output
                // directory under `recordings/`) is re-allowed after the
                // denies, and the agent's managed HOME under `AH_HOME/agents`
                // is not inside any of them.
                tracing::info!(
                    count = hidden_state_paths.len(),
                    "macOS sandbox: hiding Agent Harbor's own state (§5.2)"
                );
                for path in &hidden_state_paths {
                    launcher_config =
                        launcher_config.deny_read(path.to_string_lossy().into_owned());
                }
                // The daemon's control and ACP sockets as its PID file
                // publishes them, wherever they are: the state set names
                // their default names in each state root, and a daemon
                // started with other sockets publishes those. A hidden path
                // refuses a connect in either network posture (SDS1, note of
                // 2026-11-25; `ah_sandbox_macos::hidden_unix_socket_deny_rules`).
                for socket in &daemon_private_sockets {
                    if !socket.is_absolute() {
                        continue;
                    }
                    for form in crate::sandbox::seatbelt_path_forms(socket) {
                        if !hidden_state_paths.contains(&form) {
                            launcher_config =
                                launcher_config.deny_read(form.to_string_lossy().into_owned());
                        }
                    }
                }
                for dir in &endpoint_dirs_read_only {
                    launcher_config =
                        launcher_config.deny_write(dir.to_string_lossy().into_owned());
                }
                // Each handed task-manager socket, carried read-only by its
                // exact path (and its ancestors pinned against renaming), so
                // the workload can neither unlink it nor bind a listener in
                // its place while the rest of its directory keeps its grants.
                for socket in &task_manager_socket_forms {
                    launcher_config =
                        launcher_config.deny_write(socket.to_string_lossy().into_owned());
                }
                // MACSB-AREQ2: the loopback carve-outs (ignored when the
                // network is allowed).
                for port in loopback_tcp_ports {
                    launcher_config = launcher_config.allow_loopback_tcp_port(port);
                }

                // The agent runs against an AH-managed private HOME
                // (`config.home_dir`) that lives under AH_HOME, outside the
                // workspace write carve-out. Agents write per-session state
                // there during startup — e.g. Codex's `$CODEX_HOME`
                // (`home_dir/.codex`) holds its in-process app-server state,
                // rollout/history files, and the AH prompt hand-off files.
                // Without an explicit writable carve-out the Seatbelt profile
                // denies those writes and Codex's app-server init aborts with
                // "Operation not permitted (os error 1)". This directory is an
                // ephemeral, AH-created state dir (not a host-sensitive path
                // and not the read-only host workspace), so granting write here
                // does not widen the sandbox boundary the tests assert.
                let home_dir_str = config.home_dir.to_string_lossy().to_string();
                launcher_config = launcher_config.allow_write(home_dir_str.clone());
                if let Ok(canonical) = std::fs::canonicalize(&config.home_dir) {
                    if let Some(canonical_str) = canonical.to_str() {
                        if canonical_str != home_dir_str {
                            launcher_config = launcher_config.allow_write(canonical_str);
                        }
                    }
                }

                if let Some(out_dir) = prepared_request_capture_output_dir(&cmd, capture_wrapped)? {
                    let out_dir_str = out_dir.to_string_lossy().into_owned();
                    launcher_config = launcher_config.allow_write(out_dir_str.clone());
                    if let Ok(canonical) = std::fs::canonicalize(&out_dir) {
                        if let Some(canonical_str) = canonical.to_str() {
                            if canonical_str != out_dir_str {
                                launcher_config = launcher_config.allow_write(canonical_str);
                            }
                        }
                    }
                }

                // MACSB-AREQ1: the private temporary directory is the
                // workload's to write (and to run what it puts there, as
                // Codex does with its `apply_patch` helper), granted by its
                // own path rather than by granting this process's `TMPDIR`.
                let private_tmp_str = private_tmp.path().to_string_lossy().into_owned();
                launcher_config = launcher_config
                    .allow_write(private_tmp_str.clone())
                    .allow_exec(private_tmp_str);

                // Run the agent as this process's child rather than in its
                // place, so the private temporary directory can be removed
                // once the launch ends (MACSB-AREQ1: "the directory goes away
                // with the launch"). Exit with the agent's status, as if it
                // had replaced this process.
                let inherited_fds: Vec<(std::os::fd::BorrowedFd<'_>, i32)> = wrapper_listener
                    .as_ref()
                    .map(|(listener, fd)| (std::os::fd::AsFd::as_fd(listener), *fd))
                    .into_iter()
                    .collect();
                // The agent runs from here: the stop-signal handling of a row
                // this launch registered stops acting. Its dispositions are
                // not restored: the stand-in's forwarder
                // (`signal_hook::iterator::Signals`, through
                // `signal-hook-registry`) registers after this and needs the
                // registry's handler in place; it keeps the launcher alive
                // and passes the signals to the agent.
                self.release_launch_stop_signals(false).await;
                let status = crate::sandbox::run_seatbelt_stand_in(launcher_config, &inherited_fds)
                    .await
                    .context("Failed to launch agent in sandbox");
                drop(inherited_fds);
                drop(wrapper_listener);
                // Both live exactly as long as the agent: nothing reaches
                // the model or the supervisor through this launch after it.
                drop(model_egress_relay);
                drop(supervisor_notify_endpoint);
                // `std::process::exit` below runs no destructors, so the
                // notification channel's endpoints are closed (their sockets
                // and private directories removed) here, with the agent.
                drop(notification_drain_endpoint);
                drop(proxy_note_drain_endpoint);
                drop(monitor_drain_endpoint);
                let tmp_path = private_tmp.path().to_path_buf();
                if let Err(error) = private_tmp.remove() {
                    tracing::warn!(
                        path = %tmp_path.display(),
                        %error,
                        "Failed to remove the sandboxed launch's private temporary directory"
                    );
                }
                // The agent has exited: re-import its refreshes and release
                // the projection homes before `process::exit`, which runs no
                // destructors.
                Self::release_host_home_projections_of_this_process().await;
                let status = status?;
                let code = ah_proc_contain::forward_signals::stand_in_exit_code(status);
                // `process::exit` runs nothing after it, so the session row
                // this launch registered (for its priority, or for its
                // connectors) is settled here with the agent's end: an agent
                // that a forwarded stop signal ended reads as that stop
                // (`AdoptedRunEnd::of_stop_signal`), one that exited `0`
                // `completed`, and any other end `interrupted`.
                if let Some(location) = self.adopted_session_row.as_ref() {
                    use std::os::unix::process::ExitStatusExt as _;
                    let end = match status.signal() {
                        Some(signal)
                            if [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT]
                                .contains(&signal) =>
                        {
                            crate::session_priority::AdoptedRunEnd::of_stop_signal(signal)
                        }
                        _ if code == 0 => crate::session_priority::AdoptedRunEnd::Succeeded,
                        _ => crate::session_priority::AdoptedRunEnd::Interrupted,
                    };
                    crate::session_priority::settle_adopted_session_row(location, end).await;
                }
                std::process::exit(code);
            }

            #[cfg(target_os = "linux")]
            {
                // Linux sandbox implementation for real agents
                use sandbox_core::ProcessEnvironmentPolicy;

                tracing::debug!("Linux sandbox: starting sandbox setup");

                // Validate sandbox type for Linux namespace sandbox path.
                // The devcontainer and VM sandbox types are handled in separate code
                // paths (run_in_devcontainer, run_in_vm) before reaching this block.
                if self.sandbox_kind() != ah_domain_types::sandbox::SandboxKind::Local {
                    return Err(anyhow::anyhow!(
                        "Linux namespace sandbox only supports the local kind, got '{}'. \
                         Use --sandbox-profile devcontainer for container-based isolation \
                         or --sandbox-profile vm for VM-based isolation.",
                        self.sandbox_kind()
                    ));
                }

                // Build the final command before the namespace mount plan so
                // request capture's exact --out-dir, including its generated
                // default, is writable inside the sandbox.
                tracing::debug!("Linux sandbox: preparing agent launch command");
                let (mut cmd, capture_wrapped, _shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;
                // The desktop session's `envUnset` (empty without
                // --with-desktop) is never inherited by the agent; the
                // sandbox environment built below honours a removed variable.
                for name in &desktop_env_unset {
                    cmd.env_remove(name);
                }

                // Create sandbox configuration from CLI parameters
                tracing::debug!("Linux sandbox: creating sandbox configuration");

                // Collect additional paths that need to be bind-mounted into the sandbox.
                let mut extended_mount_rw: Vec<PathBuf> = self.sandbox_rw_paths();
                // The directories of the Agent Harbor endpoints the agent
                // connects to: the task manager's socket (so the sandboxed
                // agent can send its events back), the command-trace and
                // session sockets, and the two endpoints bound below. The
                // sandbox hides the host's session runtime directory, where
                // they normally live, in every posture, and carries each of
                // these across **read-only**: the agent can connect to the
                // sockets, but cannot bind a listener of its own in their
                // place for an unsandboxed client to reach
                // (specs/Sandboxing/Local-Sandboxing-on-Linux.md §5.4.1).
                //
                // The recorder's task-manager socket path can come from either:
                // - CLI argument: --task-manager-socket
                // - Environment variable: AH_TASK_MANAGER_SOCKET (set by ah agent record)
                //
                // The agent's own `--task-manager-socket` (`config`) is carried
                // too: on the direct route to the daemon's own socket it is
                // the daemon's, in another directory
                // (`sandbox_task_manager_socket_dirs`).
                let mut ipc_endpoint_dirs: Vec<PathBuf> =
                    crate::sandbox::ah_endpoint_dirs_from_env();
                let socket_path_opt = self
                    .task_manager_socket
                    .clone()
                    .or_else(|| std::env::var("AH_TASK_MANAGER_SOCKET").ok().map(PathBuf::from));
                for socket_dir in sandbox_task_manager_socket_dirs(
                    socket_path_opt.as_deref(),
                    config.task_manager_socket.as_deref(),
                ) {
                    tracing::info!(
                        socket_dir = %socket_dir.display(),
                        "Linux sandbox: carrying the task manager socket directory read-only"
                    );
                    ipc_endpoint_dirs.push(socket_dir);
                }
                if let Some(out_dir) = prepared_request_capture_output_dir(&cmd, capture_wrapped)? {
                    extended_mount_rw.push(out_dir);
                }

                // M6: the append-only channel a sandboxed sub-session reaches
                // its supervisor through.
                //
                // `AH_NOTIFY_SESSION_ID` and `AH_SUPERVISOR_DAEMON_DB_PATH`
                // reach a child that inherits an environment and **not** one
                // this function launches, because
                // `build_sandbox_process_environment` admits only
                // `SANDBOX_RUNTIME_PARENT_ENV_VARS`. Widening that list would
                // hand an untrusted process the supervisor's whole ledger by
                // name, and in `--mode static` the write to it is
                // default-denied anyway. So this process — which is outside the
                // sandbox, still holds the supervisor's coordinates, and lives
                // exactly as long as the launch — binds an endpoint that can do
                // one thing, and the socket's private directory is carried
                // read-only in the way the task-manager socket's is just above.
                //
                // The pair is read from this process's environment rather than
                // threaded from `run()`'s start because neither name is in
                // `INTERNAL_ENV_VARS`, which
                // `the_supervisor_channel_survives_the_internal_env_scrub`
                // pins.
                let supervisor_notify_endpoint = self.bind_supervisor_notify_endpoint(&config);
                // THE FORK CAPABILITY, forwarded or — failing that — bound
                // here (agentic-UX M10).
                //
                // `agent_launchers::run_with_recording` is the primary host: it
                // generated the session id, still holds the daemon's
                // coordinates, and awaits the recorded child. When its endpoint
                // reached this process it is **forwarded** rather than replaced,
                // because it is scoped to the same session and two capabilities
                // where one is wanted is two things to reason about.
                //
                // This arm binds one of its own only when nothing arrived, and
                // it is the right arm to do that in for three reasons that have
                // to hold together: `self.session_id` is the agent's own (clap
                // filled it before the scrub), the local-sandbox arm spawns and
                // waits and returns normally so its host outlives the agent,
                // and the agent is this process's own child so there is no
                // question of handing it an endpoint scoped to someone else's
                // session. M6's notification endpoint is bound in this arm for
                // the second of those reasons.
                //
                // What was tried and measured wrong: binding at the scrub, where
                // the socket existed and `connect` answered `Connection
                // refused` because the foreground launch path `exec`s — the
                // comment on `extras_teardown_guard` says "the foreground
                // exec/exit paths never unwind", so the listener was gone before
                // the agent could reach it. That is also why a session the
                // **daemon** launches — every forked child — gets no capability
                // at all: `ah agent record` is its agent's parent but holds no
                // coordinates, and this arm is not the one such a launch takes.
                // Filed as
                // `issues/2026-10-06-a-sessions-fork-capability-does-not-reach-every-launch-path.org`,
                // and refused loudly in the meantime —
                // `SessionForkRequest::session_id` makes a mismatch a refusal
                // naming both sessions.
                //
                // That the re-add below carries this across the sandbox
                // boundary is measured, from the stand-in agent's own recorded
                // environment, by `session_forks_itself.rs`'s
                // `test_a_sandboxed_launch_delivers_its_fork_endpoint_across_the_boundary`
                // — which asserts the agent's PID namespace differs from the
                // test's first, because a `--sandbox` launch that fell through
                // to the plain spawn would make it a second copy of the
                // unsandboxed cell. Deleting the re-add kills it.
                //
                // The endpoint directories below are carried into the
                // sandbox: every posture hides the host's session runtime
                // directory (`$XDG_RUNTIME_DIR`, where these sockets live by
                // default) and mounts a private `/tmp` (the fallback when
                // `XDG_RUNTIME_DIR` is unset), and the sandbox clones each
                // endpoint directory across those covering mounts, then seals
                // it read-only. A fixture that repoints `AH_SOCKET_DIR` to
                // isolate its own daemon puts the socket outside both, so the
                // carrying is not what `session_forks_itself.rs` measures.
                let session_fork_endpoint = if inherited_session_fork_socket.is_some() {
                    // Already have one from the launcher that owns this launch.
                    // Forwarded rather than replaced: it is scoped to the same
                    // session and binding a second would be two capabilities
                    // where one is wanted.
                    None
                } else {
                    self.session_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .or_else(|| {
                            tracing::warn!(
                                "this sandboxed launch has no session id of its own, so no session \
                             fork endpoint was bound"
                            );
                            None
                        })
                        .and_then(|session_id| {
                            crate::session_fork::SessionForkEndpoint::bind(
                            crate::session_fork::SessionForkScope::from_pid_file(
                                session_id.to_string(),
                                session_fork_pid_file.clone(),
                                ah_rest_client::AuthConfig::default(),
                            ),
                        )
                        .map_err(|error| {
                            tracing::warn!(
                                session_id = %session_id,
                                "could not bind the session fork endpoint, so this agent cannot \
                                 fork itself: {error:#}"
                            );
                        })
                        .ok()
                        })
                };
                let session_fork_socket = session_fork_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_path().to_path_buf())
                    .or_else(|| inherited_session_fork_socket.clone());
                if let Some(endpoint) = supervisor_notify_endpoint.as_ref() {
                    tracing::info!(
                        socket_dir = %endpoint.socket_dir().display(),
                        "Linux sandbox: carrying the supervisor notification endpoint's \
                         directory read-only"
                    );
                    ipc_endpoint_dirs.push(endpoint.socket_dir().to_path_buf());
                }
                // The notification hook's drain endpoint, bound before the
                // hook was installed (see where `session_binding` is computed).
                // Without its directory the hook inside cannot connect, falls
                // back to the database, and in a static posture that write is
                // denied.
                let drain_dir = notification_drain_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_dir().to_path_buf())
                    .or_else(|| {
                        inherited_drain_socket
                            .as_deref()
                            .and_then(Path::parent)
                            .map(Path::to_path_buf)
                    });
                if let Some(drain_dir) = drain_dir {
                    tracing::info!(
                        socket_dir = %drain_dir.display(),
                        "Linux sandbox: carrying the notification drain endpoint's directory \
                         read-only"
                    );
                    ipc_endpoint_dirs.push(drain_dir);
                }
                // The Active Proxy note's endpoint (M5), for the
                // transparent-capture proxy running in here with the agent.
                let proxy_drain_dir = proxy_note_drain_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_dir().to_path_buf())
                    .or_else(|| {
                        inherited_proxy_drain_socket
                            .as_deref()
                            .and_then(Path::parent)
                            .map(Path::to_path_buf)
                    });
                if let Some(proxy_drain_dir) = proxy_drain_dir {
                    tracing::info!(
                        socket_dir = %proxy_drain_dir.display(),
                        "Linux sandbox: carrying the proxy note's drain endpoint directory \
                         read-only"
                    );
                    ipc_endpoint_dirs.push(proxy_drain_dir);
                }
                // The session's own monitor's endpoint (M5): without its
                // directory the monitor inside cannot record, and the note
                // would deliver what it streams.
                let monitor_dir = monitor_drain_endpoint
                    .as_ref()
                    .map(|endpoint| endpoint.socket_dir().to_path_buf())
                    .or_else(|| {
                        monitor_socket.as_deref().and_then(Path::parent).map(Path::to_path_buf)
                    });
                if let Some(monitor_dir) = monitor_dir {
                    tracing::info!(
                        socket_dir = %monitor_dir.display(),
                        "Linux sandbox: carrying the session monitor endpoint's directory \
                         read-only"
                    );
                    ipc_endpoint_dirs.push(monitor_dir);
                }
                if let Some(socket) = session_fork_socket.as_ref() {
                    if let Some(dir) = socket.parent() {
                        tracing::info!(
                            socket_dir = %dir.display(),
                            "Linux sandbox: carrying the session fork endpoint's directory \
                             read-only"
                        );
                        ipc_endpoint_dirs.push(dir.to_path_buf());
                    }
                }
                // Inside a path-preserving branch view, the branch's working
                // copy stays visible at its provider path as well. A clone
                // lives under the host `/tmp`, which the sandbox replaces, and a
                // launcher the agent starts confirms it is inside the branch by
                // comparing the two paths (`branch_context::view_presence`) —
                // without this it could only refuse.
                extended_mount_rw.extend(crate::branch_context::provider_path_to_keep_visible());
                // The AH-managed agent home (`config.home_dir`, under
                // `AH_HOME/agents/<agent>`) is a launch input: it holds the
                // agent's seeded configuration and credentials and the prompt
                // hand-off file its stdin is redirected from. An `AH_HOME`
                // under `/tmp` puts it under the sandbox's private `/tmp`,
                // where it would not exist for the agent: the prompt
                // redirect then fails before the agent starts.
                // Binding it carries it across that tmpfs; elsewhere it is a
                // self-bind of a directory the dynamic posture already lets the
                // agent write, as the macOS arm grants it. A host-home launch
                // runs against the caller's real home, which is not ours to
                // bind.
                if self.home_isolation.enabled() && config.home_dir.is_dir() {
                    tracing::info!(
                        home_dir = %config.home_dir.display(),
                        "Linux sandbox: binding the managed agent home read-write"
                    );
                    extended_mount_rw.push(config.home_dir.clone());
                }

                // The resolved spec's nesting (`allow-kvm` is off unless the
                // profile, the configuration or `--allow-kvm` turns it on).
                let allow_kvm = self.sandbox_settings.effective_allow_kvm();

                let delegated_cgroup_root = delegated_cgroup_root.ok_or_else(|| {
                    anyhow::anyhow!(
                        "Linux local sandbox reached construction without a delegated cgroup root"
                    )
                })?;
                // The entire workspace is writable, with the same boundary in
                // static and dynamic posture; Git pointers cannot enlarge it.
                let workspace_provider = prepared_workspace
                    .as_ref()
                    .or(handed_over_workspace.as_ref())
                    .filter(|workspace| {
                        workspace.working_copy != ah_fs_snapshots::WorkingCopyMode::InPlace
                    })
                    .map(|workspace| workspace.provider.clone());
                extended_mount_rw.extend(crate::sandbox::live_git_binds(
                    &config.working_dir,
                    workspace_provider.as_ref(),
                ));
                // SDS7: a directory data source granted read-write is a writable
                // area; the read-only ones and the hidden ones are passed below.
                extended_mount_rw.extend(self.directory_exposure.read_write.iter().cloned());
                // A host-home account's projection home: this launch's own,
                // writable, under a hidden projection root (operator ruling
                // 2026-12-07; `host_home_projection::sandbox_projection_exposure`).
                let projection_exposure = host_home_projection::sandbox_projection_exposure();
                let mut hidden_paths = self.directory_exposure.hidden.clone();
                if let Some(exposure) = &projection_exposure {
                    hidden_paths.push(exposure.hidden_root.clone());
                    extended_mount_rw.extend(exposure.writable_homes.iter().cloned());
                }

                // M-S4 (a)+(b): the safety preflight measures this sandbox
                // from inside it, before the agent starts, and its probe
                // writes a transient report that the host then reads. That
                // report needs a directory writable INSIDE the sandbox, so it
                // is bound here, before the mount plan is fixed.
                //
                // It is NOT the session's state directory and must not be:
                // the state directory holds the verdicts the gate reads, and
                // `specs/Agent-Safety-Prompts.md` § "Who may write the
                // evidence" rests on the agent not being able to write those.
                // This directory holds only the probe's own transient report,
                // which the host consumes before the agent exists.
                //
                // Both are `None` on every launch that has not asked for
                // this, and then no preflight runs and no record is written —
                // which is exactly today's behaviour, and the gate parks.
                let safety_preflight = self
                    .session_state_dir
                    .clone()
                    .filter(|_| self.sandbox_mode() == crate::sandbox::SandboxModeArg::Static)
                    .and_then(|state_dir| {
                        let scratch = ah_managed_state_root()
                            .ok()?
                            .join("safety-preflight")
                            .join(self.session_id.as_deref().unwrap_or("session"));
                        Some((state_dir, scratch))
                    });
                if let Some((_, scratch)) = &safety_preflight {
                    extended_mount_rw.push(scratch.clone());
                }
                // `--read-only-workspace`: the workspace joins the paths bound
                // read-only onto themselves. Those binds are sealed after the
                // writable areas are re-opened, so the workspace's own
                // read-write bind does not re-open it, while `--mount-rw`
                // paths outside it stay writable.
                let read_only_paths = sandbox_read_only_paths(
                    &self.directory_exposure.read_only,
                    self.read_only_workspace.then_some(config.working_dir.as_path()),
                    &self.mount_ro,
                );

                let mut sandbox = crate::sandbox::create_sandbox_from_args_with_cgroup_root(
                    extras_effective_allow_network,
                    self.sandbox_settings.effective_containers(),
                    allow_kvm,
                    self.seccomp.unwrap_or(false),
                    self.seccomp_debug.unwrap_or(false),
                    &extended_mount_rw,
                    &self.sandbox_overlay_paths(),
                    Some(&config.working_dir),
                    &ipc_endpoint_dirs,
                    // The directory exposure's and the host-home projection's
                    // hidden paths (`hidden_paths`), plus what the spec's
                    // host view hides (`sandbox_hidden_paths`, which already
                    // starts from the directory exposure's).
                    &{
                        let mut hidden = self.sandbox_hidden_paths(&[
                            std::slice::from_ref(&config.working_dir),
                            &extended_mount_rw,
                            &ipc_endpoint_dirs,
                            &read_only_paths,
                        ])?;
                        hidden.extend(
                            hidden_paths
                                .iter()
                                .filter(|path| !hidden.contains(path))
                                .cloned()
                                .collect::<Vec<_>>(),
                        );
                        hidden
                    },
                    &read_only_paths,
                    &self.sandbox_blacklist(),
                    delegated_cgroup_root,
                    // The spec's `tmpfs-size` and `limits` (issue
                    // 2026-10-13-configured-sandbox-limits-never-reach-an-agent-start-sandbox).
                    &self.sandbox_settings,
                    self.sandbox_mode().into(),
                    agent_harbor_daemon_dir.as_deref(),
                )?
                // The agent's sandbox never outlives this launcher, even when
                // it is `SIGKILL`ed: the setup helper and the PID-namespace
                // init die with it, and the init's death kills the whole
                // namespace. Signals stay this launcher's own to handle.
                .dying_with_launcher();

                tracing::debug!("Linux sandbox: sandbox configuration created successfully");

                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();
                let mut full_cmd = vec![program.clone()];
                full_cmd.extend(args.clone());
                tracing::info!(
                    "Linux sandbox: prepared command: {} {}",
                    program,
                    ah_domain_types::redact_cli_args_for_diagnostics(&args).join(" ")
                );

                // Build a complete, bounded environment for the untrusted
                // process. Agent-adapter entries override the runtime
                // allowlist; bulk Nix/direnv build metadata and unrelated
                // supervisor credentials are deliberately absent.
                let mut command_environment: Vec<(String, Option<String>)> = cmd
                    .as_std()
                    .get_envs()
                    .map(|(key, value)| {
                        (
                            key.to_string_lossy().into_owned(),
                            value.map(|value| value.to_string_lossy().into_owned()),
                        )
                    })
                    .collect();
                command_environment.push((
                    "PWD".to_string(),
                    Some(config.working_dir.to_string_lossy().into_owned()),
                ));
                let mut env_vars = build_sandbox_process_environment(
                    std::env::vars_os().map(|(key, value)| {
                        (
                            key.to_string_lossy().into_owned(),
                            value.to_string_lossy().into_owned(),
                        )
                    }),
                    command_environment,
                );

                // Propagate critical environment variables from parent process.
                // These are set by `ah agent record` to enable event forwarding from
                // sandboxed processes back to the task manager socket.
                // Without these, the sandboxed agent cannot communicate events.
                //
                // NOTE: We read from the clap-captured struct fields (`self.task_manager_socket`,
                // `self.session_id`) instead of `std::env::var()` because `scrub_internal_env_vars()`
                // has already removed these env vars earlier in `run()` to prevent leakage to
                // grandchild processes. The struct fields were populated by clap from env/CLI
                // args before scrubbing, so they hold the correct values.
                if let Some(ref socket_path) = self.task_manager_socket {
                    let socket_str = socket_path.to_string_lossy().to_string();
                    tracing::info!(
                        socket_path = %socket_str,
                        "Linux sandbox: propagating AH_TASK_MANAGER_SOCKET to sandboxed process"
                    );
                    env_vars.retain(|(key, _)| key != "AH_TASK_MANAGER_SOCKET");
                    env_vars.push(("AH_TASK_MANAGER_SOCKET".to_string(), socket_str));
                }
                if let Some(ref session_id) = self.session_id {
                    env_vars.retain(|(key, _)| key != "AH_SESSION_ID");
                    env_vars.push(("AH_SESSION_ID".to_string(), session_id.clone()));
                }
                // The endpoint bound for *this* launch, re-added after the
                // allowlist for the same reason `AH_SESSION_ID` is: a value
                // inherited from an enclosing launch would name a socket scoped
                // to a different sub-session, so the allowlist dropping it and
                // this line replacing it is the behaviour that is wanted.
                // Without this line the sandboxed agent has no route to its
                // supervisor at all, because the supervisor pair is dropped too
                // — which is the defect
                // issue `2026-10-04-the-supervisor-channel-does-not-cross-the-sandbox-env-allowlist`, fixed in `2424814000`
                // recorded.
                env_vars.retain(|(key, _)| {
                    key != crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET
                });
                if let Some(endpoint) = supervisor_notify_endpoint.as_ref() {
                    env_vars.push((
                        crate::supervisor_notify::ENV_SUPERVISOR_NOTIFY_SOCKET.to_string(),
                        endpoint.socket_path().to_string_lossy().into_owned(),
                    ));
                }
                // The fork endpoint, re-added after the allowlist. It is not
                // on `SANDBOX_RUNTIME_PARENT_ENV_VARS`, so without this line a
                // sandboxed agent — which is what `ah claude`, `ah codex` and
                // `ah review` launch by default — has no route to its own
                // timeline at all, which is the measured defect
                // `crate::session_fork` records. THIS is the line
                // `session_forks_itself.rs`'s sandboxed cell kills; carrying
                // the endpoint's directory above is the other half (see its
                // own comment).
                env_vars.retain(|(key, _)| key != crate::session_fork::ENV_SESSION_FORK_SOCKET);
                if let Some(socket) = session_fork_socket.as_ref() {
                    env_vars.push((
                        crate::session_fork::ENV_SESSION_FORK_SOCKET.to_string(),
                        socket.to_string_lossy().into_owned(),
                    ));
                }

                let allow_network = extras_effective_allow_network;

                // EG1 production launch wiring: when the egress broker is armed
                // for this session, thread the resolver control channel into the
                // sandbox. `wire_resolver_control` binds the broker end into the
                // grant sink (so an approval opens egress live) and hands us the
                // resolver end fd, which `ProcessConfig::resolver_control_fd`
                // inherits into the in-netns filtering resolver (the guest never
                // holds it). Its presence also forces the deny-by-default dynamic
                // egress path so a grant has a resolver to widen. Unwired sessions
                // (the knob off, or a non-Linux/non-sandbox branch) stay
                // fail-closed — a grant reports it could not open egress rather
                // than falsely claiming it did.
                let resolver_control_fd =
                    _sudo_broker_guard.as_ref().and_then(|g| match g.wire_resolver_control() {
                        Ok(fd) => fd,
                        Err(e) => {
                            tracing::warn!(
                                error = %e,
                                "egress broker: failed to wire resolver control channel; grants \
                                 will fail closed"
                            );
                            None
                        }
                    });

                // EG3: a network-isolated agent still requires its model endpoint.
                // Give the namespace a slirp uplink guarded by the existing
                // deny-by-default firewall, admitting the LLM endpoint while all
                // other agent/tool traffic stays blocked. A third-party Extension or
                // runtime domain broker activates the same firewall for an
                // otherwise open-network launch.
                // An ACP launch runs a concrete agent behind its adapter; its
                // default endpoint is that agent's, not the generic `Acp`
                // fallback (which would allowlist OpenRouter and leave e.g.
                // `claude-code-acp` unable to resolve api.anthropic.com).
                let egress_agent =
                    egress_agent_software(agent_software, self.acp_agent_cmd.as_deref());
                // Remote LLM proxy: the relay runs in here with the agent, and
                // the proxy is where every LLM request goes, so it — not the
                // provider — is the LLM endpoint the allowlist admits: the
                // address the relay was told to dial when the relay command
                // was prepared above (decision Q93).
                let remote_route = self
                    .remote_llm_proxy
                    .as_ref()
                    .map(crate::agent::remote_llm_proxy::RemoteLlmProxyLaunch::linux_sandbox_route)
                    .transpose()?;
                let llm_egress_hosts = match &remote_route {
                    Some(route) => route.egress_hosts.clone(),
                    None => llm_endpoint_egress_hosts(
                        config.api_server.as_deref(),
                        &env_vars,
                        egress_agent,
                    ),
                };
                let egress_firewall_requested = !allow_network
                    || resolver_control_fd.is_some()
                    || !extras_egress_allowlist_hosts.is_empty();
                if egress_firewall_requested && llm_egress_hosts.is_empty() {
                    // Fail closed loudly: we could not determine where the agent's
                    // LLM lives, so the planner leaves a restricted namespace
                    // without an uplink unless another enforceable destination or
                    // the runtime broker is present.
                    tracing::warn!(
                        "egress firewall active but the agent's LLM endpoint host could not be \
                         determined; the sandboxed agent may be unable to reach its model"
                    );
                }
                // The proxy's address is admitted for the proxy's port only,
                // not every service of its host (Q93); an unrestricted
                // launch (`--allow-network`, no firewall) is not narrowed.
                let egress_port_restrictions = match &remote_route {
                    Some(route) if egress_firewall_requested => {
                        route.egress_port_restrictions.clone()
                    }
                    _ => Vec::new(),
                };
                let mut host_loopback_ports = match remote_route {
                    Some(route) => route.host_loopback_ports,
                    None => {
                        llm_endpoint_host_loopback_ports(config.api_server.as_deref(), &env_vars)
                    }
                };
                let egress_plan = sandbox_egress_plan(
                    allow_network,
                    resolver_control_fd.is_some(),
                    &extras_egress_allowlist_hosts,
                    &llm_egress_hosts,
                );
                if egress_firewall_requested {
                    tracing::info!(
                        llm_hosts = ?llm_egress_hosts,
                        extra_hosts = ?extras_egress_allowlist_hosts,
                        allowlist_hosts = ?egress_plan.allowlist_hosts,
                        allowlist_ips = ?egress_plan.allowlist_ips,
                        "EG3: base egress allowlist seeded with the agent's LLM endpoint"
                    );
                }
                // SDS5: the session's capability token crosses the env
                // allowlist explicitly, as `AH_SESSION_ID` does; the daemon's
                // token-only session listener is reachable only through the
                // slirp uplink, as a per-port exception. The main REST port
                // never is (its other routes take the tenant-zero path).
                let daemon_access = sandbox_daemon_session_access(
                    ah_proc_contain::server_secrets::var(
                        ah_rest_server::data_auth::SESSION_TOKEN_ENV,
                    )
                    .ok()
                    .as_deref(),
                    std::env::var(ah_rest_server::data_auth::SESSION_URL_ENV).ok().as_deref(),
                    egress_plan.allow_internet,
                );
                env_vars.retain(|(key, _)| {
                    key != ah_rest_server::data_auth::SESSION_TOKEN_ENV
                        && key != ah_rest_server::data_auth::SESSION_URL_ENV
                });
                // Necessary services (§7): the REST server is the session's
                // as its session listener, authenticated by the session's
                // own token; the main REST port stays closed.
                let sandbox_session_url = daemon_access
                    .env
                    .iter()
                    .find(|(key, _)| key == ah_rest_server::data_auth::SESSION_URL_ENV)
                    .map(|(_, value)| value.clone());
                use ah_rest_server::operation_execution::SDK_BASE_URL_ENV;
                let launch_sdk_base_url = env_vars
                    .iter()
                    .find(|(key, _)| key == SDK_BASE_URL_ENV)
                    .map(|(_, value)| value.clone())
                    .or_else(|| std::env::var(SDK_BASE_URL_ENV).ok());
                if let Some(base_url) = sandbox_sdk_base_url(
                    launch_sdk_base_url.as_deref(),
                    sandbox_session_url.as_deref(),
                ) {
                    env_vars.retain(|(key, _)| key != SDK_BASE_URL_ENV);
                    env_vars.push((SDK_BASE_URL_ENV.to_string(), base_url));
                }
                // Telemetry leaves only through the session listener (§7).
                crate::agent::necessary_services::carry_session_telemetry(
                    &mut env_vars,
                    sandbox_session_url.as_deref(),
                    |name| std::env::var(name).ok(),
                );
                env_vars.extend(daemon_access.env);
                if let Some(port) = daemon_access.host_loopback_port {
                    if !host_loopback_ports.contains(&port) {
                        host_loopback_ports.push(port);
                    }
                }
                // Necessary services (§7): the session's upstream LLM, as
                // the capture wrapper inside the sandbox dials its routes.
                let capture_route_ports = if capture_wrapped {
                    sandbox_capture_route_access(&mut full_cmd, egress_plan.allow_internet)
                } else {
                    Vec::new()
                };
                for port in capture_route_ports {
                    if !host_loopback_ports.contains(&port) {
                        host_loopback_ports.push(port);
                    }
                }
                // SDS10: the session's endpoint brokers run on the host's
                // loopback; each broker's port is a per-port exception through
                // the slirp uplink and its secret-free URL is rewritten to the
                // slirp host address. No other host port opens.
                let endpoint_access = crate::agent::endpoint_access::sandbox_endpoint_access(
                    std::env::vars(),
                    egress_plan.allow_internet.then_some(sandbox_core::SLIRP_HOST_ADDR),
                );
                env_vars.retain(|(key, _)| {
                    !crate::agent::endpoint_access::is_endpoint_url_variable(key)
                });
                for (variable, reason) in &endpoint_access.dropped {
                    tracing::warn!(
                        %variable,
                        reason,
                        "an authenticated endpoint is not reachable from this sandbox"
                    );
                }
                env_vars.extend(endpoint_access.env);
                for port in endpoint_access.host_loopback_ports {
                    if !host_loopback_ports.contains(&port) {
                        host_loopback_ports.push(port);
                    }
                }
                // Department SaaS Connectors M7d: the session's connector
                // egress broker listens on the host's loopback, and the
                // connectors' servers were given its address through the
                // uplink (`start_connector_broker`). Its port is this
                // session's exception alone, so another session's sandbox
                // cannot reach it; its proxy secret keeps every other local
                // process out. The SaaS hosts themselves are not added to
                // any allowlist (decision X): a direct call carries only the
                // placeholder.
                if let Some(port) = connector_broker_port {
                    if egress_plan.allow_internet {
                        if !host_loopback_ports.contains(&port) {
                            host_loopback_ports.push(port);
                        }
                    } else {
                        tracing::warn!(
                            port,
                            "the sandbox has no network uplink, so its connectors cannot reach \
                             the session's egress broker"
                        );
                    }
                }
                // Account Limits AL2c: the capture wrapper's limit-ingest
                // listener crosses the sandbox the same way, as a per-port
                // exception through the slirp uplink; the daemon database
                // stays hidden.
                if let Some(port) =
                    carry_limit_ingest_into_sandbox(&mut env_vars, egress_plan.allow_internet)
                {
                    if !host_loopback_ports.contains(&port) {
                        host_loopback_ports.push(port);
                    }
                }
                // Taken now, while the plan is whole: its allowlists are moved
                // into the process config below.
                let failure_context = sandbox_agent_execution_context(&egress_plan);
                // The spec allowlist's address ranges (the hosts are above).
                let spec_networks = self.spec_egress_networks(&extras_sandbox_posture)?;

                let process_config =
                    self.sandbox_process_config(sandbox_spec::AgentSandboxProcess {
                        command: full_cmd,
                        working_dir: config.working_dir.to_string_lossy().to_string(),
                        env: env_vars,
                        egress: egress_plan,
                        spec_networks: !spec_networks.is_empty(),
                        resolver_control_fd,
                    })?;

                // M-S4 (a)+(b): measure this sandbox from inside it, with the
                // agent's own final environment, before the agent runs in it.
                if let Some((state_dir, scratch)) = &safety_preflight {
                    let host_home =
                        ah_core::resolve_real_user_home().unwrap_or_else(|| PathBuf::from("/"));
                    let shell = PathBuf::from(
                        process_config
                            .env
                            .iter()
                            .find(|(key, _)| key == "SHELL")
                            .map(|(_, value)| value.clone())
                            .filter(|shell| Path::new(shell).is_absolute())
                            .unwrap_or_else(|| "/bin/sh".to_string()),
                    );
                    sandbox = record_safety_preflight(
                        sandbox,
                        &process_config,
                        state_dir,
                        scratch,
                        &host_home,
                        &shell,
                    )
                    .await;
                }

                sandbox = sandbox
                    .with_process_config(process_config)
                    .with_process_environment_policy(ProcessEnvironmentPolicy::Clear)
                    .with_host_loopback_ports(host_loopback_ports)
                    .with_egress_port_restrictions(egress_port_restrictions)
                    .with_egress_allowlist_networks(spec_networks);

                tracing::info!(
                    "Linux sandbox: starting sandboxed process execution (network_isolated={}, working_dir={:?})",
                    !allow_network,
                    config.working_dir
                );

                let observation =
                    self.session_id.as_ref().zip(report_store.as_ref()).map(|(id, dir)| {
                        crate::session_settle::sandbox_workload_observer(dir.clone(), id.clone())
                    });
                let observed_execution = observation.as_ref().zip(self.session_id.as_ref()).map(
                    |((observer, _), id)| {
                        (("AH_SESSION_ID".to_string(), id.clone()), observer.clone())
                    },
                );
                // The agent runs from here: the stop-signal handling of a row this
                // launch registered stops acting (no signal settles the row `stopped`
                // or ends the launch before its cleanup; `Self::run` settles it from
                // the result), and the launcher responds to a stop signal as it did
                // without that handling (the default action, or the arm's own forwarder).
                self.release_launch_stop_signals(true).await;
                launch_preparation.handoff();
                let exec_result = sandbox.exec_process_observed(observed_execution).await;
                if exec_result.is_err() {
                    if let Some(((_, started), id)) =
                        observation.as_ref().zip(self.session_id.as_ref())
                    {
                        if !started.load(std::sync::atomic::Ordering::SeqCst) {
                            if let Some(dir) = &report_store {
                                crate::session_settle::observe_agent_not_started(dir, id);
                            }
                        }
                    }
                }

                tracing::debug!(
                    "Linux sandbox: exec_process completed with result: {:?}",
                    exec_result.is_ok()
                );

                if let Err(err) = sandbox.stop() {
                    tracing::warn!(error = %err, "Sandbox stop cleanup encountered an error");
                }

                if let Err(err) = sandbox.cleanup().await {
                    tracing::warn!(error = %err, "Sandbox filesystem cleanup encountered an error");
                }

                // Clean up the prepared workspace after sandbox execution completes
                let workspace_cleanup = match prepared_workspace {
                    Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                    None => Ok(()),
                };

                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &config.home_dir,
                )
                .await;

                let exec_result = exec_result.with_context(|| failure_context);
                combine_agent_execution_and_workspace_cleanup(exec_result, workspace_cleanup)
            }

            #[cfg(target_os = "windows")]
            {
                // Windows sandbox: run the agent inside a Job Object container.
                // This mirrors the macOS/Linux paths by using prepare_launch() to
                // obtain the full command and environment, then delegating to the
                // Windows sandbox launcher instead of exec'ing directly.

                // Remote mode: the relay runs in the job object with the
                // interpose shim, whose network policy without
                // --allow-network admits the loopback only (decision Q97).
                // Refuse before the relay command is prepared.
                if self.remote_llm_proxy.is_some() {
                    if let Some(refusal) =
                        crate::agent::remote_llm_proxy::windows_job_object_refusal(
                            true,
                            extras_effective_allow_network,
                        )
                    {
                        anyhow::bail!(refusal);
                    }
                }

                tracing::debug!("Windows sandbox: preparing agent launch command");
                let (cmd, _, _shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config.clone(),
                    )
                    .await?;

                // Extract program and args
                let program = cmd.as_std().get_program().to_string_lossy().to_string();
                let args: Vec<String> =
                    cmd.as_std().get_args().map(|s| s.to_string_lossy().to_string()).collect();

                let mut full_cmd = vec![program.clone()];
                full_cmd.extend(args.clone());
                tracing::info!(
                    "Windows sandbox: prepared command: {} {}",
                    program,
                    ah_domain_types::redact_cli_args_for_diagnostics(&args).join(" ")
                );

                // Build environment block: start from current process env, then
                // overlay any env vars set by prepare_launch().
                let mut env_vars: Vec<(String, String)> = std::env::vars().collect();
                for (key, val) in cmd.as_std().get_envs() {
                    let key_str = key.to_string_lossy().to_string();
                    if let Some(val_str) = val {
                        // Remove any existing entry with the same key (case-insensitive on Windows)
                        env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(&key_str));
                        env_vars.push((key_str, val_str.to_string_lossy().to_string()));
                    } else {
                        // Variable was explicitly removed
                        env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(&key_str));
                    }
                }

                // Propagate critical internal env vars from parent (same as Linux path).
                // These may have been scrubbed from the process env earlier by
                // scrub_internal_env_vars(), so read from the clap-captured fields.
                if let Some(ref socket_path) = self.task_manager_socket {
                    let socket_str = socket_path.to_string_lossy().to_string();
                    tracing::info!(
                        socket_path = %socket_str,
                        "Windows sandbox: propagating AH_TASK_MANAGER_SOCKET to sandboxed process"
                    );
                    env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case("AH_TASK_MANAGER_SOCKET"));
                    env_vars.push(("AH_TASK_MANAGER_SOCKET".to_string(), socket_str));
                }
                if let Some(ref session_id) = self.session_id {
                    env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case("AH_SESSION_ID"));
                    env_vars.push(("AH_SESSION_ID".to_string(), session_id.clone()));
                }

                // ── Network isolation for the whole session tree ──────────
                //
                // `specs/Sandboxing/Local-Sandboxing-on-Windows.md` §6
                // requires the session get "no network capability unless
                // `--allow-network` is set", and §7.1 makes that the default
                // posture rather than an opt-in. §3/§4 name the Detours-based
                // interpose DLL as the primary enforcement mechanism for
                // filesystem, network and process APIs; the kernel-enforced
                // alternative in §18 (WFP filters keyed to a per-session
                // AppContainer SID) needs a privileged service that does not
                // exist yet — `ah_sandbox_windows::wfp::WfpRuleSet::install`
                // still returns `NotImplemented`.
                //
                // Injecting here — at the session boundary, rather than around
                // each terminal command — is what makes the guarantee hold:
                // the shim's `CreateProcessW` hook re-injects itself into every
                // descendant, so the agent, the shell it spawns and any helper
                // those spawn (e.g. `python3`, `curl`) all inherit the policy.
                //
                // The policy is `loopback_only` rather than `block_all` because
                // the sandboxed agent must still reach the loopback LLM proxy
                // (`--llm-api http://127.0.0.1:<port>`); §7.2 covers loopback
                // semantics separately from egress.
                //
                // This closes TODO(agent-harbor#windows-egress-posture): the
                // trust-tier posture computed above now reaches the Windows
                // sandbox instead of being dropped.
                let allow_network = extras_effective_allow_network;
                let sandbox_shim = crate::sandbox::find_sandbox_interpose_shim();

                // Launcher stubs (every `scoop` shim is a 32-bit `PE32`) cannot
                // take a 64-bit shim, and would then spawn the real agent
                // unhooked. Start the stub's target directly so the whole tree
                // stays injectable. No-op when the program is not a stub.
                if let Some((stub, target)) =
                    crate::sandbox::resolve_unhookable_launcher_stub(&mut full_cmd)
                {
                    tracing::info!(
                        target: "ah::sandbox::network",
                        stub = %stub,
                        resolved = %target,
                        "Windows sandbox: resolved launcher stub to its target so the \
                         interpose shim can be injected"
                    );
                }

                // A shim on disk is not enough: it must actually be loadable
                // into the child. Windows refuses to load a DLL into a process
                // of a different bitness, and the injection failure is SILENT —
                // the child just starts unhooked. Detect that before launching
                // so an unenforceable policy never masquerades as an enforced
                // one.
                let injection_blocker = full_cmd
                    .first()
                    .and_then(|program| crate::sandbox::sandbox_shim_injection_blocker(program));

                let interpose_dlls: Vec<std::path::PathBuf> = match sandbox_shim {
                    _ if injection_blocker.is_some() && !allow_network => {
                        let reason = injection_blocker.unwrap_or_default();
                        return Err(anyhow::anyhow!(
                            "network isolation is required for this session (--allow-network \
                             is false) but it cannot be enforced: {reason}\n\
                             Refusing to launch: proceeding would claim an isolation property \
                             the sandbox does not enforce.\n\
                             Workarounds: invoke the agent's real executable directly instead \
                             of a launcher stub, or pass --allow-network true to run without \
                             network isolation."
                        ));
                    }
                    Some(_) if injection_blocker.is_some() => {
                        // `--allow-network true`: there is no policy to
                        // enforce, so an un-injectable child is harmless.
                        tracing::debug!(
                            target: "ah::sandbox::network",
                            reason = %injection_blocker.unwrap_or_default(),
                            "Windows sandbox: skipping shim injection; --allow-network is true"
                        );
                        Vec::new()
                    }
                    Some(shim) => {
                        tracing::info!(
                            target: "ah::sandbox::network",
                            shim = %shim.display(),
                            allow_network = allow_network,
                            "Windows sandbox: injecting interpose shim to enforce network policy"
                        );

                        // An EMPTY `AH_SANDBOX_OVERLAY_DRIVE` is the shim's
                        // documented "sandboxed, but no filesystem
                        // redirection" mode: it is the variable
                        // `SandboxConfig::from_env` keys "am I sandboxed?" on,
                        // and leaving it empty brings up the network and
                        // process hooks while the path rewriter stays
                        // uninitialised (filesystem isolation on this path is
                        // owned by the workspace provider).
                        for key in [
                            "AH_SANDBOX_OVERLAY_DRIVE",
                            "AH_SANDBOX_NET_POLICY",
                            "AH_SANDBOX_SESSION_ID",
                        ] {
                            env_vars.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
                        }
                        env_vars.push(("AH_SANDBOX_OVERLAY_DRIVE".to_string(), String::new()));
                        env_vars.push((
                            "AH_SANDBOX_NET_POLICY".to_string(),
                            if allow_network {
                                "allow_all"
                            } else {
                                "loopback_only"
                            }
                            .to_string(),
                        ));
                        if let Some(ref session_id) = self.session_id {
                            env_vars
                                .push(("AH_SANDBOX_SESSION_ID".to_string(), session_id.clone()));
                        }

                        vec![shim]
                    }
                    None if !allow_network => {
                        // Network isolation was requested and cannot be
                        // enforced. Running anyway would advertise an
                        // isolation property the sandbox does not provide,
                        // which is a security hole rather than a degraded
                        // mode — so fail loud, exactly as the AgentHarborFS
                        // interpose path does when its shim is missing.
                        return Err(anyhow::anyhow!(
                            "network isolation is required for this session (--allow-network \
                             is false) but the sandbox interpose shim \
                             `ah_sandbox_interpose_shim.dll` was not found in target/release \
                             or target/debug, so outbound network access CANNOT be blocked.\n\
                             Refusing to launch: proceeding would claim an isolation property \
                             the sandbox does not enforce.\n\
                             Build it with: cargo build --release -p ah-sandbox-interpose-shim\n\
                             Or pass --allow-network true to run without network isolation."
                        ));
                    }
                    None => {
                        tracing::debug!(
                            target: "ah::sandbox::network",
                            "Windows sandbox: interpose shim not found; --allow-network is \
                             true so there is no network policy to enforce"
                        );
                        Vec::new()
                    }
                };

                tracing::info!(
                    "Windows sandbox: starting sandboxed process execution (working_dir={:?})",
                    config.working_dir
                );

                let interpose_dll_refs: Vec<&std::path::Path> =
                    interpose_dlls.iter().map(|p| p.as_path()).collect();

                // The agent-sandbox marker (SDS3, `specs/Encrypted-Chat-History-Database.md`
                // § "Who loads the daemon key"): a process in the sandbox
                // never tries to load the daemon key itself. Set last, so
                // nothing pushed above can unset it, mirroring the Linux
                // setup helper's placement.
                env_vars.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case(ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV)
                });
                env_vars.push((
                    ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV.to_string(),
                    ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV_VALUE.to_string(),
                ));

                // Local-Sandboxing-on-Windows.md § 5.3.1 (SEC-699).
                let hiding =
                    crate::agent::windows_state_hiding::prepare(&self.sandbox_settings, &config)
                        .await?;

                // The agent runs from here: the stop-signal handling of a row this
                // launch registered stops acting (no signal settles the row `stopped`
                // or ends the launch before its cleanup; `Self::run` settles it from
                // the result), and the launcher responds to a stop signal as it did
                // without that handling (the default action, or the arm's own forwarder).
                self.release_launch_stop_signals(true).await;
                launch_preparation.handoff();
                let exit_code = ah_sandbox_windows::run_in_job_object_with_dlls_hiding_state(
                    &full_cmd,
                    &config.working_dir,
                    &env_vars,
                    &interpose_dll_refs,
                    &hiding,
                )
                .map_err(|e| anyhow::anyhow!("Windows sandbox failed: {e}"))?;

                // Clean up the prepared workspace after sandbox execution completes
                let workspace_cleanup = match prepared_workspace {
                    Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                    None => Ok(()),
                };

                self.prune_agent_home_session_artifacts_after_supervised_run(
                    agent_software,
                    &config.home_dir,
                )
                .await;

                let execution = if exit_code == 0 {
                    tracing::info!("Windows sandbox: agent completed successfully");
                    Ok(())
                } else {
                    Err(anyhow::anyhow!(
                        "Sandboxed agent exited with code {exit_code}"
                    ))
                };
                combine_agent_execution_and_workspace_cleanup(execution, workspace_cleanup)
            }

            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
            {
                // FM-AREQ36, FM-AREQ37: this `exec` reaches no capture
                // wrapper, so a Manager-feed baseline would send its feed
                // turns to the model, and a normalized fork its own prefix.
                if let Some(flag) = self.required_proxy_stage_flag() {
                    anyhow::bail!(
                        "{flag} needs the capture proxy that runs the Manager's stage, which \
                         this platform's launch does not have"
                    );
                }
                tracing::warn!(
                    "Sandboxing is not supported on this platform. Running without sandbox."
                );
                agent.exec(config).await?;
                unreachable!("exec() should replace the current process")
            }
        } else {
            // When --with-desktop is set, we cannot use exec() because we need
            // the DesktopSessionLifecycle's Drop to run and clean up sway.
            // Instead, spawn the agent as a child process and wait for it.
            #[cfg(target_os = "linux")]
            if _desktop_lifecycle.is_some() {
                tracing::info!("Using spawn+wait path (desktop session requires cleanup on exit)");
                let agent_home_cleanup =
                    self.agent_home_session_cleanup_target(agent_software, &config.home_dir);
                let (mut command, _, shield_secrets_file) = self
                    .prepare_agent_command_with_optional_request_capture(
                        agent.as_ref(),
                        agent_software,
                        config,
                    )
                    .await?;
                // The desktop session's `envUnset` is never inherited.
                for name in &desktop_env_unset {
                    command.env_remove(name);
                }
                let mut wait = LaunchWait::prepare(self.adopted_session_row.as_ref()).await?;
                let mut child = wait.spawn(&mut command).await?;
                launch_preparation.handoff();
                let waited = wait.wait(&mut child).await?;
                // desktop_lifecycle drops here, killing sway
                drop(_desktop_lifecycle);
                // Clean up workspace if needed
                let workspace_cleanup = match prepared_workspace {
                    Some(workspace) => cleanup_prepared_workspace(&workspace).await,
                    None => Ok(()),
                };
                if let Some(home_dir) = agent_home_cleanup {
                    self.prune_agent_home_session_artifacts_after_supervised_run(
                        agent_software,
                        &home_dir,
                    )
                    .await;
                }
                Self::release_host_home_projections_of_this_process().await;
                // The child has exited; `process::exit` bypasses the Extensions
                // teardown guard's `Drop`, so tear down explicitly now (mirroring
                // the agent-home cleanup above) — a foreground desktop launch
                // leaves no materialized Extension artifacts behind.
                if let Some(guard) = extras_teardown_guard.as_mut() {
                    guard.teardown_now();
                }
                // Both exits below skip every `Drop`, the secrets file's guard
                // among them (as on the main spawn-wait-exit path).
                crate::agent_launchers::remove_before_exit(shield_secrets_file);
                let cleaned = match workspace_cleanup {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::error!(%error, "workspace cleanup remains retryable");
                        false
                    }
                };
                // Nothing after `process::exit` settles the row this launch
                // registered (see `Self::adopted_session_row`).
                waited.settle(self.adopted_session_row.as_ref()).await;
                if !cleaned {
                    std::process::exit(1);
                }
                waited.exit()
            }

            // When running inside a recorder (socket inherited via env var),
            // re-inject the session ID so the ACP-client forwarder registers
            // with the correct session.  scrub_internal_env_vars() removed it
            // earlier to prevent leakage to grandchildren, but exec() replaces
            // this process so the var only reaches the immediate child.
            if self.task_manager_socket.is_some() {
                if let Some(ref session_id) = self.session_id {
                    std::env::set_var("AH_SESSION_ID", session_id);
                }
            }
            self.exec_agent_with_optional_request_capture(
                agent.as_ref(),
                agent_software,
                config,
                extras_teardown_guard.take(),
                prepared_workspace.filter(is_launch_owned_git_worktree),
            )
            .await?;
            unreachable!("exec() should replace the current process")
        }
    }
}
