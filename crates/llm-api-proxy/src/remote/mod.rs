// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote LLM proxy: `llm-api-proxy` run as a long-lived service that the
//! agents of several devices route through
//! (`specs/Remote-LLM-Proxy.md`).
//!
//! - [`ca`]: the proxy's name-constrained CA — generation, fingerprinting,
//!   inspection and the check a device runs before trusting a fetched CA.
//! - [`state`]: the CA state directory (`ca.pem`, `ca-key.pem`, `ca.json`),
//!   generated once and replaced by rotation.
//! - [`auth`]: device-token authentication ([`auth::DeviceTokenVerifier`]).
//! - [`server`]: the TLS-first `serve-remote` listener.

pub mod auth;
pub mod ca;
pub mod server;
pub mod state;

pub use auth::{
    AuthenticatedDevice, DeviceIdentity, DeviceToken, DeviceTokenVerifier, StaticTokenVerifier,
    TokenRejection, TokenVerdict, VerifierError,
};
pub use server::{RemoteProxyConfig, RemoteProxyError, RemoteProxyServer, RouteOverride};
pub use state::{CaMetadata, CaStateDir, ProxyCa};
