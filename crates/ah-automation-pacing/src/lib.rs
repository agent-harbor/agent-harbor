// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Human-cadence sampling primitives for AH automation
//! (`ah browser`, `ah desktop`, AMPA UI-automation adapters).
//!
//! This crate is the source-of-truth for the timing math that drives
//! human-like input across the agent-harbor automation stack. It is
//! consumed by:
//!
//! - The Electron-hosted Playwright host in `ah browser` (typing cadence,
//!   wrapping `Locator.pressSequentially`).
//! - The forthcoming AMPA UI-automation adapter SDK (cross-process
//!   reuse of the same distributions).
//! - The idle-pacing helper introduced in milestone M9
//!   (`SendWindowScheduler`, `ActiveWindow`, `Density`).
//!
//! ## Milestone status (AH-Browser milestones)
//!
//! - **M7 (Human-cadence typing primitive)** — `typing::TypingCadence`
//!   and the four [`typing::Preset`] variants live here. The JS
//!   bindings that consume them ship with the Electron host once M2/M3
//!   land; until then this crate's Rust sampler is the load-bearing
//!   deliverable and is exercised by the unit tests in
//!   `tests/typing_distribution.rs`.
//! - **M9 (Idle pacing helper)** — `pacing::*` types will land in a
//!   follow-up commit; the module is reserved here so dependent crates
//!   can refer to the path without churning their `Cargo.toml`.

pub mod typing;
