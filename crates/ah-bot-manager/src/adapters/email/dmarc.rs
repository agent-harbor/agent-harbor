// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! DMARC policy lookup + per-tenant enforcement (RFC 7489).
//!
//! ## Scope
//!
//! M3 introduces DMARC enforcement.  The dispatcher's inbound path:
//!
//! 1. Verify DKIM.
//! 2. If DKIM passes → proceed unconditionally.
//! 3. If DKIM fails → look up the sender domain's DMARC policy:
//!    - `p=reject`  → drop the message, log WARN, record
//!      `chat_webhook_deliveries.reason = dmarc_reject`.
//!    - `p=quarantine` → buffer the message in `chat_quarantined_messages`
//!      (a new table; or as a flag on `channel_messages`) without
//!      invoking the agent.
//!    - `p=none` or no DMARC record → proceed (matches M1's behavior).
//!
//! Per-tenant override via `install_metadata.dmarc_policy_override`:
//!   - `enforce` (default) → use the domain's policy.
//!   - `monitor` → log the policy but never drop.
//!   - `off` → skip DMARC entirely.

use std::str::FromStr;
use std::sync::Arc;

use cfdkim::DKIMError;
use cfdkim::dns::Lookup;
use trust_dns_resolver::TokioAsyncResolver;

/// DMARC action a sender domain's policy resolves to.  Maps RFC 7489
/// §6.6.3 `p=` tag values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmarcAction {
    /// `p=none` — record but do not enforce.
    None,
    /// `p=quarantine` — message should be quarantined (moved to Spam
    /// / held for review).
    Quarantine,
    /// `p=reject` — message should be dropped.
    Reject,
}

impl DmarcAction {
    /// Parse the `p=` tag value (case-insensitive).
    pub fn from_tag(tag: &str) -> DmarcAction {
        match tag.trim().to_ascii_lowercase().as_str() {
            "reject" => DmarcAction::Reject,
            "quarantine" => DmarcAction::Quarantine,
            _ => DmarcAction::None,
        }
    }
}

/// DKIM identifier alignment mode, the `adkim=` tag
/// ([RFC 7489 §3.1.1](https://www.rfc-editor.org/rfc/rfc7489#section-3.1.1)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DmarcAlignment {
    /// `adkim=r` (the default): the DKIM `d=` domain and the `From:` domain
    /// share an organizational domain.
    #[default]
    Relaxed,
    /// `adkim=s`: the DKIM `d=` domain and the `From:` domain are identical.
    Strict,
}

/// Resolved DMARC policy for a domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmarcPolicy {
    /// Effective action from the `p=` tag (or the parent domain's `sp=`
    /// tag when the publishing entity is the org domain).
    pub p: DmarcAction,
    /// `pct` tag — percentage of mail the policy applies to (0–100).
    /// Defaults to 100 when absent.
    pub pct: u8,
    /// `sp=` tag — the action for subdomains of the publishing domain, when
    /// the record publishes one
    /// ([RFC 7489 §6.3](https://www.rfc-editor.org/rfc/rfc7489#section-6.3)).
    pub sp: Option<DmarcAction>,
    /// `adkim=` tag — DKIM identifier alignment mode. Defaults to relaxed.
    pub adkim: DmarcAlignment,
}

impl DmarcPolicy {
    /// Construct a policy with the canonical defaults.
    pub fn new(p: DmarcAction, pct: u8) -> Self {
        Self {
            p,
            pct: pct.min(100),
            sp: None,
            adkim: DmarcAlignment::Relaxed,
        }
    }

    /// `p=none, pct=100` — the canonical "nothing to do" policy used
    /// when no record is published.
    pub fn none() -> Self {
        Self::new(DmarcAction::None, 100)
    }

    /// The policy that applies to a subdomain of the publishing domain: the
    /// `sp=` action when the record has one, otherwise `p=`
    /// ([RFC 7489 §6.6.3](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.3)).
    pub fn for_subdomain(&self) -> DmarcPolicy {
        DmarcPolicy {
            p: self.sp.unwrap_or(self.p),
            ..self.clone()
        }
    }
}

/// Per-tenant override for DMARC enforcement.  Stored as the
/// `install_metadata.dmarc_policy_override` string field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DmarcOverride {
    /// Apply the domain's policy (the default).
    #[default]
    Enforce,
    /// Log the policy verdict but never act on it.  Useful for tenants
    /// auditing the policy effect before flipping to `enforce`.
    Monitor,
    /// Skip DMARC entirely.
    Off,
}

impl FromStr for DmarcOverride {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "enforce" | "" => Ok(DmarcOverride::Enforce),
            "monitor" => Ok(DmarcOverride::Monitor),
            "off" | "disabled" => Ok(DmarcOverride::Off),
            _ => Err(()),
        }
    }
}

/// Final verdict the dispatcher acts on, after combining the resolved
/// policy + the per-tenant override.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmarcVerdict {
    /// No action required (no policy, `p=none`, override = monitor or
    /// off).
    Pass,
    /// Drop the message; log WARN; record
    /// `chat_webhook_deliveries.reason = dmarc_reject`.
    Reject,
    /// Buffer the message in `chat_quarantined_messages`; do not
    /// invoke the agent.
    Quarantine,
}

/// Parse a DMARC TXT record into the canonical action + pct fields.
/// Returns `None` if the record is not a valid DMARC v1 record.
///
/// Accepts the RFC 7489 §6.6.3 format: `v=DMARC1; p=reject; pct=50; ...`.
/// Unknown tags are ignored; missing tags fall back to their defaults.
pub fn parse_dmarc_record(raw: &str) -> Option<DmarcPolicy> {
    let normalized = raw.trim();
    // Tags are separated by `;` with optional whitespace.
    let mut p: Option<DmarcAction> = None;
    let mut sp: Option<DmarcAction> = None;
    let mut adkim = DmarcAlignment::Relaxed;
    let mut pct: u8 = 100;
    let mut saw_v_dmarc1 = false;
    for tag in normalized.split(';') {
        let tag = tag.trim();
        if tag.is_empty() {
            continue;
        }
        let mut split = tag.splitn(2, '=');
        let key = split.next().unwrap_or("").trim().to_ascii_lowercase();
        let val = split.next().unwrap_or("").trim();
        match key.as_str() {
            "v" => {
                if val.eq_ignore_ascii_case("DMARC1") {
                    saw_v_dmarc1 = true;
                }
            }
            "p" => {
                p = Some(DmarcAction::from_tag(val));
            }
            "sp" => {
                sp = Some(DmarcAction::from_tag(val));
            }
            "adkim" => {
                if val.eq_ignore_ascii_case("s") {
                    adkim = DmarcAlignment::Strict;
                }
            }
            "pct" => {
                if let Ok(n) = val.parse::<u8>() {
                    pct = n.min(100);
                }
            }
            _ => {}
        }
    }
    if !saw_v_dmarc1 {
        return None;
    }
    Some(DmarcPolicy {
        p: p.unwrap_or(DmarcAction::None),
        pct,
        sp,
        adkim,
    })
}

/// Outcome of looking up the DMARC record published at one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DmarcLookup {
    /// Exactly one valid `v=DMARC1` record is published at `_dmarc.<domain>`.
    Found(DmarcPolicy),
    /// No valid DMARC record is published there. Per
    /// [RFC 7489 §6.6.3](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.3)
    /// this includes the case where several `v=DMARC1` records are
    /// published: the set is ambiguous and is ignored.
    NotFound,
    /// The DNS query failed transiently; the caller cannot tell whether a
    /// policy exists.
    TempError(String),
}

/// Look up the DMARC record of `domain` (`_dmarc.<domain>` TXT) through the
/// shared TXT-lookup seam ([`cfdkim::dns::Lookup`]) that DKIM key retrieval
/// also uses, so tests answer both from one fixture resolver.
///
/// The production resolver ([`cfdkim::dns::from_tokio_resolver`]) maps
/// NXDOMAIN / no-records to [`DKIMError::NoKeyForSignature`] and every other
/// failure to [`DKIMError::KeyUnavailable`]; the former is
/// [`DmarcLookup::NotFound`], the latter [`DmarcLookup::TempError`].
pub async fn lookup_dmarc_record(domain: &str, resolver: &dyn Lookup) -> DmarcLookup {
    let lookup_name = format!("_dmarc.{}", domain.trim_end_matches('.'));
    let records = match resolver.lookup_txt(&lookup_name).await {
        Ok(records) => records,
        Err(DKIMError::KeyUnavailable(reason)) => return DmarcLookup::TempError(reason),
        Err(_) => return DmarcLookup::NotFound,
    };
    let mut policies = records.iter().filter_map(|record| parse_dmarc_record(record));
    match (policies.next(), policies.next()) {
        (Some(policy), None) => DmarcLookup::Found(policy),
        _ => DmarcLookup::NotFound,
    }
}

/// Resolve the DMARC policy for `sender_domain` by looking up
/// `_dmarc.<domain>` TXT records.
///
/// Returns [`DmarcPolicy::none()`] when no record is published or the
/// lookup fails (the dispatcher treats both cases the same — proceed).
pub async fn resolve_dmarc_policy(
    sender_domain: &str,
    resolver: Arc<TokioAsyncResolver>,
) -> DmarcPolicy {
    let lookup = cfdkim::dns::from_tokio_resolver(resolver.as_ref().clone());
    match lookup_dmarc_record(sender_domain, lookup.as_ref()).await {
        DmarcLookup::Found(policy) => policy,
        // No record and a failed lookup are treated the same — proceed.
        DmarcLookup::NotFound | DmarcLookup::TempError(_) => DmarcPolicy::none(),
    }
}

/// Combine the resolved policy + the per-tenant override + the DKIM
/// result into the dispatcher verdict.
///
/// Truth table (per RFC 7489 §6.7 simplified for AH's M3 needs):
/// | DKIM     | Override  | Policy `p` | Verdict |
/// |---------|-----------|-----------|---------|
/// | Pass     | *         | *         | Pass    |
/// | *        | off       | *         | Pass    |
/// | *        | monitor   | *         | Pass (logged) |
/// | Fail     | enforce   | none      | Pass    |
/// | Fail     | enforce   | quarantine| Quarantine |
/// | Fail     | enforce   | reject    | Reject  |
///
/// The `pct` field is honored: when `pct < 100`, a random `0..100`
/// draw decides whether to apply the policy or pass.  Tests use the
/// default `pct=100`.
pub fn evaluate_dmarc_verdict(
    dkim_passed: bool,
    policy: &DmarcPolicy,
    override_: DmarcOverride,
) -> DmarcVerdict {
    if dkim_passed {
        return DmarcVerdict::Pass;
    }
    if matches!(override_, DmarcOverride::Off | DmarcOverride::Monitor) {
        return DmarcVerdict::Pass;
    }
    // Apply pct sampling.
    if policy.pct < 100 {
        // Simple deterministic check using thread RNG via system time;
        // for unit-test friendliness we round-trip pct == 100 fast-path
        // first and only sample when pct is intermediate.
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let draw = (nanos % 100) as u8;
        if draw >= policy.pct {
            return DmarcVerdict::Pass;
        }
    }
    match policy.p {
        DmarcAction::None => DmarcVerdict::Pass,
        DmarcAction::Quarantine => DmarcVerdict::Quarantine,
        DmarcAction::Reject => DmarcVerdict::Reject,
    }
}

#[cfg(test)]
mod tests_unit {
    use super::*;

    #[test]
    fn parse_full_dmarc_record() {
        let p =
            parse_dmarc_record("v=DMARC1; p=reject; pct=50; rua=mailto:dm@x.com").expect("parses");
        assert_eq!(p.p, DmarcAction::Reject);
        assert_eq!(p.pct, 50);
    }

    #[test]
    fn parse_quarantine_default_pct() {
        let p = parse_dmarc_record("v=DMARC1; p=quarantine").expect("parses");
        assert_eq!(p.p, DmarcAction::Quarantine);
        assert_eq!(p.pct, 100);
    }

    #[test]
    fn parse_subdomain_policy_and_strict_alignment() {
        let p = parse_dmarc_record("v=DMARC1; p=none; sp=reject; adkim=s").expect("parses");
        assert_eq!(p.p, DmarcAction::None);
        assert_eq!(p.sp, Some(DmarcAction::Reject));
        assert_eq!(p.adkim, DmarcAlignment::Strict);
        assert_eq!(p.for_subdomain().p, DmarcAction::Reject);
        let relaxed = parse_dmarc_record("v=DMARC1; p=quarantine").expect("parses");
        assert_eq!(relaxed.adkim, DmarcAlignment::Relaxed);
        assert_eq!(relaxed.for_subdomain().p, DmarcAction::Quarantine);
    }

    #[test]
    fn parse_invalid_record_missing_v() {
        assert!(parse_dmarc_record("p=reject").is_none());
    }

    #[test]
    fn evaluate_reject_when_dkim_fails_and_policy_reject() {
        let policy = DmarcPolicy::new(DmarcAction::Reject, 100);
        let v = evaluate_dmarc_verdict(false, &policy, DmarcOverride::Enforce);
        assert_eq!(v, DmarcVerdict::Reject);
    }

    #[test]
    fn evaluate_quarantine_when_dkim_fails_and_policy_quarantine() {
        let policy = DmarcPolicy::new(DmarcAction::Quarantine, 100);
        let v = evaluate_dmarc_verdict(false, &policy, DmarcOverride::Enforce);
        assert_eq!(v, DmarcVerdict::Quarantine);
    }

    #[test]
    fn evaluate_pass_when_dkim_passes() {
        let policy = DmarcPolicy::new(DmarcAction::Reject, 100);
        let v = evaluate_dmarc_verdict(true, &policy, DmarcOverride::Enforce);
        assert_eq!(v, DmarcVerdict::Pass);
    }

    #[test]
    fn evaluate_pass_when_override_off() {
        let policy = DmarcPolicy::new(DmarcAction::Reject, 100);
        let v = evaluate_dmarc_verdict(false, &policy, DmarcOverride::Off);
        assert_eq!(v, DmarcVerdict::Pass);
    }

    #[test]
    fn evaluate_pass_when_override_monitor() {
        let policy = DmarcPolicy::new(DmarcAction::Reject, 100);
        let v = evaluate_dmarc_verdict(false, &policy, DmarcOverride::Monitor);
        assert_eq!(v, DmarcVerdict::Pass);
    }

    #[test]
    fn evaluate_pass_when_policy_none() {
        let policy = DmarcPolicy::new(DmarcAction::None, 100);
        let v = evaluate_dmarc_verdict(false, &policy, DmarcOverride::Enforce);
        assert_eq!(v, DmarcVerdict::Pass);
    }

    #[test]
    fn dmarc_override_from_str() {
        assert_eq!(
            DmarcOverride::from_str("enforce").unwrap(),
            DmarcOverride::Enforce
        );
        assert_eq!(
            DmarcOverride::from_str("monitor").unwrap(),
            DmarcOverride::Monitor
        );
        assert_eq!(DmarcOverride::from_str("off").unwrap(), DmarcOverride::Off);
        assert_eq!(DmarcOverride::from_str("").unwrap(), DmarcOverride::Enforce);
    }

    /// `pct=0` applies the domain's policy to 0% of failing mail
    /// ([RFC 7489 §6.3](https://www.rfc-editor.org/rfc/rfc7489#section-6.3)),
    /// so a DKIM failure under `p=reject; pct=0` or `p=quarantine; pct=0`
    /// always passes, whatever the sampling draw.
    #[test]
    fn evaluate_pass_when_policy_pct_is_zero() {
        for record in ["v=DMARC1; p=reject; pct=0", "v=DMARC1; p=quarantine; pct=0"] {
            let policy = parse_dmarc_record(record).expect("parses");
            assert_eq!(policy.pct, 0, "{record}");
            assert_eq!(
                evaluate_dmarc_verdict(false, &policy, DmarcOverride::Enforce),
                DmarcVerdict::Pass,
                "{record}: pct=0 never applies the policy"
            );
        }
    }

    /// `lookup_dmarc_record` queries `_dmarc.<domain>` (a trailing root dot
    /// on the domain is ignored), skips TXT records that are not DMARC,
    /// and returns the single valid record; several valid records are an
    /// ambiguous set that counts as no record
    /// ([RFC 7489 §6.6.3](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.3)),
    /// and a lookup that fails transiently is a `TempError`.
    #[tokio::test]
    async fn lookup_dmarc_record_returns_the_single_valid_record() {
        let resolver = crate::StaticDkimResolver::new()
            .with_record(
                "_dmarc.example.org",
                vec!["v=spf1 -all".to_string(), "v=DMARC1; p=reject".to_string()],
            )
            .with_record(
                "_dmarc.twice.example",
                vec![
                    "v=DMARC1; p=reject".to_string(),
                    "v=DMARC1; p=none".to_string(),
                ],
            );
        assert_eq!(
            lookup_dmarc_record("example.org.", &resolver).await,
            DmarcLookup::Found(DmarcPolicy::new(DmarcAction::Reject, 100))
        );
        assert_eq!(
            lookup_dmarc_record("twice.example", &resolver).await,
            DmarcLookup::NotFound
        );
        assert!(matches!(
            lookup_dmarc_record("unpublished.example", &resolver).await,
            DmarcLookup::TempError(_)
        ));
    }
}
