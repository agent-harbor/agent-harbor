// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

mod binaries;
mod daemon;
mod evidence;
mod llm_mock;
mod scenario_harness;

pub use evidence::{EvidenceBundleSummary, EvidenceInput};
pub use llm_mock::LlmMockServer;
pub use scenario_harness::{RestSurfaceKind, ScenarioHarness};

pub(crate) use binaries::resolve_or_build_workspace_binary;
