// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote LLM proxy: `llm-api-proxy` run as a long-lived service that the
//! agents of several devices route through
//! (`specs/Remote-LLM-Proxy.md`).
//!
//! - [`ca`]: the proxy's name-constrained CA — generation, fingerprinting,
//!   inspection and the check a device runs before trusting a fetched CA.

pub mod ca;
