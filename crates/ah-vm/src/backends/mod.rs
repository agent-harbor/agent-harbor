// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Concrete VM orchestrator backend implementations.
//!
//! Each submodule implements the [`VmOrchestrator`](crate::VmOrchestrator) trait
//! for a specific hypervisor or VM management tool.
//!
//! | Module | Backend | Host platform | Guest |
//! |--------|---------|---------------|-------|
//! | [`hyperv`] | [Hyper-V](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/) | Windows | Windows / Linux |
//! | [`lima`] | [Lima](https://lima-vm.io/) | macOS | Linux |
//! | [`qemu_kvm`] | [QEMU/KVM](https://www.qemu.org/) | Linux | Linux / Windows |
//! | [`tart`] | [Tart](https://github.com/cirruslabs/tart) | macOS (Apple Silicon) | macOS / Linux ARM |
//! | [`utm`] | [UTM](https://github.com/utmapp/UTM) | macOS (Apple Silicon) | Windows ARM |
//! | [`wsl`] | [WSL2](https://learn.microsoft.com/en-us/windows/wsl/) | Windows | Linux |
//!
//! ### M17 additions (Tart / UTM / WSL)
//!
//! [`tart`], [`utm`], and [`wsl`] are AH-side ports of the Nim
//! `vm-harness` backends in `metacraft-labs/vm-harness/src/vm_harness/
//! backends/`. They mirror the Nim implementations' external command
//! sequences one-for-one so output artifacts produced by either port pass
//! the cross-language byte-identical-output gate (see M10 reference data).
//!
//! These three backends also exercise the new `provision_baseline` /
//! `revert_to_baseline` lifecycle primitives on the [`VmOrchestrator`]
//! trait — the "two-tier reset" pattern from
//! [`VM-Harness-Design.md`](https://github.com/metacraft-labs/reprobuild-specs/blob/main/VM-Harness-Design.md)
//! that the older Lima / Hyper-V / QEMU backends inherit via the default
//! trait implementation (which delegates to `create_vm` + `start_vm`).

pub mod docker;
pub mod gosti;
pub mod hyperv;
pub mod lima;
pub mod qemu_kvm;
mod ssh_archive;
pub mod tart;
pub mod utm;
pub mod wsl;

/// `<tool> --version`, bounded by
/// [`ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT`]: a tool that
/// never answers is killed (with its process group) and the probe fails with
/// a warning naming the command line.
pub(crate) fn tool_version_probe(
    command: std::process::Command,
) -> Result<std::process::Output, ah_proc_contain::bounded_output::ProbeError> {
    ah_proc_contain::bounded_output::probe_output(
        command,
        ah_proc_contain::bounded_output::VERSION_PROBE_TIMEOUT,
    )
    .inspect_err(|error| {
        if !error.is_not_found() {
            tracing::warn!(error = %error, "VM tool version probe failed");
        }
    })
}
