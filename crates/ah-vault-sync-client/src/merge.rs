// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A plaintext-level **merge hook** for objects whose concurrent edits must be
//! merged rather than decided by last-writer-wins.
//!
//! The relay orders writes but cannot see plaintext, and the default conflict
//! rule ([`crate::conflict::resolve`]) keeps one whole copy. The vault's
//! account and credential entries carry edits from several devices at once
//! (a retire on one device, a custody change on another), and each must
//! survive; they also carry a sealed `revision` that must never go backwards,
//! because the relay's own versions are not authenticated
//! (`specs/Vault-Account-Registry.md` § Edits from several devices, decision
//! Q71, as applied per object by decision Q88 of
//! `specs/Vault-Account-Credentials.md`).
//!
//! This crate knows nothing about those entries. A caller that does installs
//! an [`ObjectMerger`] on the client
//! ([`crate::VaultSyncClient::with_merger`]); for every object id the merger
//! [handles](ObjectMerger::handles), the client hands it the decrypted
//! plaintexts and follows its decision:
//!
//! - on a **push conflict** (`409`), [`ObjectMerger::on_conflict`] may take the
//!   remote copy, or return merged plaintext that the client seals and
//!   pushes at the next remote version;
//! - on a **pull**, [`ObjectMerger::on_pull`] may refuse a remote copy (an
//!   entry whose sealed revision is lower than the local one: a replayed old
//!   version), or install it and seal a merged successor that the next push
//!   uploads (a write of an older release, which carries no revision).
//!
//! Objects the merger does not handle keep the default behaviour. Personal
//! objects only: a team-shared object is never merged here.

/// What to do about a push conflict on an object the merger handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictDecision {
    /// Use the default freshness rule ([`crate::conflict::resolve`]).
    Default,
    /// Install the remote copy locally; push nothing.
    TakeRemote,
    /// Seal this plaintext under the object's id and push it at the next
    /// remote version.
    Push(Vec<u8>),
}

/// What to do about a remote copy a pull fetched for an object the merger
/// handles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullDecision {
    /// Install it (the default).
    Install,
    /// Do not install it: the local copy stays, and the next push resolves
    /// the conflict through [`ObjectMerger::on_conflict`].
    Refuse,
    /// Install it, then seal this plaintext over it as the next local
    /// version, which the next push uploads.
    InstallThenSeal(Vec<u8>),
}

/// A plaintext-level merge policy (see the module documentation). Every
/// method must be deterministic and must not fail: a plaintext it cannot
/// parse is answered with the default decision.
pub trait ObjectMerger: Send + Sync {
    /// Whether the object `id` is one this merger decides about.
    fn handles(&self, id: &str) -> bool;

    /// Decide a push conflict between the `local` and `remote` plaintexts.
    fn on_conflict(&self, id: &str, local: &[u8], remote: &[u8]) -> ConflictDecision;

    /// Decide whether to install the `remote` plaintext over `local` (`None`
    /// when this device has no copy yet).
    fn on_pull(&self, id: &str, local: Option<&[u8]>, remote: &[u8]) -> PullDecision;
}
