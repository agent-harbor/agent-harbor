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
