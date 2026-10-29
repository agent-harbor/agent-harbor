// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-feature detection routines.
//!
//! Each [`Probe`] impl handles one feature group. Probes are
//! platform-gated: a probe that doesn't apply to the host OS returns
//! `Ok(None)` from `run()` and/or `false` from
//! [`Probe::applies_on_current_os`].

use ah_domain_types::executor_features::FeatureDescriptor;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

/// How long one tool command of a probe (`docker version`, `appium
/// --version`, `nvidia-smi …`) may take: below the runner's default per-probe
/// timeout, so a hung tool is reported by name and killed before the runner
/// gives up on the whole probe.
pub(crate) const TOOL_COMMAND_TIMEOUT: Duration = Duration::from_secs(4);

/// Run one tool command of a probe, bounded by `timeout`.
///
/// The tool runs with stdin from `/dev/null` and, on Unix, in a process group
/// of its own; one that does not answer in time — or whose probe is dropped by
/// the runner's own timeout — is killed with its group, so no hung tool (or
/// the payload its shim started) is left behind. A tool that is missing
/// answers `None` quietly; one that hangs answers `None` with a warning naming
/// the command line.
pub(crate) async fn tool_output(
    command: tokio::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    match ah_proc_contain::bounded_output::probe_output_async(command, timeout).await {
        Ok(output) => Some(output),
        Err(error) if error.is_not_found() => {
            tracing::debug!(error = %error, "probed tool is not installed");
            None
        }
        Err(error) => {
            tracing::warn!(error = %error, "executor feature probe command failed");
            None
        }
    }
}

/// One per-feature detection routine. Probes are platform-gated: a
/// probe that doesn't apply to the host OS returns Ok(None).
#[async_trait]
pub trait Probe: Send + Sync {
    /// Stable identifier for tracing/debugging (does not need to match
    /// the FeatureName).
    fn id(&self) -> &str;

    /// Whether this probe applies on the current OS. Default: true.
    fn applies_on_current_os(&self) -> bool {
        true
    }

    /// Run the probe. Returns:
    /// - `Ok(Some(feature))` — feature detected (may be Available or Degraded).
    /// - `Ok(None)` — feature not present (or probe doesn't apply); do not advertise.
    /// - `Err(_)` — probe itself failed (e.g. command not found, but in a way
    ///   that means "we can't tell"); caller treats as "not detected" + logs.
    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>>;

    /// Per-probe timeout. Default 5s.
    fn timeout(&self) -> Duration {
        Duration::from_secs(5)
    }
}

pub mod browser;
pub mod container;
pub mod desktop;
pub mod gpu;
pub mod messaging;
pub mod network;
pub mod os;
pub mod rustdesk;
pub mod vm;

/// Returns one instance of every probe shipped with this crate, in a
/// deterministic order. Used by [`crate::ProbeRunner::register_default_probes`].
pub fn default_probes() -> Vec<Arc<dyn Probe>> {
    vec![
        Arc::new(os::OsProbe::default()) as Arc<dyn Probe>,
        Arc::new(browser::BrowserAutomationProbe::default()),
        Arc::new(desktop::DesktopAutomationProbe::default()),
        Arc::new(rustdesk::RustDeskProbe::default()),
        Arc::new(vm::VmKvmProbe::default()),
        Arc::new(vm::VmAppleVirtualizationProbe::default()),
        Arc::new(vm::VmHypervProbe::default()),
        Arc::new(vm::VmWsl2Probe::default()),
        Arc::new(container::DockerProbe::default()),
        Arc::new(container::PodmanProbe::default()),
        Arc::new(container::GvisorProbe::default()),
        Arc::new(gpu::GpuCudaProbe::default()),
        Arc::new(gpu::GpuRocmProbe::default()),
        Arc::new(gpu::GpuMetalProbe::default()),
        Arc::new(messaging::MessagingImessageProbe::default()),
        Arc::new(messaging::MessagingSignalDesktopProbe::default()),
        Arc::new(messaging::MessagingKakaoTalkDesktopProbe::default()),
        Arc::new(messaging::MessagingWeChatDesktopProbe::default()),
        Arc::new(network::NetworkEgressPublicProbe::default()),
        Arc::new(network::NetworkPortForwardProbe::default()),
    ]
}
