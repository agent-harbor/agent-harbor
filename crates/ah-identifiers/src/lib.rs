// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry of identifiers Agent Harbor knows, and the annotation of text
//! against it.
//!
//! Governing spec: `specs/Clickable-Identifiers.md` (§ "The registry", § "The
//! annotation stage"). A token of agent output is an identifier only when it is
//! a key of the registry (CLK-AREQ2: "only text that is a real, currently known
//! identifier becomes a link"), and deciding that costs the same whatever the
//! number of registered identifiers (CLK-AREQ5). The crate therefore holds:
//!
//! - [`exact::ExactIndex`]: normalized token → entries, one hash probe, for
//!   kinds looked up by their whole spelling (file-path suffixes, milestone,
//!   issue and requirement ids, session names and handles);
//! - [`hex_prefix::HexPrefixIndex`]: hexadecimal ids (git commits, session
//!   ids) keyed by their first `min_nibbles` digits, so an abbreviated id of at
//!   least that length is one hash probe plus a walk of an expected-tiny bucket;
//! - [`registry::Registry`]: the per-kind indexes behind one lookup;
//! - [`token`]: the candidate-token scanner (boundaries, trimming, location
//!   suffixes, path normalization);
//! - [`annotate`]: one routine that turns a line of text into marks, the same
//!   for a terminal row and for event text (CLK-AREQ9).
//!
//! Sources that populate and update the registry, and the recorder stage that
//! runs [`annotate`] on the vt100 grid and on session events, build on these
//! types (milestone CLK2 of `milestones/2026-11-16-Clickable-Identifiers.milestones.org`).

pub mod annotate;
pub mod exact;
pub mod hex_prefix;
pub mod kind;
pub mod registry;
pub mod token;

#[cfg(feature = "fixtures")]
pub mod fixtures;

pub use annotate::{Mark, annotate_line};
pub use kind::{EntryRef, Kind};
pub use registry::{LookupContext, Registry, RegistryError, Scratch, Target};
