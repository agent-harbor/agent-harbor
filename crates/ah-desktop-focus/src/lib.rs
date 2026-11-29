// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The primary TUI dashboard and the focus of its host window (AUL-AREQ2, M11).
//!
//! Three pure parts, each testable without a window manager:
//!
//! - [`dashboard_registry`]: the per-user registry, leases, liveness and the
//!   choice of the primary dashboard.
//! - [`host_window`]: the walk from a dashboard to the window that hosts it, and
//!   the refusal to guess a window.
//! - [`focus`]: the fail-soft outcome vocabulary and the throttle in front of a
//!   raise.
//! - [`viewer_registry`]: the per-user registry of session viewers and the
//!   order an intent for a session is delivered in (M9e).
//!
//! The operating-system enumerations and the raise itself are supplied by the
//! daemon and the platform code; they are NEEDS-LIVE and are not in this crate.
//! Spec: `specs/Handling-AH-URL-Scheme.md`, "The primary dashboard".

pub mod dashboard_registry;
pub mod focus;
pub mod host_window;
pub mod viewer_registry;
