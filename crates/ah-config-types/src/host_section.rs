// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's reading of a **machine-wide section**: one the per-user
//! daemon (and `ah server start`) takes only from the system file, the
//! account's managed file and the user's own file
//! (`specs/Configuration.md` § "`[repository-fetcher]` Section", RSF-M1
//! amendment 27, and § "`[badges]` Section", badge M6).
//!
//! The daemon is not a per-workspace process: the configuration it loads at
//! start reflects the directory it happened to be started from, and a
//! repository's file, a workspace file (even at its enrolled revision), a
//! database layer, the environment it inherited or a command line is no
//! more the user's say over a machine-wide background job. A section read
//! this way implements [`HostSection`]; [`resolve_host_section`] merges the
//! layers the daemon reads key by key and lists every value another layer
//! set, so the reader can log it.
//!
//! This is the interim form of the `host` key scope that
//! `specs/Configuration.md` § "Key scopes" proposes (CKS-M1 replaces
//! [`DAEMON_SCOPE_TAGS`] with one declaration table).

use serde::de::DeserializeOwned;

use crate::policy_floor::ScopeRef;

/// The configuration scopes the daemon reads a machine-wide section from
/// (`config_core::Scope::policy_tag` spellings): the system file, the
/// account's managed file and the user's own file.
pub const DAEMON_SCOPE_TAGS: [&str; 3] = ["system", "managed", "user"];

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

/// A section the daemon reads only from [`DAEMON_SCOPE_TAGS`].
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

/// A value a layer set that the daemon did not take, because the layer is
/// not one of [`DAEMON_SCOPE_TAGS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredHostKey {
    /// The dotted key.
    pub key: &'static str,
    /// The scope that set it (`repo`, `workspace-file`, …).
    pub scope: String,
}

/// A section as the daemon reads it ([`resolve_host_section`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHostSection<S> {
    /// The validated settings; `None` fields leave the reader's defaults.
    pub settings: S,
    /// Every value a layer the daemon does not read set, to report.
    pub ignored: Vec<IgnoredHostKey>,
}

/// Resolve a machine-wide section from the configuration's layers (lowest
/// precedence first, as `config_core::Resolved::layers` lists them).
///
/// Only the layers [`DAEMON_SCOPE_TAGS`] names are read, key by key in
/// precedence order; every other layer's value is listed in
/// [`ResolvedHostSection::ignored`]. Pins (`enforced`) need nothing here:
/// each layer document is the one `config-core` left after masking the keys
/// a lower layer pinned (`config_core::ResolvedLayer::json`), so a pinned key
/// reaches this function only from its pinning layer and the layers below
/// it, and ordinary precedence over those gives the pinned value. The merged
/// section is then validated; a refused value is the error, so a reader
/// never runs on a value the user did not write. A malformed value in a
/// layer the daemon does not read is ignored with that layer: a repository
/// cannot stop a machine-wide subsystem by writing nonsense.
pub fn resolve_host_section<T: HostSection>(
    layers: &[HostSectionLayer<T>],
) -> Result<ResolvedHostSection<T::Settings>, SectionKeyError> {
    let mut merged = T::default();
    let mut ignored = Vec::new();
    for layer in layers {
        if !DAEMON_SCOPE_TAGS.contains(&layer.scope.tag.as_str()) {
            ignored.extend(
                layer.section.set_keys().into_iter().map(|key| IgnoredHostKey {
                    key,
                    scope: layer.scope.tag.clone(),
                }),
            );
            continue;
        }
        merged.overlay(&layer.section);
    }
    Ok(ResolvedHostSection {
        settings: merged.validate()?,
        ignored,
    })
}
