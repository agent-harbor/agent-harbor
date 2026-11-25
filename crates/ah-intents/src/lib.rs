// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The intents resolver (`specs/Intents.md` § Where the layer runs, "One
//! resolver").
//!
//! An intent asks Agent Harbor to do one thing for the user, named by an
//! `agent-harbor://` URL. This crate parses the URL into a typed [`Intent`]
//! ([`parse_intent`]), takes the origin from its caller ([`Origin`]: an Agent
//! Harbor surface, an Extension with its identity, or the operating system's
//! URL handler), and decides whether to run it, ask the user first, or refuse
//! it ([`decide`]). It does not dispatch: the URL handler, `ah open`, the TUI,
//! the session viewer and the server hand a decided intent to the surface
//! that shows its target.
//!
//! The crate is pure: no I/O and no clock of its own. The confirmation's
//! timing rules are in [`confirm`], driven with the surface's clock; the
//! audit line is [`AuditEntry`]'s `Display`.

pub mod confirm;
mod decide;
mod intent;
mod parse;

pub use decide::{
    AuditEntry, Confirmation, Decision, ExtensionIdentity, Grant, JoinGrant, LinkPolicy, Origin,
    OriginKind, RefusalReason, decide, drive_join_asks,
};
pub use intent::{
    EditorRequest, Form, Intent, LinkSurface, OpenPage, PageTarget, PromptSurface, ScopeNeed,
    SessionPopup, ValidatedId,
};
pub use parse::{
    MAX_PREPARED_TEXT_BYTES, MAX_SPEC_BYTES, MAX_URL_BYTES, ParseRefusal, SCHEME, parse_intent,
};
