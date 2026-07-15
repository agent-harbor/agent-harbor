// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Post-merge resolution of the effective Extra set and the EX3 monotonic policy
//! floor.
//!
//! The implementation now lives in [`ah_extras::floor`] so the CLI, the launch
//! path, and the REST server share one definition of the security-critical
//! floor. This module re-exports it for the historical `ah_cli::extras_resolve`
//! path used across the EX3/EX4 tests and the launch seam.

pub use ah_extras::floor::{
    EXTRAS_DEFAULT_KEY, ExtraClampDiagnostic, LayeredDefault, compose_layered_default_with_floor,
    layered_default_contributions, ref_identity, resolve_extras,
};
