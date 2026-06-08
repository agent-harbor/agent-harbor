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
//! - **M8 (Mouse motion primitive)** — `mouse::MouseMotion` and the
//!   three [`mouse::Preset`] variants live here. Cubic-bezier path
//!   generation with control-point jitter, overshoot-and-correct, and
//!   strictly-monotonic timestamps. Same deferred-JS-binding shape as
//!   M7: the Rust sampler is the load-bearing deliverable; the JS
//!   port consumed by the Electron host lands with M2/M3.
//! - **M9 (Idle pacing helper)** — `pacing::ActiveWindow`,
//!   `pacing::Density`, `pacing::SendWindowScheduler`, and the
//!   `pacing::wait_for_natural_send_window` async helper live here.
//!   Timezone-aware via `chrono-tz`; cool-down sampling is exponential
//!   so the inter-send pattern matches a Poisson-process-like rhythm.
//!   Same deferred-JS-binding shape as M7/M8: the Rust API is the
//!   load-bearing deliverable; the JS port consumed by the Electron
//!   host (`ah.pacing.wait_for_natural_send_window`) lands with M2/M3.

pub mod mouse;
pub mod pacing;
pub mod typing;
