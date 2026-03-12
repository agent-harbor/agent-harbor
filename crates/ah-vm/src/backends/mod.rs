// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Concrete VM orchestrator backend implementations.
//!
//! Each submodule implements the [`VmOrchestrator`](crate::VmOrchestrator) trait
//! for a specific hypervisor or VM management tool.
//!
//! | Module | Backend | Host platform |
//! |--------|---------|---------------|
//! | [`hyperv`] | [Hyper-V](https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/) | Windows |
//! | [`lima`] | [Lima](https://lima-vm.io/) | macOS |
//! | [`qemu_kvm`] | [QEMU/KVM](https://www.qemu.org/) | Linux |

pub mod hyperv;
pub mod lima;
pub mod qemu_kvm;
