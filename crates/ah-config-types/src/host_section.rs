// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's reading of a **machine-wide section**: one whose keys are
//! `host` scope (`crate::key_scopes`; `specs/Configuration.md` § "Key
//! scopes: daemon-wide and task-scoped keys"), which the per-user daemon (and
//! `ah server start`) reads for its own behaviour: `[repository-fetcher]`,
//! `[badges]` and `[vcs-activity-metrics]`.
//!
//! Which layers such a key may come from is the scope declaration's, applied
//! by the loader: `config-core` removes a value a workspace file (at any
//! revision), a database layer, a repository's files or an undeclared process
//! input set, records it and warns once, before pins and the policy floor. So
//! every layer this module is handed carries only values the daemon reads. A
//! section read this way implements [`HostSection`]; [`resolve_host_section`]
//! merges its layers key by key and validates the result.

use serde::de::DeserializeOwned;

use crate::policy_floor::ScopeRef;

/// A key of a machine-wide section whose value is out of range or
/// malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionKeyError {
    /// The dotted key (`repository-fetcher.interval`).
    pub key: String,
    /// Why the value is refused. Never the value of a secret: the sections
    /// read this way hold none.
    pub message: String,
}

impl std::fmt::Display for SectionKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.key, self.message)
    }
}

impl std::error::Error for SectionKeyError {}

/// A machine-wide section of `host` keys.
///
/// Every field of the written form is an `Option` (`None`: not set in this
/// layer), so layers overlay key by key.
pub trait HostSection: DeserializeOwned + Default + Clone {
    /// The section's top-level key (`repository-fetcher`).
    const SECTION: &'static str;
    /// The section after validation.
    type Settings;

    /// The dotted keys this layer's section sets, in declaration order.
    fn set_keys(&self) -> Vec<&'static str>;

    /// Lay `higher` over `self`: a key `higher` sets replaces this one's.
    fn overlay(&mut self, higher: &Self);

    /// Parse and range-check the merged section; the first refused key is
    /// the error.
    fn validate(&self) -> Result<Self::Settings, SectionKeyError>;
}

/// One configuration layer's section and the scope it came from, lowest
/// precedence first in a slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSectionLayer<T> {
    /// The layer's scope, with the trust tier it was loaded at.
    pub scope: ScopeRef,
    /// What the layer set.
    pub section: T,
}

impl<T: HostSection> HostSectionLayer<T> {
    /// The section of a whole layer document (one `config_core::ResolvedLayer`'s
    /// `json`), or `None` when the layer has no such table.
    ///
    /// A malformed section is an error, not an absence: a layer that tried to
    /// set a key and failed must not silently fall back to a lower layer (the
    /// schema gate refuses such a layer at load time anyway).
    pub fn from_layer_document(
        scope: ScopeRef,
        document: &serde_json::Value,
    ) -> Result<Option<Self>, serde_json::Error> {
        let Some(section) = document.get(T::SECTION) else {
            return Ok(None);
        };
        if section.is_null() {
            return Ok(None);
        }
        let section = T::deserialize(section)?;
        Ok(Some(Self { scope, section }))
    }
}

/// A section as the daemon reads it ([`resolve_host_section`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHostSection<S> {
    /// The validated settings; `None` fields leave the reader's defaults.
    pub settings: S,
}

/// Resolve a machine-wide section from the configuration's layers (lowest
/// precedence first, as `config_core::Resolved::layers` lists them).
///
/// The layers are merged key by key in precedence order. Neither the scope
/// nor pins (`enforced`) need anything here: each layer document is the one
/// `config-core` left after removing the values the keys' scope does not
/// admit and masking the keys a lower layer pinned
/// (`config_core::ResolvedLayer::json`), so a value reaches this function only
/// from a layer the daemon reads, and a pinned key only from its pinning
/// layer and the layers below it. The merged section is then validated; a
/// refused value is the error, so a reader never runs on a value the user did
/// not write.
pub fn resolve_host_section<T: HostSection>(
    layers: &[HostSectionLayer<T>],
) -> Result<ResolvedHostSection<T::Settings>, SectionKeyError> {
    let mut merged = T::default();
    for layer in layers {
        merged.overlay(&layer.section);
    }
    Ok(ResolvedHostSection {
        settings: merged.validate()?,
    })
}
