// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-OS app binding of the read keys of Agent Harbor's sensitive stores.
//!
//! Normative text: `specs/Sensitive-Store-Key-Custody.md`, KC-AREQ1 ("same-user
//! malware cannot obtain a read key silently") and § Tier 1. This crate is the
//! SDS13 proof of concept that measured, per OS, which mechanism keeps a read
//! key away from a same-user process that is not an Agent Harbor binary. SDS21
//! (Linux), SDS22 (macOS) and SDS23 (Windows) grow it into the Tier-1
//! key-custody service.
//!
//! The model every platform module follows is the spec's: the custodian
//! **never releases a key**. It holds a [`ReadKey`] and answers requests with
//! the result of an operation under it (here a MAC over the request, the
//! smallest operation that proves the caller was served), and only after it has
//! identified the caller's code by what the kernel reports, never by what the
//! caller says.
//!
//! * [`linux`]: a broker on a Unix socket. It identifies the sender of every
//!   request by the kernel-attached `SCM_CREDENTIALS` and `SCM_PIDFD` of that
//!   message and serves only a pinned, root-owned `/nix/store` executable that
//!   is not being traced. [`linux::secret_service`] is the negative control:
//!   any same-user process reads a Secret Service item silently.
//! * macOS and Windows: design notes only, in the spec's per-OS table
//!   (SDS22, SDS23 build them).
//!
//! The client side of the Linux experiments is the `ah-key-custody-probe`
//! binary, which the tests run as separate processes from different files;
//! that is what makes them "different applications" to the custodian.

pub mod budget;
pub mod decision;
pub mod key;
pub mod mask;
pub mod owner_only;
pub mod protocol;
pub mod service;
pub mod stepup;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

pub use budget::{BudgetLimits, ProtectionTier, ReadBudget};
pub use key::ReadKey;
pub use protocol::{Refusal, RefusalCode, Request, Response};
pub use service::{ContentStore, CustodyService};
pub use stepup::{EvidenceStrength, HardwareToken, StepUpGrant, step_up};
