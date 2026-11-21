// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cache algebra (`specs/Named-Starting-Points.md` § "Cache algebra";
//! campaign milestone NSP2).
//!
//! Agent Harbor treats caches abstractly (NSP-AREQ4): a **cache backend**
//! produces, combines, compares, contracts and transports opaque artifacts,
//! and Agent Harbor reads only their identities, members, content digests,
//! parents and the backend's explanations.
//!
//! - [`protocol`] and [`schema`]: the wire form (version 1) and its published
//!   JSON Schema, `specs/Schemas/cache-backend.v1.schema.json`.
//! - [`CacheBackend`]: the Rust form of the contract.
//! - [`adapter`]: the backend side of the wire form (a process's `main`).
//! - [`client`]: the Agent Harbor side ([`client::WireBackend`]), over a
//!   backend process or an in-process backend.
//! - [`reference`]: the whole-workspace default backend and the composable
//!   reference backend, and the deliberate faults the suite must reject.
//! - [`registry`]: which backend a declaration names.
//! - [`records`]: artifact records, whose identities are never reused for
//!   different contents.
//! - [`conformance`]: the laws every backend must pass.

#![deny(missing_docs)]

pub mod adapter;
pub mod backend;
pub mod client;
pub mod conformance;
pub mod digest;
pub mod protocol;
pub mod records;
pub mod reference;
pub mod registry;
pub mod schema;

pub use backend::CacheBackend;
pub use protocol::CacheMode;
