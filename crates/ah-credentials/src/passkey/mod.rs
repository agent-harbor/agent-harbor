// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Passkey Credential Importer and the vault-backed virtual authenticator
//! (`specs/Passkey-Credential-Importer.md`, executed by
//! `milestones/2026-11-20-Passkey-Credential-Importer.milestones.org`).
//!
//! An operator imports the exportable passkeys of their AI-provider accounts
//! into the vault as hard-factor credentials; a vault-backed authenticator then
//! signs a WebAuthn login with one to mint a fresh provider session unattended.
//!
//! Three rules govern every module here (spec § Summary):
//!
//! 1. **No LLM context.** Passkey private-key material never reaches a log, an
//!    output, an argv, a child environment or any surface an agent can read.
//! 2. **Default off.** Nothing runs until the operator enables it, per
//!    deployment and per provider ([`policy`]).
//! 3. **The vault is the one place.** A passkey is one sealed vault object.

pub mod bitwarden;
pub mod policy;
pub mod staging;
