// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch's sandbox selection: `AgentStartArgs`'s reduction of its
//! `--sandbox[=<PROFILE>]` / `--sandbox-profile` / `--no-sandbox` and override
//! flags to one `SandboxSpec` through `crate::sandbox_selection`
//! (`specs/Sandboxing/Sandbox-Spec.md` § Reduction at the edge), the lowering
//! of that spec onto the `[sandbox]` settings the launch paths read, and the
//! accessors those paths ask the resolved spec through.

use std::path::PathBuf;

use super::AgentStartArgs;

impl AgentStartArgs {
    /// The resolved profile's `agent-harbor-ui`, which the launch claims for
    /// its sandbox with the user's daemon (`specs/Sandbox-Profiles.md`
    /// SBP-AREQ7; `crate::sandbox_claim`). Refused when nothing resolved.
    pub(super) fn agent_harbor_ui(&self) -> ah_domain_types::sandbox::AgentHarborUi {
        self.resolved_sandbox
            .as_ref()
            .map_or(ah_domain_types::sandbox::AgentHarborUi::Refused, |r| {
                r.spec.agent_harbor_ui
            })
    }

    /// Linux: runs the sandbox, claiming it with the user's daemon once its
    /// first child has created the PID namespace and ending the claim when
    /// it exits (SBP-AREQ7; `crate::sandbox_claim::claim_on_started`).
    #[cfg(target_os = "linux")]
    pub(super) async fn exec_claimed(
        &self,
        sandbox: &mut sandbox_core::Sandbox,
        observed: Option<(
            (String, String),
            sandbox_core::process::workload_observation::WorkloadObserver,
        )>,
    ) -> sandbox_core::Result<()> {
        let (mut started, claim) =
            crate::sandbox_claim::claim_on_started(self.session_id.clone(), self.agent_harbor_ui());
        let result = sandbox.exec_process_observed_started(observed, &mut started).await;
        crate::sandbox_claim::end_claim(&claim);
        result
    }

    /// macOS: the Seatbelt stand-in, claiming its command's process tree for
    /// this session (SBP-AREQ7).
    #[cfg(target_os = "macos")]
    pub(super) async fn run_seatbelt_claimed(
        &self,
        config: ah_macos_launcher::LauncherConfig,
        inherited_fds: &[(std::os::fd::BorrowedFd<'_>, i32)],
    ) -> anyhow::Result<std::process::ExitStatus> {
        let claim = self.session_id.as_deref().map(|s| (s, self.agent_harbor_ui()));
        crate::sandbox::run_seatbelt_stand_in_claimed(config, inherited_fds, claim).await
    }

    /// Windows: claims the run's `ah-sandbox-<session>` job (SBP-AREQ7).
    #[cfg(windows)]
    pub(super) async fn claim_session_job(&self) -> Option<crate::sandbox_claim::SandboxClaimHold> {
        crate::sandbox_claim::claim_session_job(self.session_id.as_deref(), self.agent_harbor_ui())
            .await
    }

    /// The backend kind this launch runs under: the resolved spec's, or
    /// `disabled` before [`Self::resolve_sandbox`] ran.
    pub(crate) fn sandbox_kind(&self) -> ah_domain_types::sandbox::SandboxKind {
        self.resolved_sandbox
            .as_ref()
            .map_or(ah_domain_types::sandbox::SandboxKind::Disabled, |r| {
                r.kind()
            })
    }

    /// The profile the resolved spec came from (`disabled` before
    /// [`Self::resolve_sandbox`] ran).
    pub(crate) fn sandbox_profile_name(&self) -> String {
        self.resolved_sandbox.as_ref().map_or_else(
            || crate::sandbox_selection::DISABLED_PROFILE.to_string(),
            |r| r.spec.origin.profile.as_str().to_string(),
        )
    }

    /// Whether the launch runs in a sandbox of any kind.
    pub(crate) fn sandboxed(&self) -> bool {
        self.sandbox_kind() != ah_domain_types::sandbox::SandboxKind::Disabled
    }

    /// Whether the launch runs in this host's native (`local`) sandbox.
    pub(crate) fn sandboxed_locally(&self) -> bool {
        self.sandbox_kind() == ah_domain_types::sandbox::SandboxKind::Local
    }

    /// Whether the launch runs in a guest: a `vm` or `devcontainer` backend.
    pub(crate) fn sandboxed_in_guest(&self) -> bool {
        matches!(
            self.sandbox_kind(),
            ah_domain_types::sandbox::SandboxKind::Vm
                | ah_domain_types::sandbox::SandboxKind::Devcontainer
        )
    }

    /// The access mode the resolved spec gives the sandbox.
    pub(crate) fn sandbox_mode(&self) -> crate::sandbox::SandboxModeArg {
        match self.sandbox_settings.effective_mode() {
            ah_config_types::sandbox::SandboxMode::Dynamic => {
                crate::sandbox::SandboxModeArg::Dynamic
            }
            ah_config_types::sandbox::SandboxMode::Static => crate::sandbox::SandboxModeArg::Static,
        }
    }

    /// The spec's writable paths (`--mount-rw`, `sandbox.rw-paths`), plus any
    /// the launch added for itself.
    pub(crate) fn sandbox_rw_paths(&self) -> Vec<PathBuf> {
        self.sandbox_settings.rw_paths.iter().map(PathBuf::from).collect()
    }

    /// The spec's copy-on-write overlay paths (only the Linux sandbox mounts
    /// overlays).
    #[cfg(target_os = "linux")]
    pub(crate) fn sandbox_overlay_paths(&self) -> Vec<PathBuf> {
        self.sandbox_settings.overlay_paths.iter().map(PathBuf::from).collect()
    }

    /// The spec's hidden paths a user or profile asked for (Agent Harbor's own
    /// state, which every spec also hides, is hidden by the sandbox itself in
    /// every posture).
    pub(crate) fn sandbox_blacklist(&self) -> Vec<PathBuf> {
        self.sandbox_settings.blacklist_paths.iter().map(PathBuf::from).collect()
    }

    /// Whether the invocation asked explicitly for sandbox isolation: a named
    /// selection other than `disabled`, a bare `--sandbox`, or any override
    /// flag. A launch with a server target cannot forward it (yet).
    pub(crate) fn sandbox_explicitly_requested(&self) -> bool {
        self.sandbox_selection.requests_a_sandbox()
            || self.sandbox_selection.resolved_sandbox_spec.is_some()
            || !self.sandbox_overrides.is_empty()
    }

    /// Reduce the sandbox flags to this launch's spec, once, before any side
    /// effect (`specs/Sandboxing/Sandbox-Spec.md` § Reduction at the edge),
    /// or take the spec the parent handed over with `--resolved-sandbox-spec`
    /// without re-resolving it (§ Crossing process boundaries). Lowers the spec
    /// for the launch paths below and refuses a field none of them enforces.
    ///
    /// `extra` is a launcher's implied selection (a native sandbox-bypass flag
    /// implies `--no-sandbox`).
    ///
    /// # Errors
    ///
    /// [`crate::sandbox_selection::SandboxSelectionRefused`] (exit code 2), or
    /// a configuration that cannot be loaded.
    pub fn resolve_sandbox(
        &mut self,
        extra: &[crate::sandbox_selection::ExtraSelection],
    ) -> anyhow::Result<&crate::sandbox_selection::ResolvedSandbox> {
        if self.resolved_sandbox.is_none() {
            let resolved = self.resolve_sandbox_spec(extra)?;
            self.adopt_sandbox(resolved)?;
        }
        self.lower_sandbox()?;
        Ok(self.resolved_sandbox.as_ref().expect("resolved above"))
    }

    /// The spec the sandbox flags reduce to (or the parent handed over),
    /// without taking it: what `--print-sandbox-spec` prints.
    ///
    /// # Errors
    ///
    /// As [`Self::resolve_sandbox`], without the lowering refusals.
    pub fn resolve_sandbox_spec(
        &self,
        extra: &[crate::sandbox_selection::ExtraSelection],
    ) -> anyhow::Result<crate::sandbox_selection::ResolvedSandbox> {
        let config = match &self.sandbox_config {
            Some(config) => config.clone(),
            None => std::sync::Arc::new(crate::sandbox_selection::load_effective_config(
                self.cwd.as_deref(),
            )?),
        };
        Ok(crate::sandbox_selection::resolve_invocation(
            crate::sandbox_selection::SandboxInvocation {
                selection: &self.sandbox_selection,
                overrides: &self.sandbox_overrides,
                extra,
                extra_overrides: &[],
                default_profile: crate::sandbox_selection::DEFAULT_PROFILE,
            },
            &config,
            &crate::sandbox_selection::process_env,
        )?)
    }

    /// Lower the adopted spec onto the `[sandbox]` settings the launch paths
    /// read ([`Self::sandbox_settings`]); a field none of them enforces is
    /// refused here, naming it.
    ///
    /// # Errors
    ///
    /// [`crate::sandbox_selection::SandboxSelectionRefused`] (exit code 2).
    pub fn lower_sandbox(&mut self) -> anyhow::Result<()> {
        if let Some(resolved) = self.resolved_sandbox.as_ref().filter(|r| r.sandboxed()) {
            self.sandbox_settings = crate::sandbox_selection::lower_to_sandbox_config(
                &resolved.spec,
                &crate::sandbox_selection::sensitive_data_paths(),
                crate::sandbox_selection::LinuxLocalLaunchPath::AgentStart,
            )?;
        }
        Ok(())
    }

    /// Take `resolved` as this launch's spec (a direct launcher resolved it,
    /// or [`Self::resolve_sandbox`] did); [`Self::lower_sandbox`] lowers it.
    ///
    /// # Errors
    ///
    /// None today; kept fallible for the backend admission of SBP-M4.
    pub fn adopt_sandbox(
        &mut self,
        resolved: crate::sandbox_selection::ResolvedSandbox,
    ) -> anyhow::Result<()> {
        // `--vm-orchestrator` / `--vm-guest-os` stay launcher flags: they
        // name adapters (`gosti`, `aws-ec2`, `kube-pod`, …) the spec's
        // `VmOrchestrator` does not have. A flag left at `auto` takes the
        // `vm` profile's own `vm-orchestrator` / `vm-guest-os`.
        if let ah_domain_types::sandbox::SandboxBackend::Vm {
            orchestrator,
            guest_os,
            ..
        } = &resolved.spec.backend
        {
            if self.vm_orchestrator == "auto" {
                self.vm_orchestrator = orchestrator.as_str().to_string();
            }
            if self.vm_guest_os == "auto" {
                self.vm_guest_os = guest_os.as_str().to_string();
            }
        }
        self.resolved_sandbox = Some(resolved);
        Ok(())
    }
}

/// The Linux `local` lowering's part of the launch: the spec's host view and
/// egress policy (`ah_sandbox::linux_local`), combined with what the launch
/// itself needs and the Extensions' egress posture.
#[cfg(target_os = "linux")]
impl AgentStartArgs {
    /// The Linux `local` lowering of this launch's spec, as its backend
    /// admitted it (`None` unless the launch runs in the local sandbox).
    ///
    /// # Errors
    ///
    /// The backend refuses the spec (already refused when the spec was
    /// lowered, so this does not happen after [`Self::resolve_sandbox`]).
    fn sandbox_lowering(
        &self,
    ) -> anyhow::Result<Option<ah_sandbox::linux_local::LinuxLocalLowering>> {
        match self.resolved_sandbox.as_ref().filter(|r| r.sandboxed()) {
            Some(resolved) => Ok(crate::sandbox_selection::admit_sandbox(
                &resolved.spec,
                &crate::sandbox_selection::sensitive_data_paths(),
                crate::sandbox_selection::LinuxLocalLaunchPath::AgentStart,
            )?
            .linux_local),
            None => Ok(None),
        }
    }

    /// The paths hidden in every posture: the directory data sources the
    /// launch does not grant (SDS7), and what the spec's host view leaves out
    /// besides `keep` (the working directory, the writable and read-only
    /// binds, the endpoint directories).
    ///
    /// # Errors
    ///
    /// A directory on the way to a kept path cannot be listed.
    pub(super) fn sandbox_hidden_paths(&self, keep: &[&[PathBuf]]) -> anyhow::Result<Vec<PathBuf>> {
        let mut hidden = self.directory_exposure.hidden.clone();
        if let Some(lowering) = self.sandbox_lowering()? {
            let keep: Vec<PathBuf> = keep.iter().flat_map(|paths| paths.iter().cloned()).collect();
            hidden.extend(lowering.host_view_hidden_paths(&keep).map_err(anyhow::Error::msg)?);
        }
        Ok(hidden)
    }

    /// The address ranges of the spec's egress allowlist. An Extension set
    /// that restricts egress (a clamp or its declared hosts) admits no range,
    /// so none is added then: the two restrictions intersect.
    ///
    /// # Errors
    ///
    /// As [`Self::sandbox_lowering`].
    pub(super) fn spec_egress_networks(
        &self,
        posture: &crate::agent::extensions_launch::ExtensionsSandboxPosture,
    ) -> anyhow::Result<Vec<sandbox_core::EgressNetwork>> {
        if posture.clamp_network || !posture.egress_hosts.is_empty() {
            return Ok(Vec::new());
        }
        match self.sandbox_lowering()? {
            Some(lowering) => Ok(lowering.egress(false).map_err(anyhow::Error::msg)?.networks),
            None => Ok(Vec::new()),
        }
    }

    /// EX8b and the spec's allowlist: the effective `allow_network` and the
    /// per-host egress **host allowlist** of a Linux launch.
    ///
    /// - The spec's `network` is `allowlist`: the uplink is restricted
    ///   (`false`) and its hosts are the allowlist's, intersected with a
    ///   third-party Extension set's declared hosts when the set restricts
    ///   egress (a host stays only when a spec pattern covers it; a clamp
    ///   leaves none). The egress planner adds the necessary services.
    /// - Otherwise, no per-host allowlist ⇒
    ///   `(posture.effective_allow_network(requested), [])` (first-party
    ///   unrestricted; a hostless third-party set keeps the coarse clamp
    ///   inside the posture).
    /// - A per-host allowlist ⇒ keep network on and pass the declared HOSTS
    ///   through. Unlike EX8, the launch does **not** pre-resolve them to
    ///   static IPs: the in-netns filtering DNS resolver resolves them
    ///   dynamically at session time and tracks CDN rotation on every
    ///   re-resolution. Deny-by-default still holds — a host that never
    ///   resolves is simply never reachable (no launch-time clamp needed).
    ///
    /// # Errors
    ///
    /// As [`Self::sandbox_lowering`].
    pub(super) fn resolve_extras_egress(
        &self,
        posture: &crate::agent::extensions_launch::ExtensionsSandboxPosture,
    ) -> anyhow::Result<(bool, Vec<String>)> {
        if let Some(lowering) = self.sandbox_lowering()? {
            let spec_hosts = lowering.allowlist_hosts();
            if matches!(
                lowering.network,
                ah_sandbox::linux_local::LinuxNetwork::Allowlist { .. }
            ) {
                let hosts = if posture.clamp_network {
                    Vec::new()
                } else if posture.egress_hosts.is_empty() {
                    spec_hosts.to_vec()
                } else {
                    posture
                        .egress_hosts
                        .iter()
                        .filter(|host| spec_hosts.iter().any(|p| host_pattern_covers(p, host)))
                        .cloned()
                        .collect()
                };
                tracing::info!(
                    target: "ah::agent::extensions",
                    hosts = ?hosts,
                    "restricting session egress to the sandbox spec's allowlist"
                );
                return Ok((false, hosts));
            }
        }
        let requested = self.sandbox_settings.effective_allow_network();
        let effective = posture.effective_allow_network(requested);
        if !effective || posture.egress_hosts.is_empty() {
            return Ok((effective, Vec::new()));
        }
        tracing::info!(
            target: "ah::agent::extensions",
            hosts = ?posture.egress_hosts,
            "EX8b: restricting session egress to the declared MCP host(s) via the \
             in-netns filtering DNS resolver (dynamic allowlist, CDN-rotation aware)"
        );
        Ok((true, posture.egress_hosts.clone()))
    }
}

/// Whether the allowlist pattern `pattern` (an exact host or `*.suffix`)
/// admits every name `host` (an exact host or `*.suffix`) admits, matching as
/// the filtering resolver does: case-insensitively, a wildcard covering the
/// names below its suffix but not the suffix itself.
#[cfg(target_os = "linux")]
fn host_pattern_covers(pattern: &str, host: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if pattern == "*" || pattern == host {
        return true;
    }
    match pattern.strip_prefix("*.") {
        // `*.x` covers `*.x`, `*.a.x` and `a.x`, never `x` itself.
        Some(suffix) => match host.strip_prefix("*.") {
            Some(host_suffix) => {
                host_suffix == suffix || host_suffix.ends_with(&format!(".{suffix}"))
            }
            None => host.ends_with(&format!(".{suffix}")),
        },
        None => false,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod host_pattern_tests {
    use super::host_pattern_covers;

    /// The intersection of the spec's allowlist with an Extension's declared
    /// hosts keeps exactly the hosts a spec pattern covers.
    #[test]
    fn a_spec_pattern_covers_only_the_names_below_it() {
        assert!(host_pattern_covers("api.example.com", "API.example.com"));
        assert!(host_pattern_covers("*.example.com", "api.example.com"));
        assert!(host_pattern_covers("*.example.com", "*.cdn.example.com"));
        assert!(host_pattern_covers("*.example.com", "*.example.com"));
        assert!(!host_pattern_covers("*.example.com", "example.com"));
        assert!(!host_pattern_covers("*.example.com", "badexample.com"));
        assert!(!host_pattern_covers("api.example.com", "*.example.com"));
        assert!(!host_pattern_covers("api.example.com", "www.example.com"));
    }
}
