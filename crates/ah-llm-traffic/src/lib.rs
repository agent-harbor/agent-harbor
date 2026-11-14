// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The LLM traffic visualizer's model (`specs/LLM-Traffic-Visualizer.md`).
//!
//! A session's LLM traffic is read from its AHR session events: the
//! `LlmTraffic` chunks the proxy captured (redacted) and the `LlmRequest`
//! metadata of every inference call. [`TrafficView`] assembles them
//! incrementally into exchanges, parses each per provider API ([`parse`]),
//! groups them into conversation threads laid out in lanes ([`threads`]),
//! filters them ([`TrafficFilter`]) and exports them ([`export`]). The REST
//! server, the CLI and the terminal UI all build on it, so they cannot
//! disagree about what an exchange is.

pub mod export;
pub mod filter;
pub mod model;
pub mod parse;
pub mod sources;
pub mod threads;
pub mod view;

pub use filter::TrafficFilter;
pub use model::*;
pub use view::TrafficView;
