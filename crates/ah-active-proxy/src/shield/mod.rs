// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The department **shield pattern registry** and its reversible tokenizer
//! (Department SaaS Connectors milestone M2).
//!
//! `specs/Department-SaaS-Connectors.md` § "Outbound Secret Shielding for
//! Department Data" assigns the connector's `shield_patterns` to this crate:
//! financial identifiers, CRM contact PII and contract signatory PII must be
//! tokenized before a prompt or tool result reaches a third-party LLM provider.
//! The generic engine, its token format and its trust-class rules are those of
//! `specs/Outbound-Secret-Shielding.md`; nothing here invents a second scheme:
//!
//! * a placeholder is the neutral `[AH_TKN_<12 hex>]` token, not derived from
//!   the value, stable per value for the session (so the model sees a
//!   consistent identity and prompt caches stay valid);
//! * tokenizing is always available, **rehydrating is not**: it needs the
//!   [`TrustedLocalWitness`] a `third_party_no_store` session can never obtain
//!   (see [`ShieldSession::rehydrate`]).
//!
//! # The registry is closed and fail-closed
//!
//! [`ShieldPattern`] is the whole vocabulary. A connector manifest names
//! patterns as strings; [`resolve_patterns`] turns them into variants and
//! **refuses** an unknown name rather than ignoring it, because a pattern that
//! silently does not run is a connector that leaks while appearing shielded.
//! (`ExtensionManifest::validate` deliberately defers this membership check to
//! "where the patterns are applied", which is here.)
//!
//! | name                      | detects                                              |
//! | ------------------------- | ---------------------------------------------------- |
//! | `iban`                    | IBANs, ISO 13616 length and MOD 97-10 checked        |
//! | `routing_number`          | US ABA routing numbers, Fed range and checksum       |
//! | `tax_id_ein_ssn`          | EIN, SSN and ITIN (formatted, or labelled bare)      |
//! | `stripe_live_key`         | `sk_live_`, `rk_live_` keys and `whsec_` secrets     |
//! | `crm_contact_pii`         | email addresses, phone numbers, contact name fields  |
//! | `contract_signatory_pii`  | signatory names in signature blocks, signer fields   |

pub mod detectors;
mod session;

use std::fmt;
use std::ops::Range;

pub use session::{
    MAX_SHIELD_INPUT_BYTES, Rehydrated, RehydrationRefused, ShieldError, ShieldReport,
    ShieldSession, TokenKey, TokenMinter, contains_token, is_token, tokenize_json_with,
    tokenize_text_with,
};

/// One department shield pattern.
///
/// Exhaustive on purpose: adding a variant without a detector, a name and a
/// priority does not compile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, PartialOrd, Ord)]
pub enum ShieldPattern {
    /// International Bank Account Numbers.
    Iban,
    /// US ABA routing transit numbers.
    RoutingNumber,
    /// US taxpayer identifiers (EIN, SSN, ITIN).
    TaxIdEinSsn,
    /// Live-mode Stripe secret keys and webhook secrets.
    StripeLiveKey,
    /// CRM contact PII: emails, phone numbers, contact name fields.
    CrmContactPii,
    /// Counterparty signatory PII in contracts and envelopes.
    ContractSignatoryPii,
}

impl ShieldPattern {
    /// Every pattern, in declaration order.
    pub const ALL: &'static [Self] = &[
        Self::Iban,
        Self::RoutingNumber,
        Self::TaxIdEinSsn,
        Self::StripeLiveKey,
        Self::CrmContactPii,
        Self::ContractSignatoryPii,
    ];

    /// The manifest spelling (`shield_patterns = ["iban", …]`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Iban => "iban",
            Self::RoutingNumber => "routing_number",
            Self::TaxIdEinSsn => "tax_id_ein_ssn",
            Self::StripeLiveKey => "stripe_live_key",
            Self::CrmContactPii => "crm_contact_pii",
            Self::ContractSignatoryPii => "contract_signatory_pii",
        }
    }

    /// The static, value-free identifier for audit events
    /// (`SecretShielded.secret_id`, `specs/Outbound-Secret-Shielding.md`
    /// § "Security and audit"): a signature id, never the matched text.
    pub const fn event_id(self) -> &'static str {
        match self {
            Self::Iban => "pattern:iban",
            Self::RoutingNumber => "pattern:routing_number",
            Self::TaxIdEinSsn => "pattern:tax_id_ein_ssn",
            Self::StripeLiveKey => "pattern:stripe_live_key",
            Self::CrmContactPii => "pattern:crm_contact_pii",
            Self::ContractSignatoryPii => "pattern:contract_signatory_pii",
        }
    }

    /// Parse a manifest name. Exact, lowercase: the manifest validator already
    /// requires lowercase slugs, so a differently-cased spelling is an error,
    /// not an alias.
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|pattern| pattern.name() == name)
    }

    /// Tie-break when two patterns match the same span: the lower rank wins.
    /// Ordered by how specific and how damaging a leak of the value is.
    const fn rank(self) -> u8 {
        match self {
            Self::StripeLiveKey => 0,
            Self::Iban => 1,
            Self::TaxIdEinSsn => 2,
            Self::RoutingNumber => 3,
            Self::ContractSignatoryPii => 4,
            Self::CrmContactPii => 5,
        }
    }

    /// The spans this pattern finds in `text`.
    pub fn detect(self, text: &str) -> Vec<Range<usize>> {
        match self {
            Self::Iban => detectors::find_ibans(text),
            Self::RoutingNumber => detectors::find_routing_numbers(text),
            Self::TaxIdEinSsn => detectors::find_tax_ids(text),
            Self::StripeLiveKey => detectors::find_stripe_live_keys(text),
            Self::CrmContactPii => {
                let mut spans = detectors::find_emails(text);
                spans.extend(detectors::find_phone_numbers(text));
                spans.sort_by_key(|r| r.start);
                spans
            }
            Self::ContractSignatoryPii => detectors::find_signatory_names(text),
        }
    }
}

impl fmt::Display for ShieldPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A manifest named a pattern this registry does not have.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownShieldPattern {
    /// The name as written in the manifest.
    pub name: String,
}

impl fmt::Display for UnknownShieldPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let known: Vec<&str> = ShieldPattern::ALL.iter().map(|p| p.name()).collect();
        write!(
            f,
            "shield pattern {:?} is not in the department registry (known: {}); refusing to run \
             with a pattern that would silently not apply",
            self.name,
            known.join(", ")
        )
    }
}

impl std::error::Error for UnknownShieldPattern {}

/// Resolve manifest pattern names into registry variants, in order, without
/// duplicates. **Fails closed** on the first unknown name.
pub fn resolve_patterns<I, S>(names: I) -> Result<Vec<ShieldPattern>, UnknownShieldPattern>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut resolved: Vec<ShieldPattern> = Vec::new();
    for name in names {
        let name = name.as_ref();
        let pattern = ShieldPattern::parse(name).ok_or_else(|| UnknownShieldPattern {
            name: name.to_string(),
        })?;
        if !resolved.contains(&pattern) {
            resolved.push(pattern);
        }
    }
    Ok(resolved)
}

/// One detected value: which pattern found it and where.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShieldSpan {
    /// The pattern that claimed the span.
    pub pattern: ShieldPattern,
    /// Byte range in the scanned text (always on `char` boundaries).
    pub range: Range<usize>,
}

/// All non-overlapping spans of `patterns` in `text`, ordered by position.
///
/// Overlaps are resolved leftmost-longest, then by [`ShieldPattern::rank`], so
/// a labelled bare tax id that is also a checksum-valid routing number is
/// claimed once, as a tax id, and one value is never tokenized twice.
pub fn find_spans(text: &str, patterns: &[ShieldPattern]) -> Vec<ShieldSpan> {
    let mut candidates: Vec<ShieldSpan> = patterns
        .iter()
        .flat_map(|pattern| {
            pattern.detect(text).into_iter().map(move |range| ShieldSpan {
                pattern: *pattern,
                range,
            })
        })
        .filter(|span| {
            span.range.start < span.range.end
                && text.is_char_boundary(span.range.start)
                && text.is_char_boundary(span.range.end)
        })
        .collect();
    candidates.sort_by(|a, b| {
        a.range
            .start
            .cmp(&b.range.start)
            .then(b.range.len().cmp(&a.range.len()))
            .then(a.pattern.rank().cmp(&b.pattern.rank()))
    });
    let mut chosen: Vec<ShieldSpan> = Vec::with_capacity(candidates.len());
    for span in candidates {
        if chosen.last().is_none_or(|last| span.range.start >= last.range.end) {
            chosen.push(span);
        }
    }
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::run_logged;

    #[test]
    fn test_registry_names_round_trip_and_unknown_names_fail_closed() {
        run_logged(
            "test_registry_names_round_trip_and_unknown_names_fail_closed",
            |_| {
                let names = [
                    "iban",
                    "routing_number",
                    "tax_id_ein_ssn",
                    "stripe_live_key",
                    "crm_contact_pii",
                    "contract_signatory_pii",
                ];
                assert_eq!(ShieldPattern::ALL.len(), names.len());
                for (pattern, name) in ShieldPattern::ALL.iter().zip(names) {
                    assert_eq!(pattern.name(), name);
                    assert_eq!(ShieldPattern::parse(name), Some(*pattern));
                    assert_eq!(pattern.event_id(), format!("pattern:{name}"));
                }
                // Duplicates collapse; order is the manifest's.
                assert_eq!(
                    resolve_patterns(["iban", "crm_contact_pii", "iban"]).unwrap(),
                    vec![ShieldPattern::Iban, ShieldPattern::CrmContactPii]
                );
                // Names the spec's earlier example used are not in the registry.
                for unknown in ["customer_email", "card_last4_context", "IBAN", "", "iban "] {
                    let err = resolve_patterns(["iban", unknown]).unwrap_err();
                    assert_eq!(err.name, unknown);
                    assert!(err.to_string().contains("not in the department registry"));
                }
            },
        );
    }

    #[test]
    fn test_overlap_resolution_claims_each_value_once() {
        run_logged("test_overlap_resolution_claims_each_value_once", |_| {
            // 021000021 is checksum-valid as an ABA number AND, labelled, a
            // taxpayer id: the more specific tax-id claim wins and the number
            // is claimed once.
            let text = "EIN 021000021";
            let spans = find_spans(text, ShieldPattern::ALL);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].pattern, ShieldPattern::TaxIdEinSsn);
            // Unlabelled, only the routing detector sees it.
            let spans = find_spans("routing 021000021", ShieldPattern::ALL);
            assert_eq!(spans.len(), 1);
            assert_eq!(spans[0].pattern, ShieldPattern::RoutingNumber);
            // A disabled pattern never runs.
            assert!(find_spans("EIN 12-3456789", &[ShieldPattern::Iban]).is_empty());
        });
    }
}
