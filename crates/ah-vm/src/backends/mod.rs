// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Concrete VM orchestrator backend implementations.
//!
//! Each submodule implements the [`VmOrchestrator`](crate::VmOrchestrator) trait
//! for a specific hypervisor or VM management tool.
//!
//! | Module | Backend | Host platform |
//! |--------|---------|---------------|
//! | [`lima`] | [Lima](https://lima-vm.io/) | macOS |

pub mod lima;
