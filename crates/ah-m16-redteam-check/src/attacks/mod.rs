// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executable attack probes — one module per guarantee class. Each probe
//! drives REAL production security code against the live hosted cell (or the
//! real billing-authority DB) and returns a [`crate::catalog::ProbeOutcome`]
//! (Refuted when the guarantee holds, Confirmed on a real violation).

pub mod billing;
pub mod cross_tenant;
pub mod privilege;
pub mod rls_bypass;
