// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reusable amp thread-actor protocol server core.
//!
//! This crate began as a standalone POC backend (`src/main.rs`) that speaks just
//! enough of the amp RivetKit / thread-actor protocol to drive a REAL amp-cli to
//! its native "Approval Required" surface with only the LLM mocked. The wire
//! protocol was reverse-engineered first-hand from the amp SEA binary JS — see
//! `SPEC.md`.
//!
//! To avoid copy-paste duplication, the server core is exposed here as a library
//! so BOTH the standalone `amp-poc-backend` binary AND `llm-api-proxy` can mount
//! the same endpoints and drive the identical tool_lease → approval → result
//! flow. The binary is a thin wrapper (`src/main.rs`) around [`amp_proto`].
//!
//! - [`bare_engine`] — the RivetKit engine BARE codec (unit-tested).
//! - [`amp_proto`] — HTTP bootstrap handlers, the userActor engine WS, the
//!   thread-actor JSON-RPC WS, and the [`amp_proto::Driver`] state machine, plus
//!   [`amp_proto::amp_routes`] / [`amp_proto::merge_amp_routes`] router builders.

pub mod amp_proto;
pub mod bare_engine;

pub use amp_proto::{
    AmpProtoConfig, AmpScenarioRole, AmpScenarioTurn, AmpState, PromptHook, PromptResolver,
    amp_routes, merge_amp_routes,
};
