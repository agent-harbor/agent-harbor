// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared editor end-to-end harness for Agent Harbor IDE integrations.
//!
//! This crate intentionally owns only the cross-editor pieces: real daemon and
//! LLM mock lifecycle, evidence bundle shape, the Vim/Emacs `EditorHost`
//! contract, and page-object type stubs. Editor-specific crates provide the
//! actual host adapters.

pub mod harness;
pub mod host;
pub mod page_objects;

pub use harness::{
    EvidenceBundleSummary, EvidenceInput, LlmMockServer, RestSurfaceKind, ScenarioHarness,
    editor_output_excerpt, resolve_or_build_workspace_binary,
};
pub use host::{EditorHost, Screen};
pub use ide_e2e_harness_macros::scenario_test;
