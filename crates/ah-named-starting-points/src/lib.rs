// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Named starting-point definitions (`specs/Named-Starting-Points.md`
//! § "Definition"; campaign milestone NSP1).
//!
//! - [`definition`]: one `[starting-points.<name>]` table, validated, with a
//!   refusal per fault that names its field and reason.
//! - [`catalog`]: the definitions one workspace's configuration holds (the
//!   workspace file and the DB workspace layer only).
//! - [`resolve`]: a definition resolved to WA3's
//!   `WorkspaceStartingPointDescriptor` through the materializer's
//!   `describe` and `plan`.
//! - [`stale`]: whether a prepared starting point is still current.
//! - [`prepare`]: preparing a starting point end to end (materialize,
//!   produce through the cache backend, record, publish a baseline) and
//!   keeping it current, one updater per key (NSP3).
//! - [`contraction`]: sessions that keep only some of a starting point's
//!   repositories, with the caches that follow them and the contraction
//!   record of their admitted contract (NSP4).
//! - [`delivery`]: a target's declaration of whether it offers reusable
//!   images, the delivery path that follows, and delivering a session's
//!   starting point as a bundle to a target that offers none (NSP7).
//! - [`aws_delivery`]: an AWS session's starting point: the session base
//!   image where the account and region hold it, a plain base image and a
//!   bundle where they do not (NSP10), and a session run on a plain base
//!   instance (CVA-AREQ3).
//! - [`session_guest`]: turning a plain Ubuntu machine into a session guest
//!   over a delivery channel: the image template's provisioning and the
//!   enrollment payload's transient handoff (CVA-AREQ3).

#![deny(missing_docs)]

pub mod aws_delivery;
pub mod catalog;
pub mod contraction;
pub mod definition;
pub mod delivery;
pub mod prepare;
pub mod resolve;
pub mod session_guest;
pub mod stale;

pub use catalog::{CatalogEntry, DefinitionCatalog};
pub use contraction::{
    CachePath, ClosurePlan, ImageLayerSource, PreparedSession, SESSION_CACHE_DIR, SessionStart,
    content_outside_repositories, plan_contraction, plan_path_contraction,
    untracked_on_cone_levels,
};
pub use definition::{
    CacheMode, DefinitionRefusal, RefusalReason, Selection, StartingPointDefinition,
    parse_definition,
};
pub use delivery::{
    DeliveryBundle, DeliveryError, DeliveryPath, DeliveryReport, LocalTarget, SessionDelivery,
    SshTarget, TargetChannel, TargetDeclaration, TargetOutput, choose_delivery, deliver,
    export_delivery,
};
pub use prepare::{
    PreparationOutcome, PreparationRequest, PreparationState, PrepareError, Preparer, Publication,
    SessionCacheBackends, ShippedSessionBackends, UpdaterKey, WhenBusy, select_backend,
};
pub use resolve::{NamedStartingPointResolution, PathFocus, ResolveError, resolve_definition};
pub use stale::{
    Freshness, GitLsRemote, PreparationStamp, RecordedRefHeads, StaleReason, StampStore,
    TrackedRefHeads,
};
