// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AREQ ledger (`specs/Manager-Agent.md` § The AREQ Ledger,
//! `FM-AREQ39`..`FM-AREQ44`).
//!
//! Every operator requirement (`<NS>-AREQ<n>`) of every workspace
//! repository, proposed ones included (they are cards too), with the stage it
//! is in. The ledger is computed from current state, never from events
//! (`FM-AREQ40`):
//!
//! - [`source`] and [`workspace`] read each repository's spec cards and
//!   milestones at its role branches and newest release tag, through git;
//! - [`journal`] reads and appends the `ah agent areq track` journal entries;
//! - [`ledger::compute`] turns those into the ledger, a pure function;
//! - [`writes`] are the card writes (propose, approve, reject, withdraw,
//!   edit), each a branch `areq/<kind>-<id>` that [`landing`] pushes;
//!   [`ops`] holds their errors and `track`.
//!
//! The REST server recomputes on a timer and after every write; the
//! `ah agent areq` commands compute it directly from the workspace.

pub mod active_branches;
pub mod card;
pub mod card_edit;
pub mod journal;
pub mod landing;
pub mod ledger;
pub mod milestones;
pub mod ops;
pub mod source;
pub mod spec_edit;
pub mod workspace;
pub mod writes;

pub use ledger::{AreqFilter, GlobalProposals, LedgerInput, LedgerPolicy, StageClock, compute};
pub use workspace::{RolesSource, WorkspaceReader};
