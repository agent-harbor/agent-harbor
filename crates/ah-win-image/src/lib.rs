// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows PE-image inspection and launcher-stub resolution.
//!
//! Both halves of the Windows sandbox need this logic and must agree on it:
//!
//! - the launcher (`ah-sandbox-windows` / `ah-cli`) decides whether it can
//!   inject the interpose shim into the process it is about to start, and
//! - the shim itself (`ah-sandbox-interpose-shim`) makes the same decision
//!   for every child a sandboxed process spawns.
//!
//! Disagreement between the two is a silent isolation hole, so the rules
//! live here once.
//!
//! The crate is intentionally dependency-free: it is linked into a cdylib
//! that Detours loads into arbitrary processes, where pulling in a
//! dependency tree would be a liability.

pub mod activation_policy;
pub mod launcher_stub;
pub mod pe_arch;
