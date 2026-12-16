// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The service-neutral core of Agent Harbor's cloud environments and
//! sessions (`specs/Cloud-Environments.md`).
//!
//! * [`declaration`]: `.agents/cloud-environments.toml`, the workspace's one
//!   declaration of its environments and CPAF artifact families (CENV-D5);
//! * [`access`]: the CPAF access fragment, the credential and restore steps
//!   every service's setup runs;
//! * [`render`]: the pure function from a declared environment to one
//!   service's artifacts, and the rendered digest a binding records;
//! * [`service`]: the five services and their credential tiers.

pub mod access;
pub mod declaration;
pub mod render;
pub mod service;

pub use access::{AccessError, AccessFragment, resolve_access};
pub use declaration::{DECLARATION_PATH, Declaration, DeclarationError, DeclaredEnvironment};
pub use render::{Destination, RenderedArtifact, RenderedEnvironment, render};
pub use service::{CredentialTier, ServiceId, UnknownService};
