// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Agent Harbor inference node ([`specs/Inference-Node.md`]).
//!
//! The node composes upstream inference engines (llama.cpp, vLLM, SGLang,
//! Speaches, Kokoro, vLLM-Omni, SGLang-Omni, and Agent Harbor's talker server)
//! behind one control and health API, and it manages the model files those
//! engines load. This crate is the node's library; the `ah-inference-node`
//! binary is a thin command line over it.
//!
//! The modules map onto the spec's requirements:
//!
//! - [`catalog`]: the pinned model catalog (IN-AREQ2, IN-AREQ13).
//! - [`models`]: download, verification, cache and pruning of model files
//!   (IN-AREQ3).
//! - [`config`]: the node's configuration file, including the per-engine GPU
//!   plan (IN-AREQ7), CPU weights (IN-AREQ8), and commercial license gate
//!   (IN-AREQ13).
//! - [`gpu`]: the GPU inventory and the start-time GPU check (IN-AREQ7).
//! - [`engines`]: how each engine is started (IN-AREQ1).
//! - [`front`]: the key-checking front for engines without key support
//!   (IN-AREQ9).
//! - [`supervisor`]: preparing, starting, watching and restarting engines
//!   (IN-AREQ2, IN-AREQ6 to IN-AREQ8, IN-AREQ13).
//! - [`server`]: the control API: health, manifest, load and models
//!   (IN-AREQ3, IN-AREQ4, IN-AREQ6, IN-AREQ9, IN-AREQ13).
//!
//! [`specs/Inference-Node.md`]: https://github.com/agent-harbor/agent-harbor/blob/agents/specs/Inference-Node.md

pub mod catalog;
pub mod config;
pub mod engines;
pub mod front;
pub mod gpu;
pub mod models;
pub mod server;
pub mod supervisor;
