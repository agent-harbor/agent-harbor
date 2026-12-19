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
//! A `pct=` tag below 100 applies the policy to that share of the failing
//! messages and the next-lower policy to the rest
//! ([RFC 7489 §6.6.4](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.4)):
//! `reject` becomes `quarantine`, `quarantine` becomes `none`. Sampling never
//! turns a DMARC failure into a pass ([`DmarcPolicy::sampled_action`]).
//!
//! Per-tenant override via `install_metadata.dmarc_policy_override`:
//!   - `enforce` (default) → use the domain's policy.
//!   - `monitor` → log the policy but never drop.
//!   - `off` → skip DMARC entirely.

use std::str::FromStr;
use std::sync::Arc;

use cfdkim::DKIMError;
use cfdkim::dns::Lookup;
use rand::Rng;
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

    /// The next-lower policy, which a message the `pct=` sample excludes
    /// gets ([RFC 7489 §6.6.4](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.4)):
    /// one excluded from `reject` is treated as though `quarantine` applied,
    /// one excluded from `quarantine` gets local classification as normal,
    /// i.e. `none`. `none` has nothing lower. Every step stays a policy for a
    /// message that failed DMARC; none of them is a pass.
    pub fn next_lower(self) -> DmarcAction {
        match self {
            DmarcAction::Reject => DmarcAction::Quarantine,
            DmarcAction::Quarantine | DmarcAction::None => DmarcAction::None,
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
    /// Defaults to 100 when absent. The rest gets the next-lower policy
    /// ([`DmarcPolicy::sampled_action`]).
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

    /// The action this policy asks for on a message that fails DMARC, after
    /// `pct=` sampling
    /// ([RFC 7489 §6.6.4](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.4)).
    ///
    /// A message falls in the sample with probability `pct`/100 and gets `p`;
    /// any other gets [`DmarcAction::next_lower`], never a pass. `pct=100`
    /// (the default) draws nothing and always applies `p`; `pct=0` always
    /// applies the next-lower policy. `rng` makes the draw: production passes
    /// the thread RNG ([`evaluate_dmarc_verdict`]), tests a seeded one.
    pub fn sampled_action<R: Rng>(&self, rng: &mut R) -> DmarcAction {
        if self.pct >= 100 {
            return self.p;
        }
        self.action_for_draw(sampling_draw(rng))
    }

    /// The action for a failing message whose sampling draw is `draw`
    /// (`0..=99`): `p` when `draw < pct`, the next-lower policy otherwise.
    /// Exactly `pct` of the 100 draws enact `p`, so a uniform draw enacts it
    /// on `pct` percent of the failing messages on average; this is the
    /// selection RFC 7489 §6.3 gives as pseudocode,
    /// `(random mod 100) < pct`.
    fn action_for_draw(&self, draw: u8) -> DmarcAction {
        if draw < self.pct {
            self.p
        } else {
            self.p.next_lower()
        }
    }
}

/// One `pct=` sampling draw, uniform over `0..100`
/// ([`DmarcPolicy::action_for_draw`]).
fn sampling_draw<R: Rng>(rng: &mut R) -> u8 {
    rng.gen_range(0..100)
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
    /// No action required (DKIM passed, no policy, `p=none` — which is also
    /// what `pct=` sampling leaves of `p=quarantine` — or override = monitor
    /// or off). This is a disposition, not an authentication result: a
    /// message that failed DMARC and gets `Pass` here still failed it, and
    /// the inbound gate (`authentication.rs`) keeps it unauthenticated.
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
/// `pct` below 100 enacts the policy on that share of the failing messages
/// and the next-lower policy on the rest
/// ([RFC 7489 §6.6.4](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.4),
/// [`DmarcPolicy::sampled_action`]): a `reject` the sample excludes is
/// `Quarantine`, an excluded `quarantine` gets what `p=none` gets. The draw
/// uses the thread RNG; [`evaluate_dmarc_verdict_with_rng`] takes the RNG.
pub fn evaluate_dmarc_verdict(
    dkim_passed: bool,
    policy: &DmarcPolicy,
    override_: DmarcOverride,
) -> DmarcVerdict {
    evaluate_dmarc_verdict_with_rng(dkim_passed, policy, override_, &mut rand::thread_rng())
}

/// [`evaluate_dmarc_verdict`] with the `pct=` sampling draw taken from `rng`,
/// so a test can fix the sampled outcomes with a seeded RNG.
pub fn evaluate_dmarc_verdict_with_rng<R: Rng>(
    dkim_passed: bool,
    policy: &DmarcPolicy,
    override_: DmarcOverride,
    rng: &mut R,
) -> DmarcVerdict {
    if dkim_passed {
        return DmarcVerdict::Pass;
    }
    if matches!(override_, DmarcOverride::Off | DmarcOverride::Monitor) {
        return DmarcVerdict::Pass;
    }
    match policy.sampled_action(rng) {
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

    /// RFC 7489 §6.6.4 (audit-mgr #642): a message the `pct=` sample excludes
    /// from `p=reject` is treated as though `p=quarantine` applied, never as a
    /// pass. `pct=0` excludes every message, so every draw must give the same
    /// outcome; the loop gives a sampler that would pass some of them 256
    /// chances to.
    #[test]
    fn pct_zero_lowers_reject_to_quarantine_never_pass() {
        let published = DmarcPolicy::new(DmarcAction::Reject, 0);
        assert_eq!(
            parse_dmarc_record("v=DMARC1; p=reject; pct=0").expect("parses"),
            published
        );
        // A parent's `sp=reject; pct=0` governs its subdomains the same way.
        let subdomain = parse_dmarc_record("v=DMARC1; p=none; sp=reject; pct=0")
            .expect("parses")
            .for_subdomain();
        for policy in [&published, &subdomain] {
            for _ in 0..256 {
                assert_eq!(
                    evaluate_dmarc_verdict(false, policy, DmarcOverride::Enforce),
                    DmarcVerdict::Quarantine,
                    "{policy:?}"
                );
            }
        }
    }

    /// The sampling tests draw from this seed, so their outcomes are fixed.
    const SAMPLING_SEED: u64 = 7489;

    fn seeded_rng() -> rand::rngs::StdRng {
        rand::SeedableRng::seed_from_u64(SAMPLING_SEED)
    }

    /// RFC 7489 §6.6.4: `reject` steps down to `quarantine`, `quarantine` to
    /// `none`, and `none` has nothing lower.
    #[test]
    fn next_lower_policy_steps_down_one_level() {
        assert_eq!(DmarcAction::Reject.next_lower(), DmarcAction::Quarantine);
        assert_eq!(DmarcAction::Quarantine.next_lower(), DmarcAction::None);
        assert_eq!(DmarcAction::None.next_lower(), DmarcAction::None);
    }

    /// The sample boundary: a draw below `pct` enacts the policy, a draw of
    /// `pct` or more gets the next-lower one, so exactly `pct` of the 100
    /// draws enact it. Pins `pct` 0, 1, 99 and 100 against an off-by-one.
    #[test]
    fn sample_boundary_enacts_exactly_pct_of_the_draws() {
        for p in [DmarcAction::Reject, DmarcAction::Quarantine] {
            let lowered = p.next_lower();
            let at = |pct: u8, draw: u8| DmarcPolicy::new(p, pct).action_for_draw(draw);
            assert_eq!(at(0, 0), lowered, "{p:?}");
            assert_eq!(at(0, 99), lowered, "{p:?}");
            assert_eq!(at(1, 0), p, "{p:?}");
            assert_eq!(at(1, 1), lowered, "{p:?}");
            assert_eq!(at(99, 98), p, "{p:?}");
            assert_eq!(at(99, 99), lowered, "{p:?}");
            assert_eq!(at(100, 99), p, "{p:?}");
            for pct in [0u8, 1, 25, 99, 100] {
                let enacted = (0..100u8).filter(|draw| at(pct, *draw) == p).count();
                assert_eq!(enacted, usize::from(pct), "{p:?} pct={pct}");
            }
        }
    }

    /// The draw is uniform over exactly `0..100`: over 10 000 seeded draws
    /// every value from 0 to 99 occurs and nothing else does, so the range
    /// is neither shifted (`1..=100`) nor cut short (`0..99`).
    #[test]
    fn sampling_draw_covers_exactly_0_to_99() {
        let mut rng = seeded_rng();
        let mut seen = [0usize; 100];
        for _ in 0..10_000 {
            let draw = sampling_draw(&mut rng);
            assert!(draw < 100, "draw {draw} out of range");
            seen[usize::from(draw)] += 1;
        }
        assert!(
            seen.iter().all(|count| *count > 0),
            "values never drawn: {:?}",
            (0..100).filter(|v| seen[*v] == 0).collect::<Vec<_>>()
        );
    }

    /// `p=quarantine; pct=0` excludes every failing message from
    /// `quarantine`, so each gets `none`: the verdict `p=none` gives, which
    /// the gate delivers marked unauthenticated (`authentication.rs`), not a
    /// DMARC pass.
    #[test]
    fn pct_zero_lowers_quarantine_to_none() {
        let policy = parse_dmarc_record("v=DMARC1; p=quarantine; pct=0").expect("parses");
        let published_none = DmarcPolicy::new(DmarcAction::None, 100);
        let mut rng = seeded_rng();
        for _ in 0..256 {
            assert_eq!(policy.sampled_action(&mut rng), DmarcAction::None);
            assert_eq!(
                evaluate_dmarc_verdict_with_rng(false, &policy, DmarcOverride::Enforce, &mut rng),
                evaluate_dmarc_verdict(false, &published_none, DmarcOverride::Enforce),
            );
        }
    }

    /// `pct=100` (also the default) enacts the published policy on every
    /// failing message, whatever the RNG would draw.
    #[test]
    fn pct_100_applies_the_published_policy() {
        let mut rng = seeded_rng();
        for (p, verdict) in [
            (DmarcAction::None, DmarcVerdict::Pass),
            (DmarcAction::Quarantine, DmarcVerdict::Quarantine),
            (DmarcAction::Reject, DmarcVerdict::Reject),
        ] {
            let policy = DmarcPolicy::new(p, 100);
            for _ in 0..256 {
                assert_eq!(policy.sampled_action(&mut rng), p);
                assert_eq!(
                    evaluate_dmarc_verdict_with_rng(
                        false,
                        &policy,
                        DmarcOverride::Enforce,
                        &mut rng
                    ),
                    verdict,
                    "{p:?}"
                );
            }
        }
    }

    /// A sampled `pct=25` under a seeded RNG enacts the policy on about a
    /// quarter of the failing messages and the next-lower policy on the
    /// rest: `p=reject` only ever rejects or quarantines (never passes), and
    /// `p=quarantine` only ever quarantines or gives `none`. The same seed
    /// repeats the same outcomes.
    #[test]
    fn sampled_pct_enacts_the_policy_on_its_share_and_lowers_the_rest() {
        const MESSAGES: usize = 1000;
        for (p, enacted, lowered) in [
            (
                DmarcAction::Reject,
                DmarcVerdict::Reject,
                DmarcVerdict::Quarantine,
            ),
            (
                DmarcAction::Quarantine,
                DmarcVerdict::Quarantine,
                DmarcVerdict::Pass,
            ),
        ] {
            let policy = DmarcPolicy::new(p, 25);
            let run = |rng: &mut rand::rngs::StdRng| -> Vec<DmarcVerdict> {
                (0..MESSAGES)
                    .map(|_| {
                        evaluate_dmarc_verdict_with_rng(false, &policy, DmarcOverride::Enforce, rng)
                    })
                    .collect()
            };
            let verdicts = run(&mut seeded_rng());
            assert_eq!(
                verdicts,
                run(&mut seeded_rng()),
                "{p:?}: the seed fixes the draws"
            );
            let enacted_count = verdicts.iter().filter(|v| **v == enacted).count();
            let lowered_count = verdicts.iter().filter(|v| **v == lowered).count();
            assert_eq!(
                enacted_count + lowered_count,
                MESSAGES,
                "{p:?}: a verdict other than {enacted:?} or {lowered:?}"
            );
            // 25% of 1000 is 250, with a standard deviation near 14; the band
            // is seven of them wide on each side.
            assert!(
                (150..=350).contains(&enacted_count),
                "{p:?}: {enacted_count} of {MESSAGES} enacted"
            );
        }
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
}
