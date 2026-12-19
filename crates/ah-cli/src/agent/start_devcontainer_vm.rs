// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launches in a devcontainer or a VM: resolving their starting-point
//! images, running the agent in them, the VM session's daemon endpoints,
//! and the VM orchestrator.
//!
//! Moved out of `start.rs` unchanged to keep it within the repository's
//! file-size limit.

use super::*;

impl AgentStartArgs {
    /// Execute the agent inside a devcontainer sandbox.
    ///
    /// This method provides full container-based isolation for agent execution by:
    /// 1. Locating the `devcontainer.json` in the workspace (or its parent directories)
    /// 2. Starting the devcontainer via Docker or Podman
    /// 3. Bootstrapping the REST access point (`ah webui`) inside the container
    /// 4. Creating a task via the container's REST API
    /// 5. Polling task status until completion and streaming output
    ///
    /// The container's internal `StartingPointProvider` handles workspace management,
    /// so no remote provider bridging is needed. The host communicates with the
    /// containerized agent exclusively through the REST API on the forwarded port.
    ///
    /// See <https://containers.dev/implementors/json_reference/> for the devcontainer
    /// specification and `crates/ah-devcontainer/` for the lifecycle manager.
    pub(super) async fn run_in_devcontainer(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        emit_recorder_lifecycle: bool,
        daemon_context: Option<VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        // SC22 D4: the SC10 legacy dual-REST-hop devcontainer path
        // (host daemon → in-container `ah webui` → in-container
        // `POST /api/v1/agents/sessions`) and its
        // `AH_DEVCONTAINER_LEGACY_REST_HOP=1` opt-in have been removed
        // (the "one release" grace window from SC10 has expired). All
        // devcontainer dispatches now route through the unified
        // `POST /api/v1/vm-sessions/launch` pipeline that VMs use — the
        // in-container enrollment-daemon dials the host's fleet QUIC
        // port and the server dispatches `ExecuteAgent` over the
        // retained QUIC connection.
        self.run_in_devcontainer_via_unified_launcher(
            config,
            agent_software,
            emit_recorder_lifecycle,
            daemon_context,
        )
        .await
    }

    /// Run legacy agent implementations (not yet migrated to ah-agents).
    ///
    /// This function is intentionally kept and may not have any current call sites.
    /// It serves as a placeholder for legacy agents that have not yet been
    /// migrated to the unified `ah-agents` framework. For the migration status
    /// and implementation plan of these agents, see `AGENTS.md`.
    ///
    /// The `#[allow(dead_code)]` attribute is used here to avoid compiler
    /// warnings while the migration is in progress. Once all legacy agents are
    /// either fully migrated or definitively dropped, this function should be
    /// revisited and either implemented or removed.
    #[allow(dead_code)]
    pub(super) async fn run_legacy_agent(
        &self,
        agent_software: AgentSoftware,
    ) -> anyhow::Result<()> {
        match agent_software {
            AgentSoftware::Qwen => anyhow::bail!("Qwen agent is not yet implemented"),
            AgentSoftware::Goose => anyhow::bail!("Goose agent is not yet implemented"),
            _ => Ok(()),
        }
    }

    /// SC10: dispatch a `--sandbox-type devcontainer` invocation
    /// through the same unified `POST /api/v1/vm-sessions/launch`
    /// pipeline that `--sandbox-type vm` uses. The handler then drives
    /// the JWT mint + bootstrap-carrier stage + container boot +
    /// enrollment-await + `ExecuteAgent` dispatch identically — only
    /// the launcher implementation on the server side differs
    /// (`DevcontainerSessionLauncher` instead of
    /// `TartVmSessionLauncher`).
    ///
    /// This is the SC10 replacement for the pre-SC10
    /// [`Self::run_in_devcontainer`] dual-REST-hop path. SC22 D4 retired
    /// the legacy dual-REST-hop path entirely; the
    /// `AH_DEVCONTAINER_LEGACY_REST_HOP=1` env-var escape hatch is
    /// gone, all devcontainer dispatches now route through this method.
    ///
    /// Concretely: this method is a thin wrapper around
    /// [`Self::run_vm_task`] that overrides the
    /// `vm_orchestrator` token the launcher sees on the server side
    /// to `"devcontainer"`, so the routing launcher
    /// (`RoutingVmSessionLauncher`) dispatches to the Docker/Podman
    /// implementation rather than the VM one.
    pub(super) async fn run_in_devcontainer_via_unified_launcher(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        emit_recorder_lifecycle: bool,
        daemon_context: Option<VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        // The DB-backed recipe path owns the base-image choice. The legacy
        // launcher dispatches only a selected or newly materialized project
        // Layer-4 image, never a public devcontainer fallback.
        let (remote_credentials, starting_point_image, guest_relay) = self
            .prepare_guest_launch(agent_software, &config, || {
                self.resolve_devcontainer_starting_point_image(
                    &config.working_dir,
                    emit_recorder_lifecycle,
                )
            })
            .await?;

        let mut overridden = self.clone();
        overridden.vm_orchestrator = "devcontainer".to_string();

        tracing::info!(
            image = %starting_point_image.image_ref,
            starting_point_id = %starting_point_image.selection.starting_point_id,
            "SC10: dispatching devcontainer session via unified vm-sessions/launch"
        );

        // We don't need a `VmOrchestrator` here — the launcher on the
        // server side does the container boot. Pass a typed image
        // reference as the `vm_id` argument so the REST request body's
        // `vm_name` field carries the OCI reference.
        let vm_id: ah_vm::VmId = starting_point_image.image_ref.clone();
        let result = Self::run_vm_task(
            &vm_id,
            VmStartingPointLaunch {
                base_image: None,
                selection: Some(&starting_point_image.selection),
            },
            &config,
            agent_software,
            &overridden,
            Some(remote_credentials),
            daemon_context.as_ref(),
        )
        .await;
        // RLP-AREQ5: the guest's session is over, and so is its relay.
        if let Some(relay) = guest_relay {
            relay.shutdown().await;
        }
        result
    }

    pub(super) async fn resolve_devcontainer_starting_point_image(
        &self,
        working_dir: &Path,
        emit_recorder_lifecycle: bool,
    ) -> anyhow::Result<RemoteStartingPointImage> {
        let dirty = matches!(self.starting_point.as_ref(), Some(StartingPointMode::Dirty));
        let mode = if dirty { "dirty" } else { "clean" };
        let lifecycle = RecorderLifecycleSink::from_agent_args(self, emit_recorder_lifecycle);
        resolve_devcontainer_starting_point_image_with(
            self.from_snapshot.as_deref(),
            self.starting_point.as_ref(),
            {
                let start_dir = working_dir.to_path_buf();
                let lifecycle = lifecycle.clone();
                move |selection_mode| {
                    let lifecycle = lifecycle.clone();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::OciImage,
                            StartingPointExecutionEnvironmentKind::Devcontainer,
                        );
                        let selected = select_remote_starting_point_image(
                            &start_dir,
                            selection_mode,
                            runtime,
                            &["oci"],
                        )
                        .await?;
                        if let Some(selected) = selected.as_ref() {
                            let selection_mode =
                                starting_point_image_selection_mode_label(selection_mode);
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer {selection_mode} starting-point artifact selected: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                        }
                        Ok(selected)
                    }
                }
            },
            {
                let lifecycle = lifecycle.clone();
                move |id| {
                    let lifecycle = lifecycle.clone();
                    let id = id.to_string();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::OciImage,
                            StartingPointExecutionEnvironmentKind::Devcontainer,
                        );
                        let selected =
                            select_exact_remote_starting_point_image(&id, runtime, &["oci"])
                                .await?;
                        lifecycle
                            .log_remote_starting_point(format!(
                                "devcontainer specific starting-point artifact selected: {} ({})",
                                selected.image_ref,
                                selected.selection.starting_point_id
                            ))
                            .await;
                        Ok(selected)
                    }
                }
            },
            {
                let lifecycle = lifecycle.clone();
                move |image_ref: String| {
                    let lifecycle = lifecycle.clone();
                    async move {
                        let display_ref = image_ref.clone();
                        let available = tokio::task::spawn_blocking(move || {
                            let orch = ah_vm::backends::docker::DockerOrchestrator::detect()
                                .ok_or_else(|| {
                                    anyhow::anyhow!(
                                        "devcontainer starting-point image availability probe requires docker, podman, or nerdctl on PATH"
                                    )
                                })?;
                            orch.image_exists(&image_ref).map_err(anyhow::Error::from)
                        })
                        .await
                        .map_err(|err| {
                            anyhow::anyhow!(
                                "devcontainer starting-point image availability probe panicked: {err}"
                            )
                        })?
                        .with_context(|| {
                            format!(
                                "probe devcontainer starting-point image availability for {display_ref}"
                            )
                        })?;

                        if !available {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer starting-point artifact is stale in selected backend and will be ignored: {display_ref}"
                                ))
                                .await;
                        }
                        Ok(available)
                    }
                }
            },
            || {
                let start_dir = working_dir.to_path_buf();
                let lifecycle = lifecycle.clone();
                async move {
                    lifecycle
                        .log_remote_starting_point(format!(
                            "devcontainer {mode} starting-point materialization started"
                        ))
                        .await;
                    let result = tokio::task::spawn_blocking(move || {
                        materialize_devcontainer_starting_point_image(&start_dir, dirty)
                    })
                    .await
                    .map_err(|err| {
                        anyhow::anyhow!(
                            "{} devcontainer starting-point materialization task panicked: {err}",
                            if dirty { "dirty" } else { "clean" }
                        )
                    })?;
                    match result {
                        Ok(selected) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer {mode} starting-point materialization completed: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                            Ok(selected)
                        }
                        Err(err) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "devcontainer {mode} starting-point materialization failed: {err:#}"
                                ))
                                .await;
                            Err(err)
                        }
                    }
                }
            },
        )
        .await
    }

    pub(super) async fn resolve_vm_starting_point_image(
        &self,
        working_dir: &Path,
        emit_recorder_lifecycle: bool,
    ) -> anyhow::Result<Option<RemoteStartingPointImage>> {
        if !supports_legacy_linux_vm_starting_points(&self.vm_orchestrator, &self.vm_guest_os) {
            if let Some(snapshot) = self.from_snapshot.as_deref() {
                anyhow::bail!(
                    "remote VM --from-snapshot '{snapshot}' is not supported by the selected \
                     VM runtime; the legacy image resolver currently supports production-backed \
                     QEMU launches on Linux and explicit Tart Linux launches on macOS"
                );
            }
            if !matches!(
                self.starting_point.as_ref(),
                None | Some(StartingPointMode::Auto)
            ) {
                anyhow::bail!(
                    "the selected VM runtime does not support legacy image-backed starting \
                     points; use QEMU on Linux or explicit Tart with --vm-guest-os linux on \
                     macOS, or use the REST task-launch path for other image providers"
                );
            }
            return Ok(None);
        }
        let dirty = matches!(self.starting_point.as_ref(), Some(StartingPointMode::Dirty));
        let mode = if dirty { "dirty" } else { "clean" };
        let accepted_providers = legacy_linux_vm_starting_point_providers(&self.vm_orchestrator);
        anyhow::ensure!(
            !accepted_providers.is_empty(),
            "no production starting-point provider is configured for VM orchestrator '{}'",
            self.vm_orchestrator
        );
        let lifecycle = RecorderLifecycleSink::from_agent_args(self, emit_recorder_lifecycle);
        resolve_vm_starting_point_image_with(
            self.from_snapshot.as_deref(),
            self.starting_point.as_ref(),
            self.vm_name.as_deref(),
            {
                let start_dir = working_dir.to_path_buf();
                let lifecycle = lifecycle.clone();
                move |selection_mode| {
                    let lifecycle = lifecycle.clone();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::LocalVmImage,
                            StartingPointExecutionEnvironmentKind::LocalVm,
                        );
                        let selected = select_remote_starting_point_image(
                            &start_dir,
                            selection_mode,
                            runtime,
                            accepted_providers,
                        )
                        .await?;
                        if let Some(selected) = selected.as_ref() {
                            let selection_mode =
                                starting_point_image_selection_mode_label(selection_mode);
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "VM {selection_mode} starting-point artifact selected: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                        }
                        Ok(selected)
                    }
                }
            },
            {
                let lifecycle = lifecycle.clone();
                move |id| {
                    let lifecycle = lifecycle.clone();
                    let id = id.to_string();
                    async move {
                        let runtime = StartingPointRuntimeSelector::new(
                            StartingPointArtifactKind::LocalVmImage,
                            StartingPointExecutionEnvironmentKind::LocalVm,
                        );
                        let selected = select_exact_remote_starting_point_image(
                            &id,
                            runtime,
                            accepted_providers,
                        )
                        .await?;
                        lifecycle
                            .log_remote_starting_point(format!(
                                "VM specific starting-point artifact selected: {} ({})",
                                selected.image_ref,
                                selected.selection.starting_point_id
                            ))
                            .await;
                        Ok(selected)
                    }
                }
            },
            {
                let args = self.clone();
                let lifecycle = lifecycle.clone();
                move |image_ref: String| {
                    let args = args.clone();
                    let lifecycle = lifecycle.clone();
                    async move {
                        let display_ref = image_ref.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            let orch = args.create_vm_orchestrator()?;
                            match orch.image_digest(&image_ref) {
                                Ok(_digest) => Ok(true),
                                Err(ah_vm::VmError::NotFound(_)) => Ok(false),
                                Err(err) => Err(anyhow::anyhow!(err)),
                            }
                        })
                        .await
                        .map_err(|err| {
                            anyhow::anyhow!(
                                "VM starting-point image availability probe panicked: {err}"
                            )
                        })?;

                        match result {
                            Ok(true) => Ok(true),
                            Ok(false) => {
                                lifecycle
                                    .log_remote_starting_point(format!(
                                        "VM starting-point artifact is stale in selected backend and will be ignored: {display_ref}"
                                    ))
                                    .await;
                                Ok(false)
                            }
                            Err(err) => Err(err).with_context(|| {
                                format!(
                                    "probe VM starting-point image availability for {display_ref}"
                                )
                            }),
                        }
                    }
                }
            },
            || {
                let start_dir = working_dir.to_path_buf();
                let args = self.clone();
                let lifecycle = lifecycle.clone();
                async move {
                    lifecycle
                        .log_remote_starting_point(format!(
                            "VM {mode} starting-point materialization started"
                        ))
                        .await;
                    let result = tokio::task::spawn_blocking(move || {
                        let orch = args.create_vm_orchestrator()?;
                        let backend = Some(orch.id().to_string());
                        let orch: Arc<dyn VmOrchestrator> = orch.into();
                        materialize_vm_starting_point_image(&start_dir, orch, backend, dirty)
                    })
                    .await
                    .map_err(|err| {
                        anyhow::anyhow!(
                            "{} VM starting-point materialization task panicked: {err}",
                            if dirty { "dirty" } else { "clean" }
                        )
                    })?;
                    match result {
                        Ok(selected) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "VM {mode} starting-point materialization completed: {} ({})",
                                    selected.image_ref,
                                    selected.selection.starting_point_id
                                ))
                                .await;
                            Ok(selected)
                        }
                        Err(err) => {
                            lifecycle
                                .log_remote_starting_point(format!(
                                    "VM {mode} starting-point materialization failed: {err:#}"
                                ))
                                .await;
                            Err(err)
                        }
                    }
                }
            },
        )
        .await
    }

    /// Run the agent inside a virtual machine using the VM orchestrator.
    ///
    /// This method follows the same pattern as [`run_in_devcontainer`] but uses
    /// a [`VmOrchestrator`] backend instead of Docker/Podman. The flow is:
    ///
    /// 1. Detect or create the VM orchestrator backend.
    /// 2. Get an existing VM (by name) or create a temporary one.
    /// 3. Ensure the VM is running.
    /// 4. Bootstrap the REST access point inside the VM.
    /// 5. Create a task via the VM's REST API.
    /// 6. Stream output until the task completes.
    /// 7. Clean up the temporary VM if one was created.
    ///
    /// The VM's internal `StartingPointProvider` and `FsSnapshotProvider` handle
    /// workspace management, just like the devcontainer path.
    ///
    /// # References
    ///
    /// - VM Orchestration spec:
    ///   [VM-Orchestration-Overview.md](https://github.com/agent-harbor/agent-harbor/blob/main/specs/VM-Orchestration/VM-Orchestration-Overview.md)
    /// - Devcontainer sandbox (analogous pattern): [`run_in_devcontainer`]
    pub(super) async fn run_in_vm(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        emit_recorder_lifecycle: bool,
        daemon_context: Option<VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        let requires_starting_point_image =
            supports_legacy_linux_vm_starting_points(&self.vm_orchestrator, &self.vm_guest_os);
        let (remote_credentials, starting_point_image, guest_relay) = self
            .prepare_guest_launch(agent_software, &config, || {
                self.resolve_vm_starting_point_image(&config.working_dir, emit_recorder_lifecycle)
            })
            .await?;
        // RLP-AREQ5: a remote-mode guest relay serves the session until every
        // path of the launch has finished with the VM, then stops.
        let result = self
            .run_in_vm_prepared(
                config,
                agent_software,
                daemon_context,
                requires_starting_point_image,
                remote_credentials,
                starting_point_image,
            )
            .await;
        if let Some(relay) = guest_relay {
            relay.shutdown().await;
        }
        result
    }

    /// [`Self::run_in_vm`] once the session's scoped credential payload and
    /// its starting-point image are prepared.
    pub(super) async fn run_in_vm_prepared(
        &self,
        config: AgentLaunchConfig,
        agent_software: AgentSoftware,
        daemon_context: Option<VmSessionDaemonContext>,
        requires_starting_point_image: bool,
        remote_credentials: (Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>),
        starting_point_image: Option<RemoteStartingPointImage>,
    ) -> anyhow::Result<()> {
        // The LR3 daemon endpoint owns bootstrap staging and VM boot. For a
        // daemon-backed temporary VM, pass a stable executor identity plus the
        // base image separately so the guest enrolls under the same id the
        // REST handler polls, while the backend boots from the Layer-4
        // starting-point image.
        if self.vm_name.is_none()
            && Self::discover_daemon_endpoints_for_vm_session(daemon_context.as_ref())
                .await
                .is_some()
        {
            let vm_id = format!("ah-agent-{}", uuid::Uuid::new_v4().as_simple());
            let starting_point = if let Some(starting_point_image) = starting_point_image.as_ref() {
                tracing::info!(
                    vm_id = %vm_id,
                    base_image = %starting_point_image.image_ref,
                    starting_point_id = %starting_point_image.selection.starting_point_id,
                    "LR3: delegating temporary VM creation to daemon vm-sessions/launch"
                );
                VmStartingPointLaunch {
                    base_image: Some(starting_point_image.image_ref.as_str()),
                    selection: Some(&starting_point_image.selection),
                }
            } else {
                anyhow::ensure!(
                    !requires_starting_point_image,
                    "temporary Linux local-VM launch did not resolve an image-backed Layer-4 starting point"
                );
                VmStartingPointLaunch::default()
            };
            return Self::run_vm_task(
                &vm_id,
                starting_point,
                &config,
                agent_software,
                self,
                Some(remote_credentials),
                daemon_context.as_ref(),
            )
            .await;
        }

        // Steps 1+2: Construct the VM orchestrator and get/create the VM.
        //
        // SC13 cloud orchestrators use a `reqwest::blocking` client, which
        // panics if it is constructed, used, or dropped inside a tokio
        // async context ("Cannot drop a runtime in a context where blocking
        // is not allowed"). Run the entire synchronous orchestrator
        // interaction on a blocking thread via `spawn_blocking`, so the
        // blocking client both lives and dies off the async runtime. The
        // orchestrator is intentionally not returned (it would be dropped on
        // the async thread); temporary-VM teardown reconstructs it below.
        let (vm_id, is_temporary, orchestrator_id) = {
            let args = self.clone();
            let starting_point_image = starting_point_image.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<(String, bool, String)> {
                let orchestrator = args.create_vm_orchestrator()?;
                let orchestrator_id = orchestrator.id().to_string();
                tracing::info!(
                    orchestrator_id = orchestrator.id(),
                    orchestrator_name = orchestrator.name(),
                    "using VM orchestrator"
                );

                // Credentials are no longer wired via host-mounted `--dir`
                // shares (the M4–M6 cred-mount transport was retired in LR4);
                // per-session secrets land via the enrollment-channel
                // `LaunchSession` payload instead.
                if let Some(ref name) = args.vm_name {
                    let vm_info = orchestrator
                        .get_vm(name)
                        .map_err(|e| anyhow::anyhow!("failed to find VM '{}': {}", name, e))?;
                    tracing::info!(
                        vm_id = %vm_info.id,
                        vm_state = %vm_info.state,
                        "using existing VM"
                    );
                    if vm_info.state != VmState::Running {
                        tracing::info!(vm_id = %name, "starting stopped VM");
                        orchestrator
                            .start_vm(name)
                            .map_err(|e| anyhow::anyhow!("failed to start VM '{}': {}", name, e))?;
                    }
                    Ok((name.clone(), false, orchestrator_id))
                } else {
                    let vm_name = format!("ah-agent-{}", uuid::Uuid::new_v4().as_simple());
                    tracing::info!(vm_name = %vm_name, "creating temporary VM");
                    let image = match starting_point_image.as_ref() {
                        Some(starting_point) => starting_point.image_ref.as_str(),
                        None if requires_starting_point_image => {
                            anyhow::bail!(
                                "temporary Linux local-VM launch did not resolve an image-backed Layer-4 starting point"
                            )
                        }
                        None => "default",
                    };
                    let opts = VmCreateOptions {
                        name: Some(&vm_name),
                        image,
                        cpus: None,
                        memory_mb: None,
                        disk_gb: None,
                        mounts: vec![],
                        ssh_user: None,
                        cloud_init: None,
                    };
                    let id = orchestrator
                        .create_vm(&opts)
                        .map_err(|e| anyhow::anyhow!("failed to create temporary VM: {}", e))?;
                    orchestrator.start_vm(&id).map_err(|e| {
                        anyhow::anyhow!("failed to start temporary VM '{}': {}", id, e)
                    })?;
                    tracing::info!(vm_id = %id, "temporary VM created and started");
                    Ok((id, true, orchestrator_id))
                }
            })
            .await
            .map_err(|e| anyhow::anyhow!("VM orchestrator task panicked: {e}"))??
        };

        if is_temporary {
            spawn_temporary_vm_cleanup_watchdog(&vm_id, &orchestrator_id);
        }

        // Run the main VM execution flow, capturing any error so we can
        // clean up the temporary VM regardless of success or failure.
        let result = Self::run_vm_task(
            &vm_id,
            VmStartingPointLaunch {
                base_image: None,
                selection: starting_point_image.as_ref().map(|selected| &selected.selection),
            },
            &config,
            agent_software,
            self,
            Some(remote_credentials),
            daemon_context.as_ref(),
        )
        .await;

        // Step 6: Clean up the temporary VM if we created one. Cloud
        // orchestrator teardown is also blocking, so reconstruct the
        // orchestrator and delete the VM on a blocking thread.
        if is_temporary {
            let args = self.clone();
            let vid = vm_id.clone();
            let _ = tokio::task::spawn_blocking(move || match args.create_vm_orchestrator() {
                Ok(orch) => cleanup_temporary_vm(&*orch, &vid),
                Err(e) => {
                    tracing::warn!(error = %e, vm_id = %vid, "cleanup: could not construct orchestrator")
                }
            })
            .await;
        } else {
            tracing::info!(
                vm_id = %vm_id,
                "leaving named VM running after task completion"
            );
        }

        result
    }

    /// Execute the agent inside the VM.
    ///
    /// Default path (LR3): discover the local daemon's REST port and
    /// POST to `POST /api/v1/vm-sessions/launch`. The daemon process
    /// holds the live `BootstrapTokenIssuer` + `ExecutorPresenceRegistry`
    /// and the wired `VmSessionLauncher` (the CLI installs the launcher
    /// at `ah server start` time), so the mint + boot + await chain
    /// resolves correctly across the CLI/daemon process boundary.
    ///
    /// Fallback path (LR2): when daemon discovery fails (no daemon, no
    /// pid file, or the LR3 endpoint is unavailable), the runner falls
    /// back to the in-process LR2 `run_session_via_enrolled_vm` flow.
    /// Because the LR2 flow uses an ephemeral registry, this fallback
    /// will time out at the await step — but the user gets a clear
    /// error pointing at the daemon-discovery failure rather than a
    /// silent stub.
    ///
    pub(super) async fn run_vm_task(
        vm_id: &ah_vm::VmId,
        starting_point: VmStartingPointLaunch<'_>,
        config: &AgentLaunchConfig,
        agent_software: AgentSoftware,
        args: &AgentStartArgs,
        remote_credentials: Option<(Vec<AgentCredentialFile>, Vec<AgentCredentialEnv>)>,
        daemon_context: Option<&VmSessionDaemonContext>,
    ) -> anyhow::Result<()> {
        // LR3: try the daemon's REST endpoint first.  If we can discover
        // the daemon and POST to it, the response carries the verdict
        // (`ready` | `timeout` | `error`) and we return accordingly.
        if let Some(endpoints) =
            Self::discover_daemon_endpoints_for_vm_session(daemon_context).await
        {
            let base_url = endpoints.base_url;
            tracing::info!(
                vm_id = %vm_id,
                daemon = %base_url,
                "LR3: launching VM session via daemon REST endpoint"
            );
            let agent_label = agent_software.to_string().to_ascii_lowercase();
            let image_workdir_owned = match args.sandbox_kind() {
                ah_domain_types::sandbox::SandboxKind::Devcontainer => {
                    args.devcontainer_image_workdir(vm_id)
                }
                ah_domain_types::sandbox::SandboxKind::Vm => {
                    args.vm_recipe_guest_workdir(&config.working_dir)
                }
                ah_domain_types::sandbox::SandboxKind::Disabled
                | ah_domain_types::sandbox::SandboxKind::Local => None,
            };
            let cwd_owned = args.cwd_for_vm_session_rest(image_workdir_owned.as_deref());
            let mut runtime_env = args.vm_session_runtime_env(&config.working_dir);
            // EX4/D6: deliver the effective Extension set into the remote executor.
            // The non-secret, per-agent-translated skill/MCP bundle rides in
            // `AH_EXTRAS_BUNDLE_BASE64` (relayed as `docker run --env` via the
            // launcher's `runtime_env` loop); the in-container agent-launch hook
            // (`install_remote_extras_bundle`) materializes it into the agent
            // HOME. Credentials ride the vault sync, not the bundle. Fail-closed
            // (before the executor boots) on a withheld/revoked/unresolvable
            // Extension or an EX7 confinement violation.
            if let Some((key, value)) = args.remote_extras_bundle_env(agent_software)? {
                runtime_env.insert(key, value);
            }
            let (credential_files, credential_env) = match remote_credentials {
                Some(remote_credentials) => remote_credentials,
                None => Self::checked_remote_credentials_for_config(agent_software, config).await?,
            };
            let remote_model = Self::remote_model_for_config(agent_software, config).await?;
            let acp_agent_cmd_fallback =
                config.acp_stdio_command.as_ref().map(|command| command.to_command_string());
            let acp_agent_cmd = args.acp_agent_cmd.as_deref().or(acp_agent_cmd_fallback.as_deref());
            let output_files = args.collect_output_files_as_wire_paths()?;
            tracing::info!(
                vm_id = %vm_id,
                agent = %agent_label,
                credential_file_count = credential_files.len(),
                credential_env_count = credential_env.len(),
                model_selected = remote_model.is_some(),
                output_file_count = output_files.len(),
                "LR3: prepared scoped credential payload for remote session"
            );
            // SC6 / SC3: when the operator points the launcher at a
            // non-loopback REST URL via `AH_VM_SESSION_LAUNCH_URL`
            // (typically the Tart bridge IP for the in-VM daemon to dial
            // back), also pick up `AH_FLEET_URL` so the in-VM daemon
            // dials the fleet QUIC port (separate UDP port in the
            // consolidated `ah server start` topology) instead of the
            // REST port. Empty/unset leaves the server-side fallback to
            // the legacy co-located behaviour.
            let fleet_url = std::env::var("AH_FLEET_URL").ok().or(endpoints.fleet_url);
            if fleet_url.is_none() && endpoints.fleet_required {
                return Err(anyhow::anyhow!(
                    "VM/devcontainer session launch requires the daemon's fleet QUIC endpoint, \
                     but the running daemon did not advertise one. Start Agent Harbor with \
                     `ah server start` without `--no-access-point-loop`, or set AH_FLEET_URL \
                     to the fleet QUIC URL."
                ));
            }
            let guest_server_url = std::env::var("AH_VM_SESSION_GUEST_SERVER_URL")
                .ok()
                .map(Ok)
                .unwrap_or_else(|| guest_callback_url_for_vm_session(&base_url, args))?;
            let guest_fleet_url = std::env::var("AH_VM_SESSION_GUEST_FLEET_URL")
                .ok()
                .map(Some)
                .map(Ok)
                .unwrap_or_else(|| {
                    fleet_url
                        .as_deref()
                        .map(|url| guest_callback_url_for_vm_session(url, args))
                        .transpose()
                })?;
            // Optional escape hatches for tests and non-local
            // deployments. When omitted, the REST launch handler uses
            // the default fleet tenant so local VM/devcontainer
            // sessions enroll without requiring caller-side env vars.
            let tenant_id_env = std::env::var("AH_VM_SESSION_TENANT_ID").ok();
            let project_id_env = std::env::var("AH_VM_SESSION_PROJECT_ID").ok();
            let task_label = remote_session_task_label_from_env();
            let task_id_env = std::env::var("AH_TASK_ID").ok();
            let (task_id, parent_session_id) =
                vm_session_owner_ids(task_id_env.as_deref(), args.session_id.as_deref());
            let req = vm_provisioning::VmSessionLaunchRestRequest {
                vm_orchestrator: &args.vm_orchestrator,
                vm_name: vm_id,
                // Only an explicit `--allow-kvm` is a request about the guest.
                allow_kvm: args.sandbox_overrides.allow_kvm,
                base_image: starting_point.base_image,
                starting_point_selection: starting_point.selection,
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                agent: &agent_label,
                prompt: remote_session_prompt(config, args),
                task_label: task_label.as_deref(),
                cwd: cwd_owned.as_deref(),
                model: remote_model.as_deref(),
                acp_agent_cmd,
                fs_snapshots: Some(args.fs_snapshots.as_config_str()),
                owner_rest_base_url: Some(&base_url),
                server_url: &guest_server_url,
                fleet_url: guest_fleet_url.as_deref(),
                server_ca_pin_sha256: "",
                task_id,
                parent_session_id,
                org_id: tenant_id_env.as_deref(),
                project_id: project_id_env.as_deref(),
                enrollment_timeout_ms: std::env::var("AH_VM_ENROLLMENT_TIMEOUT_MS")
                    .ok()
                    .and_then(|s| s.parse::<u64>().ok()),
                credential_files,
                credential_env,
                runtime_env,
                output_files,
            };
            let response = vm_provisioning::launch_vm_session_via_rest(&base_url, &req).await?;
            args.persist_vm_session_launch_output_files(&response).await?;
            match response.status.as_str() {
                "ready" => {
                    // Pre-SC7 server: the enrollment succeeded but the
                    // handler returned before dispatching ExecuteAgent.
                    // Treat as success — the operator is on an older
                    // daemon that doesn't yet stream agent output back.
                    tracing::info!(
                        vm_id = %vm_id,
                        session_id = %response.session_id,
                        executor_id = %response.executor_id,
                        bootstrap_jti = %response.bootstrap_jti,
                        "LR3: VM enrolled and session ready (pre-SC7 daemon — no agent output streamed)"
                    );
                    return Ok(());
                }
                "agent_exited" => {
                    // SC7: the daemon dispatched ExecuteAgent over the
                    // in-VM pull-RPC channel and the agent process ran
                    // to completion. Relay the captured streams to the
                    // user's terminal and exit with the agent's status.
                    tracing::info!(
                        vm_id = %vm_id,
                        session_id = %response.session_id,
                        executor_id = %response.executor_id,
                        bootstrap_jti = %response.bootstrap_jti,
                        exit_code = ?response.exit_code,
                        "SC8: VM agent run completed; relaying captured streams + host SSE replay"
                    );
                    if let Some(stdout) = response.stdout.as_deref() {
                        if !stdout.is_empty() {
                            // CLI relay of the in-VM agent's captured stdout
                            // is user-facing terminal output, not structured logging.
                            write_text_with_trailing_newline(
                                std::io::stdout().lock(),
                                stdout,
                                "failed to write VM agent stdout",
                            )?;
                        }
                    }
                    if let Some(stderr) = response.stderr.as_deref() {
                        if !stderr.is_empty() {
                            write_text_with_trailing_newline(
                                std::io::stderr().lock(),
                                stderr,
                                "failed to write VM agent stderr",
                            )?;
                        }
                    }
                    // SC8: the in-VM recorder has streamed AHR records to
                    // the host's `recording/append` endpoint. Subscribe
                    // to the host's session-events SSE so any AgentEvent
                    // payloads recorded inside the VM render here exactly
                    // like a local session. The endpoint reconstructs
                    // events from the AHR file even after the recorder
                    // has finished streaming, so this works whether the
                    // CLI subscribes during or after the agent run.
                    if let Err(err) =
                        render_host_sse_session_events(&base_url, &response.session_id).await
                    {
                        tracing::warn!(
                            session_id = %response.session_id,
                            error = %err,
                            "SC8: failed to render host SSE for VM session (recording was still uploaded)"
                        );
                    }

                    let code = response.exit_code.unwrap_or(0);
                    if code == 0 {
                        return Ok(());
                    }
                    // Non-zero exit: surface as a process exit with the
                    // same code so shell-pipelines see the agent's
                    // verdict verbatim.
                    std::process::exit(code);
                }
                "timeout" => {
                    return Err(anyhow::anyhow!(
                        "VM '{}' did not enroll within timeout: {}",
                        vm_id,
                        response.detail
                    ));
                }
                "error" => {
                    // SC7: the dispatch path may also return error
                    // here with captured stderr; surface it so the
                    // user sees the agent diagnostic even on failure.
                    if let Some(stderr) = response.stderr.as_deref() {
                        if !stderr.is_empty() {
                            write_text_with_trailing_newline(
                                std::io::stderr().lock(),
                                stderr,
                                "failed to write VM agent error stderr",
                            )?;
                        }
                    }
                    return Err(anyhow::anyhow!(
                        "VM session launch failed for '{}': {}",
                        vm_id,
                        response.detail
                    ));
                }
                other => {
                    return Err(anyhow::anyhow!(
                        "vm-sessions/launch returned unexpected status '{}' for vm '{}'",
                        other,
                        vm_id
                    ));
                }
            }
        }

        args.validate_lr2_fallback_supported()?;

        // LR2 fallback path — no daemon URL available.  Stage in-process
        // and surface a clear error if the synthetic registry doesn't
        // see an enrollment (the in-VM daemon's enrollment lands in
        // the daemon's registry, not the in-process one).
        tracing::warn!(
            vm_id = %vm_id,
            "LR3: daemon REST endpoint not discoverable; falling back to LR2 in-process flow \
             (this will time out at the await-enrollment step unless a test injects handles)"
        );
        let cfg = vm_provisioning::VmSessionLaunchConfig::new(
            args.vm_orchestrator.clone(),
            vm_id.clone(),
            agent_software,
        )
        .with_agent_args(args.clone());
        let _status = vm_provisioning::run_session_via_enrolled_vm(cfg).await?;
        Ok(())
    }

    pub(super) fn validate_lr2_fallback_supported(&self) -> anyhow::Result<()> {
        if self.sandbox_kind() == ah_domain_types::sandbox::SandboxKind::Devcontainer
            || matches!(
                self.vm_orchestrator.as_str(),
                "devcontainer" | "docker" | "podman"
            )
        {
            anyhow::bail!(
                "devcontainer session launch requires the daemon REST \
                 /api/v1/vm-sessions/launch endpoint; the in-process LR2 VM fallback \
                 cannot boot devcontainers. Restart the Agent Harbor daemon/server and retry."
            );
        }
        if self.sandbox_kind() == ah_domain_types::sandbox::SandboxKind::Vm
            && (matches!(
                self.vm_orchestrator.as_str(),
                "qemu" | "lima" | "hyperv" | "virtualbox"
            ) || (cfg!(target_os = "linux") && self.vm_orchestrator == "auto"))
        {
            anyhow::bail!(
                "VM session launch with --vm-orchestrator {} requires the daemon REST \
                 /api/v1/vm-sessions/launch endpoint; the in-process LR2 fallback \
                 cannot boot this VM backend. Restart the Agent Harbor daemon/server and retry.",
                self.vm_orchestrator
            );
        }
        Ok(())
    }

    /// LR3 helper: discover the local AH daemon's REST and fleet endpoints so
    /// `run_vm_task` can POST `vm-sessions/launch` against it. Returns
    /// `None` when the daemon isn't running and can't be auto-spawned,
    /// when it was started with `--no-rest`, or when the
    /// `AH_VM_SESSION_LAUNCH_URL` override is unset and discovery fails.
    ///
    /// `AH_VM_SESSION_LAUNCH_URL` lets tests point the CLI at an
    /// in-process REST server without depending on the per-user
    /// `current_port()` discovery path.
    pub(super) async fn discover_daemon_endpoints_for_vm_session(
        daemon_context: Option<&VmSessionDaemonContext>,
    ) -> Option<VmSessionDaemonEndpoints> {
        if let Ok(override_url) = std::env::var("AH_VM_SESSION_LAUNCH_URL") {
            let trimmed = override_url.trim();
            if !trimmed.is_empty() {
                return Some(VmSessionDaemonEndpoints {
                    base_url: trimmed.to_string(),
                    fleet_url: std::env::var("AH_FLEET_URL").ok(),
                    // Tests and non-local deployments that override
                    // the launch URL may intentionally use a
                    // pre-SC3/co-located endpoint. Do not enforce
                    // local PID-file fleet discovery in that mode.
                    fleet_required: false,
                });
            }
        }
        match Self::ensure_vm_session_daemon_endpoints(daemon_context).await {
            Ok(endpoints) => Some(endpoints),
            Err(err) => {
                tracing::debug!(
                    error = ?err,
                    "LR3: fleet-capable local daemon unavailable for vm-sessions/launch"
                );
                None
            }
        }
    }

    pub(super) async fn ensure_vm_session_daemon_endpoints(
        daemon_context: Option<&VmSessionDaemonContext>,
    ) -> anyhow::Result<VmSessionDaemonEndpoints> {
        // The daemon's own identity rule.
        let executable =
            crate::daemon::identity_executable().context("locating current ah executable")?;
        let log_file = ah_logging::daemon_log_path();
        if let Some(parent) = log_file.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating daemon log directory {}", parent.display()))?;
        }

        let captured_context;
        let daemon_context = match daemon_context {
            Some(daemon_context) => daemon_context,
            None => {
                captured_context = vm_session_daemon_context_from_current_env();
                &captured_context
            }
        };
        let opts = vm_session_daemon_options_for(
            executable,
            log_file,
            daemon_context.pid_file_path.clone(),
            daemon_context.control_sock_path.clone(),
            daemon_context.spawn_env.clone(),
        );

        match ensure_vm_session_daemon_endpoints_once(opts.clone()).await {
            Ok(endpoints) => Ok(endpoints),
            Err(first_error) => {
                tracing::warn!(
                    error = %first_error,
                    "local Agent Harbor daemon is incompatible with VM session launch; restarting once"
                );
                restart_vm_session_daemon_from_pid_file(
                    &opts.pid_file_path,
                    &opts.control_sock_path,
                )
                .await
                .context("restarting incompatible local Agent Harbor daemon")?;
                ensure_vm_session_daemon_endpoints_once(opts)
                    .await
                    .with_context(|| {
                        format!(
                            "local Agent Harbor daemon remained incompatible with VM session launch after restart; \
                             first validation failure: {first_error:#}"
                        )
                    })
            }
        }
    }

    /// Create a VM orchestrator backend based on the `--vm-orchestrator` flag.
    ///
    /// When set to `"auto"`, the method tries available backends in order of
    /// preference for the current platform:
    /// - macOS: Lima
    /// - Linux: QEMU/KVM for Linux guests
    /// - Windows: (Hyper-V -- not yet implemented)
    ///
    /// When a specific backend is named (`"lima"`, `"qemu"`, etc.), only that
    /// backend is tried.
    ///
    /// # Errors
    ///
    /// Returns an error if no suitable orchestrator is available on this system,
    /// or if the requested backend is not yet implemented.
    pub fn create_vm_orchestrator(&self) -> anyhow::Result<Box<dyn VmOrchestrator>> {
        // Resolve the requested guest OS. `auto` means "natural guest for the
        // host" — macOS on macOS, linux elsewhere. This lets auto-detection
        // prefer Tart (the only macOS-guest orchestrator today) on macOS
        // hosts without forcing every caller to pass `--vm-guest-os macos`.
        let requested_guest = self.vm_guest_os.as_str();
        let effective_guest: &str = match requested_guest {
            "auto" => {
                if cfg!(target_os = "macos") {
                    "macos"
                } else {
                    "linux"
                }
            }
            other => other,
        };

        match self.vm_orchestrator.as_str() {
            "auto" => {
                // Try backends in platform-preference order, biased by the
                // requested guest OS.
                #[cfg(target_os = "macos")]
                {
                    // For macOS guests, prefer Tart (per Dev-VM-Sessions.md).
                    if effective_guest == "macos" {
                        if let Ok(tart) = ah_vm::backends::tart::TartOrchestrator::new_macos() {
                            if tart.is_available() {
                                tracing::info!("auto-detected Tart VM orchestrator (macOS guest)");
                                return Ok(Box::new(tart));
                            }
                        }
                    }
                    // For Linux guests, Lima is the natural choice on macOS.
                    if effective_guest == "linux" {
                        if let Ok(lima) = ah_vm::backends::lima::LimaOrchestrator::new() {
                            if lima.is_available() {
                                tracing::info!("auto-detected Lima VM orchestrator (Linux guest)");
                                return Ok(Box::new(lima));
                            }
                        }
                        // Tart also supports Linux-ARM guests as a fallback.
                        if let Ok(tart) = ah_vm::backends::tart::TartOrchestrator::new_linux_arm() {
                            if tart.is_available() {
                                tracing::info!(
                                    "auto-detected Tart VM orchestrator (Linux-ARM guest)"
                                );
                                return Ok(Box::new(tart));
                            }
                        }
                    }
                    // Last-resort fall-throughs in case the guest-specific
                    // preference is unavailable: try the other backend
                    // before giving up.
                    if let Ok(lima) = ah_vm::backends::lima::LimaOrchestrator::new() {
                        if lima.is_available() {
                            tracing::info!("auto-detected Lima VM orchestrator (fallback)");
                            return Ok(Box::new(lima));
                        }
                    }
                    if let Ok(tart) = ah_vm::backends::tart::TartOrchestrator::new_macos() {
                        if tart.is_available() {
                            tracing::info!("auto-detected Tart VM orchestrator (fallback)");
                            return Ok(Box::new(tart));
                        }
                    }
                }

                #[cfg(target_os = "linux")]
                {
                    if effective_guest == "linux" {
                        if let Ok(qemu) = ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new() {
                            if qemu.is_available() {
                                tracing::info!(
                                    "auto-detected QEMU/KVM VM orchestrator (Linux guest)"
                                );
                                return Ok(Box::new(qemu));
                            }
                        }
                    }
                }

                // On Windows, Hyper-V would be tried here once implemented.

                anyhow::bail!(
                    "no VM orchestrator available on this platform. \
                     Install Tart or Lima (macOS) or specify a backend with --vm-orchestrator. \
                     Supported: tart (macOS), lima (macOS), qemu (Linux). \
                     Coming soon: hyperv (Windows)."
                )
            }
            "tart" => {
                // Pick the Tart variant matching the requested guest OS.
                let tart = match effective_guest {
                    "linux" => ah_vm::backends::tart::TartOrchestrator::new_linux_arm(),
                    // macOS guest (default) — also catches any unexpected
                    // value defended-against above by validate_args.
                    _ => ah_vm::backends::tart::TartOrchestrator::new_macos(),
                }
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Tart orchestrator not available: {}. \
                         Install Tart with: brew install cirruslabs/cli/tart \
                         (and `brew install hudochenkov/sshpass/sshpass` for full lifecycle)",
                        e
                    )
                })?;
                Ok(Box::new(tart))
            }
            "lima" => {
                let lima = ah_vm::backends::lima::LimaOrchestrator::new().map_err(|e| {
                    anyhow::anyhow!(
                        "Lima orchestrator not available: {}. \
                         Install Lima with: brew install lima",
                        e
                    )
                })?;
                Ok(Box::new(lima))
            }
            "qemu" => {
                let qemu = ah_vm::backends::qemu_kvm::QemuKvmOrchestrator::new().map_err(|e| {
                    anyhow::anyhow!(
                        "QEMU orchestrator not available: {}. \
                         Install qemu-system-* and qemu-img, and ensure /dev/kvm is available \
                         for accelerated Linux VM sessions.",
                        e
                    )
                })?;
                Ok(Box::new(qemu))
            }
            // gosti — the `vm-harness` subprocess binding. Selected explicitly
            // (`--vm-orchestrator gosti`); it is NOT part of the `auto` sweep,
            // so existing hosts are unaffected. Construction is infallible;
            // per-host usability (a cloud-init-capable backend + the
            // `vm-harness` binary, via `AH_VM_HARNESS_BIN`/`AH_VM_HARNESS_BACKEND`)
            // is a deployment precondition surfaced LOUDLY as `NotAvailable` at
            // create time, never a silent boot. `gosti` reports
            // `supports_legacy_linux_vm_starting_points == false` (it is absent
            // from that match's arms), which is intentional — do not regress it.
            "gosti" => Ok(Box::new(ah_vm::backends::gosti::GostiOrchestrator::new())),
            "hyperv" => {
                anyhow::bail!(
                    "Hyper-V orchestrator is not yet implemented. \
                     Use --vm-orchestrator auto, --vm-orchestrator tart, \
                     or --vm-orchestrator lima (macOS)."
                )
            }
            "virtualbox" => {
                anyhow::bail!(
                    "VirtualBox orchestrator is not yet implemented. \
                     Use --vm-orchestrator auto, --vm-orchestrator tart, \
                     or --vm-orchestrator lima (macOS)."
                )
            }
            // SC13 — cloud VM adapters. Each constructs from env-var
            // credentials; richer credential discovery (file + IMDS)
            // is in the per-adapter `CloudCredentials` impl.
            "aws-ec2" => {
                // `AWS_EC2_ENDPOINT` points the adapter at a mock EC2
                // server (Moto in the SC15 mock-cloud lane); unset in
                // production, where the regional endpoint is computed
                // from the resolved credentials' region.
                // `[cloud.aws]` supplies the launch parameters.
                let config = self.aws_doctor.config()?;
                let orch = crate::agent::cloud_vm_session_launcher::aws_ec2_orchestrator(config)
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "AWS EC2 orchestrator failed to initialize: {}. \
                         Provide credentials through AWS_ACCESS_KEY_ID + \
                         AWS_SECRET_ACCESS_KEY, an AWS profile (static keys, \
                         credential_process, or an `aws sso login` / `aws login` \
                         profile), or an EC2 instance role (IMDSv2).",
                            e
                        )
                    })?;
                Ok(Box::new(orch))
            }
            "gcp-compute" => {
                use ah_cloud_vm::gcp::{GcpComputeConfig, GcpComputeOrchestrator};
                let project = std::env::var("GOOGLE_CLOUD_PROJECT")
                    .or_else(|_| std::env::var("GCP_PROJECT"))
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "GCP Compute orchestrator requires GOOGLE_CLOUD_PROJECT or GCP_PROJECT"
                        )
                    })?;
                let zone =
                    std::env::var("GCP_ZONE").unwrap_or_else(|_| "us-central1-a".to_string());
                let mut cfg = GcpComputeConfig::new(project, zone);
                // `GCP_COMPUTE_ENDPOINT` points the adapter at a mock
                // Compute endpoint (wiremock in the SC15 mock-cloud lane).
                cfg.endpoint_override =
                    std::env::var("GCP_COMPUTE_ENDPOINT").ok().filter(|s| !s.is_empty());
                let orch = GcpComputeOrchestrator::new(cfg)
                    .map_err(|e| anyhow::anyhow!("GCP Compute orchestrator: {e}"))?;
                Ok(Box::new(orch))
            }
            "azure-vm" => {
                use ah_cloud_vm::azure::{AzureVmConfig, AzureVmOrchestrator};
                let sub = std::env::var("AZURE_SUBSCRIPTION_ID").map_err(|_| {
                    anyhow::anyhow!("Azure VM orchestrator requires AZURE_SUBSCRIPTION_ID")
                })?;
                let rg =
                    std::env::var("AZURE_RESOURCE_GROUP").unwrap_or_else(|_| "ah-rg".to_string());
                let loc = std::env::var("AZURE_LOCATION").unwrap_or_else(|_| "eastus".to_string());
                let mut cfg = AzureVmConfig::new(sub, rg, loc);
                cfg.bearer_token = std::env::var("AZURE_ACCESS_TOKEN").ok();
                // `AZURE_ENDPOINT` points the adapter at a mock ARM
                // endpoint (mock-service-host in the SC15 mock-cloud lane).
                cfg.endpoint_override =
                    std::env::var("AZURE_ENDPOINT").ok().filter(|s| !s.is_empty());
                let orch = AzureVmOrchestrator::new(cfg).map_err(|e| anyhow::anyhow!(e))?;
                Ok(Box::new(orch))
            }
            "hetzner-cloud" => {
                use ah_cloud_vm::hetzner::HetznerCloudOrchestrator;
                let tok = std::env::var("HCLOUD_TOKEN").map_err(|_| {
                    anyhow::anyhow!("Hetzner Cloud orchestrator requires HCLOUD_TOKEN")
                })?;
                let loc = std::env::var("HCLOUD_LOCATION").unwrap_or_else(|_| "fsn1".to_string());
                // `HCLOUD_ENDPOINT` points the adapter at a mock Hetzner
                // API (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("HCLOUD_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => {
                        HetznerCloudOrchestrator::with_endpoint(tok, loc, ep)
                    }
                    _ => HetznerCloudOrchestrator::new(tok, loc),
                };
                Ok(Box::new(orch))
            }
            "digitalocean" => {
                use ah_cloud_vm::digitalocean::DigitalOceanOrchestrator;
                let tok = std::env::var("DIGITALOCEAN_TOKEN")
                    .or_else(|_| std::env::var("DO_TOKEN"))
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "DigitalOcean orchestrator requires DIGITALOCEAN_TOKEN or DO_TOKEN"
                        )
                    })?;
                let region = std::env::var("DO_REGION").unwrap_or_else(|_| "nyc3".to_string());
                // `DO_ENDPOINT` points the adapter at a mock DigitalOcean
                // API (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("DO_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => {
                        DigitalOceanOrchestrator::with_endpoint(tok, region, ep)
                    }
                    _ => DigitalOceanOrchestrator::new(tok, region),
                };
                Ok(Box::new(orch))
            }
            "oci-compute" => {
                use ah_cloud_vm::oci::OciComputeOrchestrator;
                let tenancy = std::env::var("OCI_TENANCY_OCID")
                    .map_err(|_| anyhow::anyhow!("OCI orchestrator requires OCI_TENANCY_OCID"))?;
                let compartment = std::env::var("OCI_COMPARTMENT_OCID").map_err(|_| {
                    anyhow::anyhow!("OCI orchestrator requires OCI_COMPARTMENT_OCID")
                })?;
                let region =
                    std::env::var("OCI_REGION").unwrap_or_else(|_| "us-ashburn-1".to_string());
                // `OCI_ENDPOINT` points the adapter at a mock OCI IaaS
                // API (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("OCI_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => {
                        OciComputeOrchestrator::with_endpoint(tenancy, compartment, region, ep)
                    }
                    _ => OciComputeOrchestrator::new(tenancy, compartment, region),
                };
                Ok(Box::new(orch))
            }
            "ovh-cloud" => {
                use ah_cloud_vm::ovh::OvhCloudOrchestrator;
                let appkey = std::env::var("OVH_APPLICATION_KEY").map_err(|_| {
                    anyhow::anyhow!("OVH orchestrator requires OVH_APPLICATION_KEY")
                })?;
                let appsecret = std::env::var("OVH_APPLICATION_SECRET").map_err(|_| {
                    anyhow::anyhow!("OVH orchestrator requires OVH_APPLICATION_SECRET")
                })?;
                let consumer = std::env::var("OVH_CONSUMER_KEY")
                    .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_CONSUMER_KEY"))?;
                let project = std::env::var("OVH_PROJECT_ID")
                    .map_err(|_| anyhow::anyhow!("OVH orchestrator requires OVH_PROJECT_ID"))?;
                let region = std::env::var("OVH_REGION").unwrap_or_else(|_| "GRA".to_string());
                // `OVH_ENDPOINT` points the adapter at a mock OVH API
                // (wiremock in the SC15 mock-cloud lane).
                let orch = match std::env::var("OVH_ENDPOINT") {
                    Ok(ep) if !ep.is_empty() => OvhCloudOrchestrator::with_endpoint(
                        appkey, appsecret, consumer, project, region, ep,
                    ),
                    _ => OvhCloudOrchestrator::new(appkey, appsecret, consumer, project, region),
                };
                Ok(Box::new(orch))
            }
            "openstack" => {
                use ah_cloud_vm::openstack::{OpenStackConfig, OpenStackOrchestrator};
                let auth_url = std::env::var("OS_AUTH_URL")
                    .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_AUTH_URL"))?;
                let project = std::env::var("OS_PROJECT_NAME").map_err(|_| {
                    anyhow::anyhow!("OpenStack orchestrator requires OS_PROJECT_NAME")
                })?;
                let username = std::env::var("OS_USERNAME")
                    .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_USERNAME"))?;
                let password = std::env::var("OS_PASSWORD")
                    .map_err(|_| anyhow::anyhow!("OpenStack orchestrator requires OS_PASSWORD"))?;
                let region =
                    std::env::var("OS_REGION_NAME").unwrap_or_else(|_| "RegionOne".to_string());
                let mut cfg = OpenStackConfig::new(auth_url, project, username, password, region);
                // `OS_AUTH_URL` already points Keystone at the mock
                // (Mimic in the SC15 mock-cloud lane); `OS_NOVA_ENDPOINT`
                // optionally bypasses the catalog and pins Nova directly.
                cfg.nova_endpoint_override =
                    std::env::var("OS_NOVA_ENDPOINT").ok().filter(|s| !s.is_empty());
                Ok(Box::new(OpenStackOrchestrator::new(cfg)))
            }
            // SC14 — Kubernetes + Nomad adapters.
            "kube-pod" => {
                use ah_cloud_vm::kubernetes::{KubernetesConfig, KubernetesOrchestrator};
                let api = std::env::var("KUBE_API_SERVER")
                    .or_else(|_| {
                        std::env::var("KUBERNETES_SERVICE_HOST")
                            .map(|h| format!("https://{h}:6443"))
                    })
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "Kubernetes orchestrator requires KUBE_API_SERVER (or in-cluster KUBERNETES_SERVICE_HOST)"
                        )
                    })?;
                let ns = std::env::var("KUBE_NAMESPACE").unwrap_or_else(|_| "default".to_string());
                let mut cfg = KubernetesConfig::new(api, ns);
                cfg.bearer_token = std::env::var("KUBE_TOKEN").ok();
                Ok(Box::new(KubernetesOrchestrator::new(cfg)))
            }
            "kubevirt" => {
                use ah_cloud_vm::kubevirt::{KubeVirtConfig, KubeVirtOrchestrator};
                let api = std::env::var("KUBE_API_SERVER")
                    .or_else(|_| {
                        std::env::var("KUBERNETES_SERVICE_HOST")
                            .map(|h| format!("https://{h}:6443"))
                    })
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "KubeVirt orchestrator requires KUBE_API_SERVER (or in-cluster KUBERNETES_SERVICE_HOST)"
                        )
                    })?;
                let ns = std::env::var("KUBE_NAMESPACE").unwrap_or_else(|_| "default".to_string());
                let mut cfg = KubeVirtConfig::new(api, ns);
                cfg.bearer_token = std::env::var("KUBE_TOKEN").ok();
                Ok(Box::new(KubeVirtOrchestrator::new(cfg)))
            }
            "nomad-job" => {
                use crate::agent::cloud_vm_session_launcher::{
                    NOMAD_DEFAULT_ADDR, configured_nomad_addr,
                };
                use ah_cloud_vm::nomad::{NomadConfig, NomadOrchestrator};
                let addr =
                    configured_nomad_addr().unwrap_or_else(|| NOMAD_DEFAULT_ADDR.to_string());
                let mut cfg = NomadConfig::new(addr);
                cfg.token = std::env::var("NOMAD_TOKEN").ok();
                cfg.datacenter = std::env::var("NOMAD_DC").unwrap_or_else(|_| "dc1".to_string());
                cfg.driver = std::env::var("NOMAD_DRIVER").unwrap_or_else(|_| "docker".to_string());
                Ok(Box::new(NomadOrchestrator::new(cfg)))
            }
            other => {
                anyhow::bail!(
                    "unknown VM orchestrator '{}'. \
                     Supported: auto, tart, lima, qemu, hyperv, virtualbox, \
                     aws-ec2, gcp-compute, azure-vm, oci-compute, hetzner-cloud, \
                     digitalocean, ovh-cloud, openstack, kube-pod, kubevirt, nomad-job",
                    other
                )
            }
        }
    }
}
