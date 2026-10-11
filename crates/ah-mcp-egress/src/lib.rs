// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The MCP egress model and structural isolation — TPWI **M16**.
//!
//! Normative source: `platform/specs/Third-Party-Web-Integration.md` →
//! "MCP tool authorization, data-flow labels, and egress" (lines 2156-2312), and
//! `specs/LLM-Request-Capture.md` / `specs/Outbound-Secret-Shielding.md` for the
//! shielding half.
//!
//! # The one insight the whole crate is shaped by
//!
//! **Information-flow tracking through a generative model is not achievable.** A
//! `provider-only` result the model reads can be re-emitted verbatim — under
//! prompt injection — as the arguments of a `site-writeback` call, and the relay
//! sees only a schema-valid write. The agent is a de-obfuscation oracle: ask it
//! to base64 a value and no boundary content-scan recognizes the transformed
//! bytes.
//!
//! So **nothing in this crate inspects model output to decide whether an egress
//! is safe.** Every decision is structural:
//!
//! | Deliverable | Mechanism | Where |
//! |---|---|---|
//! | 1. the whole JSON-RPC surface is a sink | deny-by-default over the payload; deny-by-default over the method; one scanning constructor | [`surface`] |
//! | 2. the agent never holds a plaintext secret | the un-shield needs a witness a third-party session cannot obtain | [`broker`], [`ah_config_types::session_trust`] |
//! | 3. irreversible stateful streaming scan | one constant marker for every pattern; a `longest − 1` rolling tail | [`scan`] |
//! | 4. structural egress isolation | a grant that mixes classes is refused unless a named flow was approved | [`gate::validate_grant_egress_mix`] |
//! | 5. task+workspace high-water mark, read synchronously before egress | a clearance that cannot exist before the read and is consumed by the delivery | [`gate`], [`taint`] |
//! | 6. the site event stream is a first-class sink | the same gate, the same scan, and an [`sinks::EgressDirection`] with no "none" | [`sinks`] |
//! | 7. two scope vocabularies + the honest statement | an AH-enforced data scope needs a hard-scoping mechanism raw Mode B has none of | [`scopes`] |
//!
//! # What is deliberately NOT here
//!
//! - **The relay itself.** The Mode A/Mode B MCP bridge lives in
//!   `platform/crates/ah-platform-api/src/third_party/bridge/mcp.rs`, and the
//!   dependency edge runs platform→parent, so this crate is the model that bridge
//!   will consume rather than the bridge. M16's one production integration in this
//!   repo is the un-shield gating in `llm-api-proxy`; the relay-side caller is
//!   disclosed as an M16 residual assigned to M26.
//! - **Out-of-process isolation.** A separate UID for the broker, unreachable
//!   `/proc`, a restricted admin socket: TPWI **M18**.
//! - **Non-overridable configuration.** Which scope may set the session trust
//!   class, and the refusal when a lower-trust scope relaxes it: TPWI **M17**.
//! - **Any filter over model-generated text.** By design. See above.

#![deny(missing_docs)]

pub mod broker;
pub mod egress_class;
pub mod gate;
pub mod scan;
pub mod scopes;
pub mod sinks;
pub mod surface;
pub mod taint;

pub use egress_class::{ApprovedFlow, EgressClass};
pub use gate::{
    EgressClearance, EgressGate, EgressRefusal, GrantEgressRefusal, ToolEgressDeclaration,
    validate_grant_egress_mix,
};
pub use scan::{
    IrreversibleShieldScanner, MAX_JSON_DEPTH, MAX_PATTERN_BYTES, MAX_PATTERNS, PatternId,
    REDACTION_MARKER, REDACTION_MARKER_STR, ScanReport, ScannerError, StreamingShieldScan,
};
pub use sinks::{
    EgressDirection, EgressSink, EgressSinkId, ShieldedPayload, ShieldedSessionEvent,
    ThirdPartyMode,
};
pub use surface::{ClientMethod, MessageKind, ThirdPartyRoutedFrame, UnknownMethod};
pub use taint::{
    ContractViolation, InMemoryTaintAuthority, TaintAuthority, TaintCause, TaintScope, TaintStatus,
    strong_consistency_contract,
};
