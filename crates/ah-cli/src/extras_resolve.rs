// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Effective-Extra-set resolution for the CLI launch seam.
//!
//! The LIVE launch resolution is the **EX12 enablement resolver**
//! ([`resolve_enablement`]): over the merged `extras` fragment (EX11 key model
//! `extras.<name>.enabled`), it produces the effective set = union base +
//! `--with`/`--without` + disabled/entitlement clamps + `affects_sessions`
//! routing. The `ah` CLI local launch path
//! ([`crate::agent::extras_launch::resolve_launch_enablement`]) uses it directly,
//! off the EX3 `[extensions] default` array model.
//!
//! The EX3 monotonic policy **floor** ([`compose_layered_default_with_floor`])
//! is NOT retired: because configuration arrays merge wholesale, the floor is
//! still the live self-grant protection for the file-based `[extensions] default`
//! array, which the launch path bridges into the `enabled` key model under the
//! floor before running the resolver. Its `resolve_extras` union/override helper
//! is reused by both the EX12 [`resolve_enablement`] and the EX14 per-role
//! resolver, so the union/override/dedup semantics have one definition.
//!
//! The floor implementation lives in [`ah_extras::floor`] and the resolver in
//! [`ah_extras::enablement`] so the CLI, the launch path, and the REST server
//! share one definition; this module re-exports them for the
//! `ah_cli::extras_resolve` path used across the EX3/EX4/EX12 tests and the
//! launch seam.

pub use ah_extras::enablement::{
    DisabledExclusion, EntitlementRefusal, ExtraFacts, ResolvedEnablement, resolve_enablement,
};
pub use ah_extras::floor::{
    EXTENSIONS_DEFAULT_KEY, ExtraClampDiagnostic, LayeredDefault,
    compose_layered_default_with_floor, compose_layered_default_with_floor_in,
    layered_default_contributions, ref_identity, resolve_extras,
};
