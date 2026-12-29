// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider side of the ReproOS agent integration protocol.
//!
//! ReproOS lets a local agent modify installed software only through an
//! *integration host* that checks every request against the session's
//! grants, binds privileged operations to the user's approval of an exact
//! plan identity, and audits every decision. Agent Harbor is the provider
//! ReproOS selects by default; this crate is what Agent Harbor needs to
//! speak to the host:
//!
//! - the closed vocabularies with their exact wire spellings ([`vocab`]);
//! - grants, scope grammars, canonical paths and the grants each operation
//!   exercises ([`grant`]);
//! - deterministic CBOR records and their BLAKE3 identities ([`model`],
//!   [`cbor`]);
//! - a client for `provider.sock` that, by construction, cannot express a
//!   consent operation ([`client`]).
//!
//! The protocol is owned by reprobuild-pm
//! `spec/ReproOS-Agent-Integration-Protocol.md`; agent-harbor's
//! `specs/ReproOS-Integration.md` describes this crate's role. Agreement
//! with the reference implementation is proven by the vendored conformance
//! corpus in `tests/fixtures/agent-v1.vectors`.

pub mod cbor;
pub mod client;
pub mod conformance;
pub mod error;
pub mod grant;
pub mod hex;
pub mod model;
pub mod vocab;

pub use error::{Refusal, RefusalReason};
pub use grant::{Grant, is_canonical_rel_path, required_grants};
pub use model::{
    AuditRecord, ContextEntry, ContextItemRef, Digest32, Intent, OpArg, Operation, Plan,
    audit_record_digest, context_digest, decode_audit_record, decode_intent, decode_operation,
    decode_plan, encode_intent, encode_plan, frame, intent_id, plan_id, result_id,
};
pub use vocab::{CapabilityKind, Family, OpStatus, OperationKind};
