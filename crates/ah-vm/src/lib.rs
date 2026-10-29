// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VM orchestration trait and types for Agent Harbor.
//!
//! This crate defines the [`VmOrchestrator`] trait, a low-level, AH-agnostic
//! abstraction over virtual machine backends (Lima, QEMU/KVM, Hyper-V,
//! VirtualBox, etc.). Implementations provide a uniform API for creating,
//! managing, and interacting with virtual machines regardless of the
//! underlying hypervisor or orchestration tool.
//!
//! The trait is **synchronous** by design: implementations internally enforce
//! timeouts and non-blocking behavior while keeping the caller-facing API
//! straightforward for CLI/TUI consumers.
//!
//! # Design principles
//!
//! - **AH-agnostic surface**: No Agent Harbor domain concepts (starting points,
//!   task IDs, sessions) leak into the trait. Callers work with generic VMs,
//!   images, and commands.
//! - **Common denominators**: Methods reflect capabilities present across
//!   Lima/QEMU/VirtualBox/Hyper-V, enabling portable automation.
//! - **Optional snapshots**: Some backends have robust snapshot support
//!   (VirtualBox, Hyper-V, QEMU with qcow2). The snapshot methods default to
//!   returning [`VmError::NotAvailable`] so backends that lack the feature
//!   remain fully conformant.
//! - **SSH as common interface**: Most VM orchestrators expose SSH; the trait
//!   surfaces this as a first-class endpoint for both exec and file transfer.
//!
//! # References
//!
//! - [VM-Orchestration-Overview.md](https://github.com/agent-harbor/agent-harbor/blob/main/specs/VM-Orchestration/VM-Orchestration-Overview.md)

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod backends;
// Note: the `bootstrap` module (which ran `ah webui` inside the VM and
// proxied tasks over its REST API) was removed in M4 of
// `specs/Dev-VM-Sessions.md`. The M4–M6 host-daemon-driven SSH-R
// flow it temporarily replaced was retired in LR4. The current
// mint+enroll+QUIC-dispatch flow lives in
// `ah_cli::agent::vm_provisioning`.
pub mod images;
pub mod mock;
pub mod orchestrator;
// Single portable `$PATH` lookup shared by every backend's "is this helper
// tool installed?" probe. Crate-internal: it is an implementation detail of the
// backends, not part of the orchestrator surface.
pub(crate) mod path_lookup;
pub mod provision;
#[cfg(test)]
mod test_env;

pub use orchestrator::*;
