// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! # ah-remote-holder
//!
//! Remote key holders for Agent Harbor's sensitive stores (milestone SDS20,
//! `specs/Sensitive-Data-Sources.md` § "Remote key holders").
//!
//! A remote holder is a second device — a second laptop first, a phone later,
//! and ultimately an AgentHarborOS confidential VM — that holds one share of an
//! archive's read key so that neither the holder nor the local device can open
//! the archive alone. This crate is the platform-neutral Rust core of that
//! feature. It composes the landed [`ah_vault_crypto`] toolbox (it reinvents no
//! cryptography) and is the networked sibling of the SDS13 custodian
//! (`ah_key_custody`): the holder serves its share, sealed, to a paired client,
//! and only after it has verified the client's device-bound signature and a
//! one-time challenge.
//!
//! ## What it provides
//!
//! - [`device`] — a client's device-bound key material: an Ed25519 signing key
//!   (`ah_vault_crypto::sign`) and an X25519 recipient key (`ah_vault_crypto::wrap`).
//! - [`pairing`] — pairing a client device with a holder, confirmed by a short
//!   code derived deterministically from both sides' material.
//! - [`protocol`] — the holder's request/response line protocol (greeting,
//!   signed request, `SERVED`/`REFUSED`), in the spirit of the custodian's.
//! - [`holder`] — [`holder::RemoteHolder`]: pairs devices, issues one-time
//!   challenges, and serves or refuses requests (unpaired device, bad
//!   signature, replay).
//! - [`split_key`] — splitting a read key 2-of-2 (`ah_vault_crypto::shamir`)
//!   into a local share and a holder share, and sealing/opening an archive
//!   entry under the reconstructed key (`ah_vault_crypto::aead`).
//! - [`attestation`] — the client-side verifier for a confidential-VM holder: it
//!   checks a holder's attestation evidence against a published measurement
//!   allowlist and releases the local share only for a listed measurement.
//! - [`token`] — the FIDO2 PRF hardware-token unwrap contract, with one touch
//!   per search session.
//!
//! ## Outstanding
//!
//! Real FIDO2/CTAP2 + `prf` hardware, the real SEV-SNP/TDX confidential-VM
//! holder and its measurement-log publication, phone pairing, networked
//! transport hardening, and per-OS device-key binding (Keychain / TPM / DPAPI)
//! are outstanding; see the milestone's Outstanding Tasks. Each is modelled
//! here through a seam a real implementation slots behind.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod attestation;
pub mod device;
pub mod error;
pub mod holder;
pub mod pairing;
pub mod protocol;
pub mod split_key;
pub mod token;

pub use device::DeviceKey;
pub use error::{HolderError, Result};
pub use holder::{RemoteHolder, build_request};
pub use pairing::{ClientPairing, PairingOffer, short_code};
pub use protocol::{Refusal, RefusalCode, Response, ShareRequest};
pub use split_key::{SplitReadKey, split_read_key};
