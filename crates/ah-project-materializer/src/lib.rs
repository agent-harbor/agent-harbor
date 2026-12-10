// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The project materializer protocol: the client, the preparer that holds
//! every materializer to the same checks, the adapter side, and the
//! conformance suite.
//!
//! A project materializer maps a workspace's project selection to a pinned
//! repository layout through four operations — `describe`, `resolve`, `plan`,
//! `materialize` — each one JSON request on stdin and one JSON response on
//! stdout (`specs/Workspace-Repositories.md` §"Project materializer
//! protocol"; schema `specs/Schemas/project-materializer.v1.schema.json`).
//! Agent Harbor owns the protocol and the authorization; materializers own
//! their membership and build conventions. The plain Git adapter
//! (`ah-git-materializer`) is the reference implementation.
//!
//! The Rust types are named `ProjectMaterializer*`;
//! `ah_delegated_agent_workspace::Materializer`, which builds a delegated
//! agent's workspace from its template, is unrelated.

#![deny(missing_docs)]

pub mod adapter;
pub mod canonical;
pub mod capability;
pub mod client;
pub mod conformance;
pub mod credential_store;
pub mod credentials;
pub mod egress;
pub mod error;
pub mod invocation;
pub mod preparer;
pub mod protocol;
pub mod registry;
pub mod schema;
pub mod snapshots;
pub mod track;
pub mod validate;
pub mod verify;

pub use client::{CancelToken, Isolation, ProjectMaterializerClient};
pub use credential_store::DirectoryCredentialSource;
pub use credentials::{
    CredentialGrant, CredentialRelease, CredentialSource, RepositoryCredential, ResolveScope,
};
pub use egress::{EgressGuard, EgressRefusal};
pub use error::ProjectMaterializerError;
pub use invocation::InvocationKey;
pub use preparer::{
    AuthorizedPlan, EffectObserver, Materialized, PreparerDirs, PreparerEffect, PreparerOptions,
    ProjectMaterializerPreparer,
};
pub use registry::{ProjectMaterializerDescriptor, ProjectMaterializerRegistry};
