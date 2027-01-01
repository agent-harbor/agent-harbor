// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch's sandbox selection: `AgentStartArgs`'s reduction of its
//! `--sandbox[=<PROFILE>]` / `--sandbox-profile` / `--no-sandbox` and override
//! flags to one `SandboxSpec` through `crate::sandbox_selection`
//! (`specs/Sandboxing/Sandbox-Spec.md` § Reduction at the edge), the lowering
//! of that spec onto the `[sandbox]` settings the launch paths read, and the
//! accessors those paths ask the resolved spec through.

use std::path::PathBuf;

#[cfg(target_os = "linux")]
use anyhow::Context as _;

use super::AgentStartArgs;

impl AgentStartArgs {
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
    /// the launch added for itself. In the Linux local sandbox a link among
    /// them is the path it led to when [`Self::check_launch_places`] checked
    /// them.
    pub(crate) fn sandbox_rw_paths(&self) -> Vec<PathBuf> {
        let paths: Vec<PathBuf> =
            self.sandbox_settings.rw_paths.iter().map(PathBuf::from).collect();
        #[cfg(target_os = "linux")]
        if let Some(granted) = self.granted_paths.get() {
            return granted.paths_for(&paths);
        }
        paths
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
            let launch_path = crate::sandbox_selection::LinuxLocalLaunchPath::AgentStart;
            let settings = crate::sandbox_selection::lower_to_sandbox_config(
                &resolved.spec,
                &resolved.own_state,
                launch_path,
            )?;
            crate::sandbox_selection::refuse_unapplied_path_lists(resolved, launch_path)?;
            self.sandbox_settings = settings;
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
    /// Refuse a launch in the local sandbox whose working directory or given
    /// paths lie in a credential folder, or whose workspace holds a place the
    /// sandbox hides while a copy of it is made or shown
    /// (`crate::credentials::sandbox_hiding::launch_places`). It runs before
    /// the launch prepares a workspace or starts the agent. `attached` is the
    /// branch `--branch` named, if any.
    ///
    /// The homes managed for agents are compared when the sandbox is built,
    /// where the launch knows which of them is its own.
    ///
    /// # Errors
    ///
    /// When the launch is refused, naming the folder.
    pub(super) fn check_launch_places(
        &self,
        attached: Option<&crate::rest_branch_cmd::AttachedBranch>,
    ) -> anyhow::Result<()> {
        use crate::credentials::sandbox_hiding::launch_places;

        if !self.sandboxed_locally() {
            return Ok(());
        }
        // The one look at the links among the writable paths, before anything
        // is checked (`Self::sandbox_rw_paths`).
        let granted_paths = self.granted_paths.get_or_init(|| {
            sandbox_core::process::granted_paths::GrantedPaths::resolve(
                self.sandbox_settings.rw_paths.iter(),
            )
        });
        // The command can also start where this process is.
        let current = std::env::current_dir().context("Failed to get current directory")?;
        let working_dir = self.cwd.clone().unwrap_or_else(|| current.clone());
        let granted = [
            // A link in a credential folder is refused for its name too.
            granted_paths.links().iter().map(|(name, _)| name.to_path_buf()).collect(),
            self.sandbox_rw_paths(),
            self.sandbox_overlay_paths(),
            self.mount_ro.clone(),
        ]
        .concat();
        launch_places::refuse_whole_tree(&working_dir, &granted)?;
        launch_places::refuse_credential_folders(&[&working_dir, &current], &granted)?;

        // Inside a path-preserving branch view the launch grants the branch's
        // copy at the provider's path whatever its working directory is
        // (`provider_path_to_keep_visible`), so that view is judged as a
        // workspace about to be copied even when the working directory lies
        // outside it.
        let kept_view = crate::branch_context::provider_path_to_keep_visible()
            .and_then(|_| crate::branch_context::inherited_branch_view());
        if let Some(view) = kept_view {
            launch_places::check_entered_view(&view)?;
        }

        let view = attached.map(|branch| branch.view.clone()).or_else(|| {
            crate::branch_context::inherited_branch_view().filter(|view| {
                super::path_is_inside_entered_branch(&working_dir, view.visible_path())
            })
        });
        if let Some(view) = view {
            return launch_places::check_entered_view(&view);
        }
        if self.working_copy == super::WorkingCopyMode::InPlace
            || super::is_already_isolated_workspace(&working_dir)
        {
            return Ok(());
        }
        // A workspace whose root cannot be found is refused by its provider,
        // or copied from the working directory.
        let root = ah_core::repository_isolation::workspace_root(&working_dir);
        launch_places::refuse_copy(&root.unwrap_or(working_dir))
    }

    /// Refuse a launch in the local sandbox that is given a folder which it is
    /// also told to hide (`launch_places::refuse_hidden_grants`). It needs
    /// `directory_exposure`, so it runs after [`Self::check_launch_places`].
    ///
    /// # Errors
    ///
    /// When the launch is refused, naming both paths.
    pub(super) fn refuse_hidden_grants(&self) -> anyhow::Result<()> {
        use crate::credentials::sandbox_hiding::launch_places::{
            hidden_by_the_person, refuse_hidden_grants,
        };

        if !self.sandboxed_locally() {
            return Ok(());
        }
        let working_dir = match &self.cwd {
            Some(cwd) => cwd.clone(),
            None => std::env::current_dir().context("Failed to get current directory")?,
        };
        let root = ah_core::repository_isolation::workspace_root(&working_dir);
        let root = root.unwrap_or_else(|_| working_dir.clone());
        let exposure = &self.directory_exposure;
        let sources = exposure.read_write.iter().chain(&exposure.read_only);
        let own: Vec<&std::path::Path> =
            [&working_dir, &root].into_iter().chain(sources).map(PathBuf::as_path).collect();
        // The writable paths have their links resolved; the links' names count too.
        let links = self.granted_paths.get().map(|granted| granted.links()).unwrap_or_default();
        refuse_hidden_grants(
            &[
                links.iter().map(|(name, _)| name.to_path_buf()).collect(),
                self.sandbox_rw_paths(),
                self.sandbox_overlay_paths(),
                self.mount_ro.clone(),
            ]
            .concat(),
            &hidden_by_the_person(
                &self.sandbox_blacklist(),
                &exposure.hidden,
                "`--data-source`",
            ),
            &own,
        )
    }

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

/// What the launch itself decides about the agent's process in its Linux
/// `local` sandbox; the rest of its `sandbox_core::ProcessConfig` comes
/// from the lowered spec ([`AgentStartArgs::sandbox_process_config`]).
#[cfg(target_os = "linux")]
pub(super) struct AgentSandboxProcess {
    /// The agent's command line.
    pub(super) command: Vec<String>,
    /// The agent's working directory.
    pub(super) working_dir: String,
    /// The agent's complete environment.
    pub(super) env: Vec<(String, String)>,
    /// The session's egress plan (`necessary_services::sandbox_egress_plan`).
    pub(super) egress: crate::agent::necessary_services::SandboxEgressPlan,
    /// Whether the spec's allowlist names address ranges, which need an
    /// uplink as its hosts do.
    pub(super) spec_networks: bool,
    /// The egress broker's resolver control channel, when it is armed.
    pub(super) resolver_control_fd: Option<std::os::unix::io::RawFd>,
}

#[cfg(target_os = "linux")]
impl AgentStartArgs {
    /// The agent's `sandbox_core::ProcessConfig` in its Linux `local`
    /// sandbox: `process`, plus what the lowered spec
    /// ([`Self::sandbox_settings`]) says of the process's own mounts. Its
    /// private `/tmp` takes the spec's `tmpfs-size` (default: half the
    /// resolved `memory-max`), and its `/dev/fuse` stays the host's under
    /// `containers = true`; sandbox-core reads both from here alone.
    ///
    /// # Errors
    ///
    /// The lowered settings carry no resolved `tmpfs-size`.
    pub(super) fn sandbox_process_config(
        &self,
        process: AgentSandboxProcess,
    ) -> anyhow::Result<sandbox_core::ProcessConfig> {
        Ok(sandbox_core::ProcessConfig {
            command: process.command,
            working_dir: Some(process.working_dir),
            env: process.env,
            tmpfs_size: Some(crate::sandbox::resolved_tmpfs_size(&self.sandbox_settings)?),
            // The agent always gets its own network namespace.
            net_isolation: true,
            // Restricted sessions also use slirp, but only when an
            // enforceable deny-by-default LLM/broker policy is present.
            allow_internet: process.egress.allow_internet || process.spec_networks,
            // No AgentHarborFS bind-mount for agent start.
            agentharborfs_overlay: None,
            agentharborfs_interpose_runtime_dir: None,
            // `containers = true` leaves the host's `/dev/fuse` reachable;
            // sandbox-core hides it only when this is false.
            allow_containers: self.sandbox_settings.effective_containers(),
            init_files: vec![],
            // IP-literal endpoints cannot populate the DNS-informed dynamic
            // sets, so the egress planner routes them through the static
            // launch-time allowlist.
            egress_allowlist_ips: process.egress.allowlist_ips,
            // EX8b/EG3: the deny-by-default, DNS-informed per-host egress
            // allowlist: a third-party Extension's declared MCP hosts plus,
            // whenever the egress firewall is active, the agent's own LLM
            // endpoint host (EG3), so the agent can always reach its model.
            // Empty when the firewall is inactive. When set, the sandbox
            // installs the dynamic-set nftables `output` chain and an
            // in-netns filtering DNS resolver that admits only these hosts'
            // resolved addresses (tracking CDN rotation on every
            // re-resolution).
            egress_allowlist_hosts: process.egress.allowlist_hosts,
            dns_upstream: None,
            dns_min_ttl_secs: None,
            resolver_control_fd: process.resolver_control_fd,
        })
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
