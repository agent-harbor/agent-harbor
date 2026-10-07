// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

mod binaries;
mod daemon;
mod editor_output;
mod evidence;
mod llm_mock;
mod scenario_harness;

pub use editor_output::editor_output_excerpt;
pub use evidence::{EvidenceBundleSummary, EvidenceInput};
pub use llm_mock::LlmMockServer;
pub use scenario_harness::{RestSurfaceKind, ScenarioHarness};

pub use binaries::resolve_or_build_workspace_binary;
