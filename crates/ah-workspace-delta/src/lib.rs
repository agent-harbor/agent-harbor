// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-environment workspace delta computation for Agent Harbor.
//!
//! This crate handles delta computation and application for the
//! cross-environment delta application feature. It provides:
//!
//! - **Ancestor commit search**: Walk backwards through VCS history to find
//!   the nearest ancestor commit that has a cached starting point. This is
//!   used to minimise the amount of work needed when launching a new agent
//!   session — rather than building from scratch, we start from the closest
//!   cached state and apply only the delta.
//!
//! - **Working copy delta computation**: Compute a layered delta from an
//!   ancestor commit to the current working copy state, covering committed
//!   changes, staged changes, unstaged changes, and optionally untracked
//!   files.
//!
//! - **Environment compatibility checking**: Determine whether "dirty mode"
//!   (direct working copy transfer) is safe between two environments, based
//!   on architecture, OS, and distro compatibility.
//!
//! - **Post-delta build execution**: After applying a delta, optionally run
//!   a user-configured build command to warm build caches. The build command
//!   is intentionally opaque — the user provides the exact shell command and
//!   we do not attempt to detect or optimise for any specific build system.
//!
//! # Architecture
//!
//! All VCS operations go through the `ah-repo` crate's `VcsRepo` abstraction,
//! ensuring multi-VCS support (Git, Hg, Bzr, Fossil) and testability.
//! Starting point queries go through the `ah-starting-point` crate's
//! `StartingPointProvider` trait.
//!
//! # Testing
//!
//! Tests create temporary git repos with known history and verify correct
//! ancestor search behavior and delta computation. The `StartingPointProvider`
//! is stubbed with an `InMemoryStartingPointProvider` that returns starting
//! points only for pre-configured commit hashes.

pub mod ancestor;
pub mod apply;
pub mod build;
pub mod compute;
#[cfg(feature = "remote")]
pub mod remote;

pub use ancestor::{
    AncestorMatch, AncestorSearchError, EnvironmentInfo, find_nearest_ancestor_with_starting_point,
    is_dirty_mode_compatible,
};
pub use apply::{DeltaApplicationResult, DeltaApplyError, LayerApplicationResult, apply_delta};
pub use build::{
    ApplyAndBuildError, BuildConfig, BuildError, BuildResult, apply_delta_and_build,
    run_post_delta_build,
};
pub use compute::{
    BinaryFileEntry, DeltaComputeError, DeltaConfig, DeltaLayer, UntrackedFile, WorkspaceDelta,
    compute_workspace_delta,
};
#[cfg(feature = "remote")]
pub use remote::{ApplyDeltaResponse, RemoteDeltaError, apply_delta_remote};
