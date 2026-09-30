// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy M0 architecture contract and subprocess cost-model harness.
//!
//! This crate deliberately does **not** define the production Active Proxy
//! logical-item model, correction protocol, or process supervisor. Those belong
//! to milestones M2, M4, and PluginHost X10. The subprocess fixture exists only
//! to measure the architectural cost envelope selected by M0.

pub mod architecture;
pub mod benchmark;
pub mod cli;

pub use architecture::{
    ArchitectureContract, ArchitectureError, InvocationGranularity, ProcessTrust, ResponseDataPath,
    RuntimeBoundary, TransactionOwnership, TransportContract, validate_normative_documents,
};
pub use benchmark::{
    BenchmarkError, BenchmarkPlan, BenchmarkReport, CostHarness, Distribution, FixtureCommand,
    FixtureLifecycleProbe, FixtureOperation, Measurement, MeasurementKind, PlatformIdentity,
    PreparedLifecycleProbe, ReleaseBudget,
};
pub use cli::{
    COST_BENCH_USAGE, CostBenchArgumentError, CostBenchCommand, parse_cost_bench_arguments,
};
