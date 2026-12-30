// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared execution profiles (`specs/Execution-Profiles.md`).
//!
//! An execution profile (`[execution-profiles.<name>]`, schema in
//! `ah_config_types::execution_profiles`) describes how one run executes. Every
//! launch path resolves its settings to one contract through this crate:
//!
//! - [`catalog`] collects a profile's layers from one configuration scope;
//! - [`merge`] and [`rules`] merge them field by field — security grants are
//!   intersected across every contributor, never accumulated by union, limits
//!   are narrowed and executor requirements only added;
//! - [`validate`] reports field-level diagnostics (unknown keys, unknown
//!   capabilities, REST-shaped objects that do not parse) without quoting
//!   values;
//! - [`normalize`] splits inline launch fields (`CreateTaskRequest`, scheduled
//!   tasks, delegated agents) into an anonymous profile and caller-owned input,
//!   losslessly;
//! - [`contract`] resolves one launch (profile, binding overrides, explicit
//!   overrides, inline fields) and rejects ambiguous inline/profile duplicates;
//! - [`binding`] keeps a binding's source credential and a profile's released
//!   credential references apart;
//! - [`narrow`] narrows a parent contract for a child;
//! - [`revision`] normalizes a contract into an immutable, content-addressed
//!   revision;
//! - [`preview`] and [`planner`] produce the pure preview, whose dependency
//!   closure comes from the workspace materializer's `plan`;
//! - [`session_policy`] derives a session's governed repositories (remaining
//!   minus parked, plus inherited history) and its repository LLM policy and
//!   bound account (RAR3).
//!
//! - [`admission`] authorizes a resolved contract (untrusted-layer refusals,
//!   the closure against the repository grant, credential release) and seals
//!   it into the content-addressed `ExecutionContract` a run executes under;
//!   persisting it and checking the grants in force are the server's
//!   (`ah_rest_server::admission`).
//!
//! Name collision to avoid: `ah_domain_types::session_supervision::TargetExecutionProfile`
//! is unrelated.

#![deny(missing_docs)]

pub mod admission;
pub mod binding;
pub mod catalog;
pub mod contract;
pub mod contraction_offer;
pub mod db;
pub mod merge;
pub mod narrow;
pub mod normalize;
pub mod planner;
pub mod preparation;
pub mod preview;
pub mod revision;
pub mod rules;
pub mod session_policy;
pub mod sudo_origin;
pub mod validate;

pub use catalog::{ExecutionProfileCatalog, ResolvedProfile};
pub use contract::{ContractError, LaunchSettings, ResolvedExecutionContract, resolve_contract};
pub use normalize::{AnonymousProfile, TaskLaunchInput, Tenancy};
pub use preview::{
    ClosurePlanner, PlannedClosure, PreviewContext, RevisionSource, WorkspaceDirectory,
    WorkspaceRef, WorkspaceSourceRevision, preview,
};
pub use revision::{NormalizedRevision, RevisionDocument, normalize_revision};
pub use session_policy::{
    RepoLlmPolicyInputs, SessionLlmPolicy, SessionRole, park_repositories, park_repository_at,
    parked_repositories, resolve_session_llm_policy,
};
