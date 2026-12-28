// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Blocking a computer ([Key-Broker.md] § "Blocking a computer", KBR-REQ9).
//!
//! An authority lists the certificates it revoked in a signed text file
//! ([`list`]): a rising version, the serials and key IDs of certificates
//! of its own CA, serials of the other authority's, and the certificates
//! whose open connections end. Every target fetches each configured
//! authority's list every minute (module `target`). It keeps the last good list
//! of each and joins them into the one key revocation list that `sshd`
//! names as `RevokedKeys`, and ends the connections the lists name (module
//! `connections`).
//!
//! The authority needs only [`list`]; the fetcher is behind the feature
//! `target`.
//!
//! The authority signs the list and the target checks it; neither trusts the
//! channel between them, so any static server can publish the file.
//!
//! [Key-Broker.md]: https://github.com/blocksense-network/agent-harbor/blob/main/specs/Sandboxing/Key-Broker.md

#[cfg(feature = "target")]
pub mod connections;
pub mod list;
#[cfg(feature = "target")]
pub mod target;
