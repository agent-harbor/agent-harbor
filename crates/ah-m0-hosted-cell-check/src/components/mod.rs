// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The four runtime components of the minimal hosted cell, each driven against
//! the REAL production code on the multi-node NixOS-in-Incus harness.

pub mod api_replica;
pub mod exec_ingress;
pub mod per_session_vm;
