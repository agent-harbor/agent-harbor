// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The DKIM gate for mail from a **bound** address.
//!
//! A bound address — a `/bind` user binding, or a distribution list bound
//! with `/bind-project` — has its mail dispatched to an agent acting for the
//! binding's Agent Harbor user. `From:` is whatever the sender typed, so only
//! a verified DKIM signature of the sender's domain
//! ([RFC 6376 §6.1](https://www.rfc-editor.org/rfc/rfc6376#section-6.1))
//! shows the message came from that domain's mail system. The gate accepts
//! [`DkimResult::Pass`] only. It refuses unsigned mail ([`DkimResult::None`]),
//! mail signed by other domains only ([`DkimResult::Neutral`]) and a failing
//! signature ([`DkimResult::Fail`]), whatever the sender domain's DMARC policy
//! says: a domain that publishes none is exactly one whose mail anyone can
//! forge.
//!
//! Some senders' mail systems do not sign. An install is meant to admit their
//! unsigned mail by listing the bound address under
//! [`DKIM_UNSIGNED_OPT_OUT_KEY`] in its `install_metadata`. The opt-out is
//! explicit — exact addresses, no wildcards or domains — covers unsigned mail
//! only, never a failing signature, and every message it admits is logged at
//! `warn`.
//!
//! **Not in effect yet.** The Email Channel dispatcher parses the opt-out but
//! decides with [`BoundSenderDkimPolicy::require_pass`] until binding lookups
//! and `/unbind` are scoped by organization: today an opt-out on one
//! organization's install would admit unsigned mail acting on the binding the
//! address has in another
//! (`issues/2026-12-11-the-email-dkim-opt-out-is-disabled-until-binding-lookups-are-organization-scoped.org`).

use std::collections::BTreeSet;

use super::client::DkimResult;

/// `install_metadata` key of an install's DKIM opt-outs: an array of bound
/// addresses whose unsigned mail is dispatched anyway
/// ([`BoundSenderDkimPolicy::from_install_metadata`]).
pub const DKIM_UNSIGNED_OPT_OUT_KEY: &str = "dkim_unsigned_opt_out";

/// What happens to a message from a bound address
/// ([`BoundSenderDkimPolicy::decide`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundSenderDkimDecision {
    /// A DKIM signature of the sender's domain verified: dispatch it.
    Accept,
    /// Unsigned, and admitted by the address's explicit opt-out (logged):
    /// dispatch it.
    AcceptUnsignedByOptOut,
    /// Do not dispatch it.
    Refuse,
}

impl BoundSenderDkimDecision {
    /// Whether the message may be dispatched.
    pub fn is_accepted(self) -> bool {
        !matches!(self, Self::Refuse)
    }
}

/// Why an install's [`DKIM_UNSIGNED_OPT_OUT_KEY`] value is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("install_metadata.dkim_unsigned_opt_out: {0}")]
pub struct DkimOptOutError(String);

/// The DKIM gate of one install's bound addresses (module documentation).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoundSenderDkimPolicy {
    /// The opted-out addresses, normalized (trimmed, ASCII lowercase).
    unsigned_opt_out: BTreeSet<String>,
}

impl BoundSenderDkimPolicy {
    /// The gate without opt-outs: every bound address needs DKIM `Pass`.
    pub fn require_pass() -> Self {
        Self::default()
    }

    /// Read the opt-outs from an install's `install_metadata`: an absent
    /// [`DKIM_UNSIGNED_OPT_OUT_KEY`] means none. A value that is not an
    /// array of plain addresses (`local@domain`, no wildcard, whitespace or
    /// control character) is refused, so an entry cannot widen the opt-out
    /// beyond the addresses it names.
    pub fn from_install_metadata(metadata: &serde_json::Value) -> Result<Self, DkimOptOutError> {
        let Some(value) = metadata.get(DKIM_UNSIGNED_OPT_OUT_KEY) else {
            return Ok(Self::require_pass());
        };
        let entries = value
            .as_array()
            .ok_or_else(|| DkimOptOutError("must be an array of addresses".to_string()))?;
        let mut unsigned_opt_out = BTreeSet::new();
        for (index, entry) in entries.iter().enumerate() {
            let address = entry
                .as_str()
                .map(normalize_address)
                .filter(|address| is_plain_address(address))
                .ok_or_else(|| {
                    DkimOptOutError(format!(
                        "entry #{} is not a plain address (local@domain, no wildcards)",
                        index + 1
                    ))
                })?;
            unsigned_opt_out.insert(address);
        }
        Ok(Self { unsigned_opt_out })
    }

    /// Decide what happens to a message from the bound address `sender`
    /// whose DKIM verdict is `dkim`. A message admitted by an opt-out is
    /// logged at `warn`.
    pub fn decide(&self, sender: &str, dkim: DkimResult) -> BoundSenderDkimDecision {
        match dkim {
            DkimResult::Pass => BoundSenderDkimDecision::Accept,
            // A failing signature is never admitted, and a verdict that may
            // change on retry is not a pass (the receiving paths retry it
            // before it gets here).
            DkimResult::Fail | DkimResult::TempError => BoundSenderDkimDecision::Refuse,
            DkimResult::None | DkimResult::Neutral => {
                let sender = normalize_address(sender);
                if self.unsigned_opt_out.contains(&sender) {
                    tracing::warn!(
                        sender = %sender,
                        dkim = ?dkim,
                        "email: dispatching unsigned mail from a bound address under its explicit DKIM opt-out"
                    );
                    BoundSenderDkimDecision::AcceptUnsignedByOptOut
                } else {
                    BoundSenderDkimDecision::Refuse
                }
            }
        }
    }
}

/// The form the Email Channel keys bindings by: trimmed, ASCII lowercase.
fn normalize_address(address: &str) -> String {
    address.trim().to_ascii_lowercase()
}

/// `local@domain`, both parts non-empty, with no wildcard, whitespace,
/// control character or angle bracket.
fn is_plain_address(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !address
            .chars()
            .any(|c| c == '*' || c == '<' || c == '>' || c.is_whitespace() || c.is_control())
}
