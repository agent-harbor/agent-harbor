// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Agent Harbor inference node ([`specs/Inference-Node.md`]).
//!
//! The node composes upstream inference engines (llama.cpp, Speaches, Kokoro
//! and Agent Harbor's talker server) behind one control and health API, and it
//! manages the model files those engines load. This crate is the node's
//! library; the `ah-inference-node` binary is a thin command line over it.
//!
//! The modules map onto the spec's requirements:
//!
//! - [`catalog`]: the pinned model catalog (IN-AREQ2).
//! - [`models`]: download, verification, cache and pruning of model files
//!   (IN-AREQ3).
//! - [`config`]: the node's configuration file, including the per-engine GPU
//!   plan (IN-AREQ7) and CPU weights (IN-AREQ8).
//!
//! [`specs/Inference-Node.md`]: https://github.com/agent-harbor/agent-harbor/blob/agents/specs/Inference-Node.md

pub mod catalog;
pub mod config;
pub mod models;
