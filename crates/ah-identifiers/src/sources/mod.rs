// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Registry sources and the updates they push.
//!
//! `specs/Clickable-Identifiers.md` § "Registry sources": every source adds
//! and removes entries, and each change bumps the registry's generation. A
//! source does not touch the registry's tables itself: it produces
//! [`SourceUpdate`]s, which the annotation stage applies with
//! [`crate::Registry::apply`] and answers (probing its miss table with the keys
//! an addition registers, retracting the targets a removal names). A new
//! source therefore adds code here and nothing in the stage or the clients.

pub mod files;

use crate::kind::{EntryRef, Kind};
use crate::registry::{DocTarget, RegistryKey};

/// One change a source pushes to the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceUpdate {
    /// A workspace file now exists (workspace-relative path).
    AddFile(String),
    /// A workspace file no longer exists.
    RemoveFile(String),
    /// A milestone, issue or requirement definition appeared.
    AddDoc(Kind, DocTarget),
    /// A milestone, issue or requirement definition went away.
    RemoveDoc(Kind, DocTarget),
    /// A commit became reachable (its full object name).
    AddCommit(Vec<u8>),
    /// A commit is no longer reachable.
    RemoveCommit(Vec<u8>),
    /// A session came into scope, with the spellings of its names and handles
    /// that link.
    AddSession {
        /// The session id's bytes.
        id: Vec<u8>,
        /// The spellings that link, the display handle first.
        spellings: Vec<String>,
    },
    /// A session left scope.
    RemoveSession(Vec<u8>),
}

/// What applying a [`SourceUpdate`] changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// The entry an addition registered (`None` when it was already there,
    /// so nothing new can resolve).
    pub added: Option<EntryRef>,
    /// The keys the added entry is registered under (what the miss table is
    /// probed with).
    pub added_keys: Vec<RegistryKey>,
    /// The target key of the entry a removal took out, for a retraction.
    pub removed_target: Option<String>,
}
