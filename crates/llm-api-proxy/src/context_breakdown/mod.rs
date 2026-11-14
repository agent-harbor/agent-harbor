// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-demand context breakdown, where the plaintext is
//! (`specs/LLM-Request-Capture.md` LRC-AREQ4).
//!
//! The proxy that serves a request keeps the body of each capture session's
//! latest completed `main` request in memory ([`store`]), counts its tokens
//! offline ([`tokenizers`]) and answers asks for the breakdown ([`holder`]):
//! from the hub through the remote proxy's poll ([`hub`]), or from the
//! recorder's channel for a local capture ([`local`]).

pub mod holder;
pub mod hub;
pub mod local;
pub mod store;
pub mod tokenizers;

pub use holder::{ContextAsk, ContextFailure, ContextHolder, HoldCompleted, REFRESH_MIN_INTERVAL};
pub use store::{BodyStore, StoreLimits, Unavailable};
