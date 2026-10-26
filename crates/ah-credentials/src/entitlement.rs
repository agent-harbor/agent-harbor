// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Entitlement gate for account selection (`MAS-AREQ6`; the contract is
//! `specs/Credentials-Management.md` § Entitlement gating, rule 0 of § Integration
//! into selection).
//!
//! An account whose plan does not grant the agent, or the model the need requires,
//! is removed from the candidate set before scoring, so no strategy, rotation hint
//! or fallback can reach it. The same reasons the spec names are returned, so the
//! operator can see why an account was excluded.
//!
//! Status of the contract, which this module implements as written:
//!
//! - The catalog rows below are the spec's fixture. Every row is `verified = false`
//!   and the spec's research section disputes the Codex `free` row. They are
//!   reproduced exactly and must be confirmed before enforcement is turned on.
//! - Operator decisions OD-16..OD-27 are proposed, not approved. The default mode is
//!   [`GateMode::Advise`], which OD-22 proposes and OD-4 keeps for Codex. `Advise`
//!   reports exclusions and changes nothing.
//! - Only Codex requires a known entitlement here. Other providers have no catalog
//!   rows yet, so they report `not_gated` and selection treats them as before.

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use thiserror::Error;

use crate::types::{Account, AgentSoftware, HealthTelemetry};

/// Max age `A` of a plan reading before it is only "last known" (spec § Entitlement fact).
pub const MAX_AGE: ChronoDuration = ChronoDuration::hours(24);
/// Grace `G` after `A`. Past `A + G` the reading is unknown, not a denial.
pub const GRACE: ChronoDuration = ChronoDuration::hours(48);
/// Detection bound `D`: the re-read interval. The scheduler that enforces it is outside
/// this module; it is recorded here so the number has one home.
pub const DETECTION_BOUND: ChronoDuration = ChronoDuration::hours(6);

/// The catalog kind of a ChatGPT (Codex) login.
pub const CODEX_KIND: &str = "login";

/// Where a plan label came from (spec § Entitlement fact, `source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactSource {
    IdTokenClaim,
    UsageBody,
    Operator,
}

/// A plan label read from a signal. Anything that does not match the spec's label
/// alphabet is `Unreadable`, so no free text reaches the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanReading {
    Label(String),
    Unreadable,
}

/// The entitlement fact of one account (spec § Entitlement fact).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntitlementFact {
    pub plan: PlanReading,
    pub source: FactSource,
    /// When the signal says the plan was true. `None` means the reading carries no time
    /// and is treated as no signal.
    pub as_of: Option<DateTime<Utc>>,
    pub previous_label: Option<String>,
    pub plan_changed_at: Option<DateTime<Utc>>,
}

/// Whether a plan label matches the spec alphabet `^[a-z][a-z0-9_-]{0,31}$`.
pub fn plan_label_is_valid(label: &str) -> bool {
    let mut chars = label.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    label.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Builds the fact from the account's telemetry. The telemetry is the local store that
/// verify and usage reads write to; the label is a hint about it, and a provider denial
/// would outrank it (not yet observed in this module).
pub fn fact_from_telemetry(telemetry: &HealthTelemetry) -> Option<EntitlementFact> {
    let raw = telemetry.plan_tier.as_deref()?;
    let plan = if plan_label_is_valid(raw) {
        PlanReading::Label(raw.to_string())
    } else {
        PlanReading::Unreadable
    };
    Some(EntitlementFact {
        plan,
        source: FactSource::IdTokenClaim,
        as_of: telemetry.plan_observed_at,
        previous_label: telemetry.previous_plan_tier.clone(),
        plan_changed_at: telemetry.plan_changed_at,
    })
}

/// The state of one account for one need (spec § Entitlement states).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntitlementState {
    Entitled,
    EntitledLastKnown,
    NotEntitled,
    NotEntitledLastKnown,
    Unknown,
    NotGated,
}

impl EntitlementState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Entitled => "entitled",
            Self::EntitledLastKnown => "entitled_last_known",
            Self::NotEntitled => "not_entitled",
            Self::NotEntitledLastKnown => "not_entitled_last_known",
            Self::Unknown => "unknown",
            Self::NotGated => "not_gated",
        }
    }

    /// Whether selection may use the account for the need.
    pub fn is_usable(self) -> bool {
        matches!(
            self,
            Self::Entitled | Self::EntitledLastKnown | Self::NotGated
        )
    }
}

/// The reasons an account is excluded (spec § Reasons vocabulary). The strings are the
/// operator-facing identifiers and must not change once shipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusionReason {
    PlanLacksAgent,
    PlanLacksModel,
    UnknownNoSignal,
    UnknownUnreadable,
    UnknownStale,
    UnknownPlanUnlisted,
}

impl ExclusionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlanLacksAgent => "entitlement_plan_lacks_agent",
            Self::PlanLacksModel => "entitlement_plan_lacks_model",
            Self::UnknownNoSignal => "entitlement_unknown_no_signal",
            Self::UnknownUnreadable => "entitlement_unknown_unreadable",
            Self::UnknownStale => "entitlement_unknown_stale",
            Self::UnknownPlanUnlisted => "entitlement_unknown_plan_unlisted",
        }
    }
}

/// One row of the plan catalog: what a plan grants for a `(agent, kind, label)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogRow {
    pub agent: AgentSoftware,
    pub kind: &'static str,
    pub label: &'static str,
    pub grants_agent: bool,
    pub models_denied: &'static [&'static str],
    /// Always `false` in this fixture. The spec requires confirmation before shipping.
    pub verified: bool,
}

/// The spec's Codex fixture (`specs/Credentials-Management.md` § Entitlement gating,
/// catalog). The `free` row is disputed by the spec's own research section; the
/// `orion-max` denial on `plus` is the fixture's example. Every row is unverified.
pub const CODEX_CATALOG: &[CatalogRow] = &[
    CatalogRow {
        agent: AgentSoftware::Codex,
        kind: CODEX_KIND,
        label: "free",
        grants_agent: false,
        models_denied: &[],
        verified: false,
    },
    CatalogRow {
        agent: AgentSoftware::Codex,
        kind: CODEX_KIND,
        label: "plus",
        grants_agent: true,
        models_denied: &["orion-max"],
        verified: false,
    },
    CatalogRow {
        agent: AgentSoftware::Codex,
        kind: CODEX_KIND,
        label: "pro",
        grants_agent: true,
        models_denied: &[],
        verified: false,
    },
];

/// Looks up the catalog row for an exact `(agent, kind, label)`. A label the catalog
/// does not list has no row, and the classifier reports it as unknown, never granted.
pub fn catalog_row(agent: &AgentSoftware, kind: &str, label: &str) -> Option<&'static CatalogRow> {
    CODEX_CATALOG
        .iter()
        .find(|row| &row.agent == agent && row.kind == kind && row.label == label)
}

/// Whether an agent's entitlement must be known before it is selected. Only Codex is
/// gated in this module (see the module docs).
pub fn requires_known(agent: &AgentSoftware) -> bool {
    matches!(agent, AgentSoftware::Codex)
}

/// What a launch needs from an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub agent: AgentSoftware,
    /// The model the session asks for, when known. `None` checks the agent only.
    pub model: Option<String>,
}

/// The classification of one account for one need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Classification {
    pub state: EntitlementState,
    pub reason: Option<ExclusionReason>,
}

/// Classifies an account for a need, from its fact and the time now. Pure.
pub fn classify(fact: Option<&EntitlementFact>, need: &Need, now: DateTime<Utc>) -> Classification {
    if !requires_known(&need.agent) {
        return Classification {
            state: EntitlementState::NotGated,
            reason: None,
        };
    }
    let unknown = |reason| Classification {
        state: EntitlementState::Unknown,
        reason: Some(reason),
    };
    let Some(fact) = fact else {
        return unknown(ExclusionReason::UnknownNoSignal);
    };
    let Some(as_of) = fact.as_of else {
        return unknown(ExclusionReason::UnknownNoSignal);
    };
    let age = now - as_of;
    if age > MAX_AGE + GRACE {
        return unknown(ExclusionReason::UnknownStale);
    }
    let fresh = age <= MAX_AGE;
    let label = match &fact.plan {
        PlanReading::Label(label) => label.as_str(),
        PlanReading::Unreadable => return unknown(ExclusionReason::UnknownUnreadable),
    };
    let Some(row) = catalog_row(&need.agent, CODEX_KIND, label) else {
        return unknown(ExclusionReason::UnknownPlanUnlisted);
    };
    let denial = |reason| Classification {
        state: if fresh {
            EntitlementState::NotEntitled
        } else {
            EntitlementState::NotEntitledLastKnown
        },
        reason: Some(reason),
    };
    if !row.grants_agent {
        return denial(ExclusionReason::PlanLacksAgent);
    }
    if let Some(model) = &need.model {
        if row.models_denied.contains(&model.as_str()) {
            return denial(ExclusionReason::PlanLacksModel);
        }
    }
    Classification {
        state: if fresh {
            EntitlementState::Entitled
        } else {
            EntitlementState::EntitledLastKnown
        },
        reason: None,
    }
}

/// How the gate acts. Parsed from `credentials.entitlement.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateMode {
    /// No check at all.
    Off,
    /// Compute and report exclusions; every account stays a candidate.
    Advise,
    /// Excluded accounts are removed before scoring.
    Enforce,
}

/// The mode used when the config does not set one (OD-22 proposes `advise` first;
/// OD-4 keeps Codex there).
pub const DEFAULT_GATE_MODE: GateMode = GateMode::Advise;

impl GateMode {
    pub fn parse(value: &str) -> Result<Self, EntitlementError> {
        match value.trim() {
            "off" => Ok(Self::Off),
            "advise" => Ok(Self::Advise),
            "enforce" => Ok(Self::Enforce),
            other => Err(EntitlementError::UnknownMode(other.to_string())),
        }
    }
}

/// One excluded account, with the reason the operator is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusion {
    pub account: String,
    pub state: EntitlementState,
    pub reason: ExclusionReason,
    pub plan: Option<String>,
}

/// The result of gating a candidate list.
#[derive(Debug, Clone)]
pub struct GateOutcome {
    /// The accounts selection may score. In `Advise` mode this is every account.
    pub kept: Vec<Account>,
    /// Every account the gate would exclude, whatever the mode.
    pub excluded: Vec<Exclusion>,
}

#[derive(Debug, Error)]
pub enum EntitlementError {
    #[error("unknown entitlement mode {0:?}; expected off, advise or enforce")]
    UnknownMode(String),
    /// Fail-closed: every candidate was excluded. Nothing is picked silently.
    #[error("no entitled {agent} account; {}", describe(.exclusions))]
    NoEntitledAccount {
        agent: String,
        exclusions: Vec<Exclusion>,
    },
}

fn describe(exclusions: &[Exclusion]) -> String {
    exclusions
        .iter()
        .map(|e| format!("{} excluded: {}", e.account, e.reason.as_str()))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Applies the gate to a candidate list for one need.
///
/// `Enforce` returns [`EntitlementError::NoEntitledAccount`] when nothing is left, so
/// a launch never falls through to an account the plan cannot serve.
pub fn gate_accounts(
    accounts: &[Account],
    need: &Need,
    mode: GateMode,
    now: DateTime<Utc>,
) -> Result<GateOutcome, EntitlementError> {
    if mode == GateMode::Off || !requires_known(&need.agent) {
        return Ok(GateOutcome {
            kept: accounts.to_vec(),
            excluded: Vec::new(),
        });
    }
    let mut excluded = Vec::new();
    let mut usable = Vec::with_capacity(accounts.len());
    for account in accounts {
        let fact = fact_from_telemetry(&account.telemetry);
        let classification = classify(fact.as_ref(), need, now);
        if classification.state.is_usable() {
            usable.push(account.clone());
        } else {
            excluded.push(Exclusion {
                account: account.name.clone(),
                state: classification.state,
                reason: classification.reason.unwrap_or(ExclusionReason::UnknownNoSignal),
                plan: account.telemetry.plan_tier.clone(),
            });
        }
    }
    match mode {
        GateMode::Advise => Ok(GateOutcome {
            kept: accounts.to_vec(),
            excluded,
        }),
        GateMode::Enforce => {
            if usable.is_empty() && !accounts.is_empty() {
                return Err(EntitlementError::NoEntitledAccount {
                    agent: need.agent.cli_arg().to_string(),
                    exclusions: excluded,
                });
            }
            Ok(GateOutcome {
                kept: usable,
                excluded,
            })
        }
        GateMode::Off => unreachable!("handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 27, 12, 0, 0).unwrap()
    }

    fn codex(plan: &str, observed: DateTime<Utc>) -> EntitlementFact {
        EntitlementFact {
            plan: PlanReading::Label(plan.to_string()),
            source: FactSource::IdTokenClaim,
            as_of: Some(observed),
            previous_label: None,
            plan_changed_at: None,
        }
    }

    fn need(model: Option<&str>) -> Need {
        Need {
            agent: AgentSoftware::Codex,
            model: model.map(str::to_string),
        }
    }

    fn account(name: &str, plan: Option<&str>) -> Account {
        let mut a = Account::new(name.to_string(), AgentSoftware::Codex);
        a.telemetry.plan_tier = plan.map(str::to_string);
        a.telemetry.plan_observed_at = plan.map(|_| now());
        a
    }

    #[test]
    fn label_alphabet_matches_the_spec() {
        assert!(plan_label_is_valid("plus"));
        assert!(plan_label_is_valid("team_2-x"));
        assert!(!plan_label_is_valid("Plus"));
        assert!(!plan_label_is_valid("2plus"));
        assert!(!plan_label_is_valid(""));
        assert!(!plan_label_is_valid(&"a".repeat(33)));
    }

    #[test]
    fn free_plan_lacks_codex() {
        let c = classify(Some(&codex("free", now())), &need(None), now());
        assert_eq!(c.state, EntitlementState::NotEntitled);
        assert_eq!(c.reason, Some(ExclusionReason::PlanLacksAgent));
    }

    #[test]
    fn plus_grants_codex_but_denies_the_fixture_model() {
        let fact = codex("plus", now());
        assert_eq!(
            classify(Some(&fact), &need(None), now()).state,
            EntitlementState::Entitled
        );
        let denied = classify(Some(&fact), &need(Some("orion-max")), now());
        assert_eq!(denied.reason, Some(ExclusionReason::PlanLacksModel));
        assert_eq!(
            classify(Some(&codex("pro", now())), &need(Some("orion-max")), now()).state,
            EntitlementState::Entitled
        );
    }

    #[test]
    fn unlisted_plan_is_unknown_not_granted() {
        let c = classify(Some(&codex("promax", now())), &need(None), now());
        assert_eq!(c.state, EntitlementState::Unknown);
        assert_eq!(c.reason, Some(ExclusionReason::UnknownPlanUnlisted));
    }

    #[test]
    fn unreadable_label_is_unknown() {
        let fact = EntitlementFact {
            plan: PlanReading::Unreadable,
            ..codex("plus", now())
        };
        assert_eq!(
            classify(Some(&fact), &need(None), now()).reason,
            Some(ExclusionReason::UnknownUnreadable)
        );
    }

    #[test]
    fn freshness_bands_follow_as_of_not_read_time() {
        let old_denial = codex("free", now() - ChronoDuration::hours(25));
        let c = classify(Some(&old_denial), &need(None), now());
        assert_eq!(c.state, EntitlementState::NotEntitledLastKnown);

        let old_grant = codex("plus", now() - ChronoDuration::hours(25));
        assert_eq!(
            classify(Some(&old_grant), &need(None), now()).state,
            EntitlementState::EntitledLastKnown
        );

        let stale = codex("plus", now() - ChronoDuration::hours(73));
        let c = classify(Some(&stale), &need(None), now());
        assert_eq!(c.state, EntitlementState::Unknown);
        assert_eq!(c.reason, Some(ExclusionReason::UnknownStale));
    }

    #[test]
    fn no_signal_and_no_time_are_unknown() {
        assert_eq!(
            classify(None, &need(None), now()).reason,
            Some(ExclusionReason::UnknownNoSignal)
        );
        let timeless = EntitlementFact {
            as_of: None,
            ..codex("plus", now())
        };
        assert_eq!(
            classify(Some(&timeless), &need(None), now()).reason,
            Some(ExclusionReason::UnknownNoSignal)
        );
    }

    #[test]
    fn providers_without_a_gate_are_not_gated() {
        let claude = Need {
            agent: AgentSoftware::Claude,
            model: None,
        };
        assert_eq!(
            classify(None, &claude, now()).state,
            EntitlementState::NotGated
        );
    }

    #[test]
    fn enforce_removes_a_plan_that_lacks_the_agent() {
        let accounts = vec![
            account("codex-a", Some("plus")),
            account("codex-b", Some("free")),
        ];
        let out = gate_accounts(&accounts, &need(None), GateMode::Enforce, now()).unwrap();
        let names: Vec<_> = out.kept.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["codex-a"]);
        assert_eq!(out.excluded[0].reason, ExclusionReason::PlanLacksAgent);
        assert_eq!(out.excluded[0].account, "codex-b");
    }

    #[test]
    fn advise_reports_exclusions_and_keeps_everything() {
        let accounts = vec![
            account("codex-a", Some("plus")),
            account("codex-b", Some("free")),
        ];
        let out = gate_accounts(&accounts, &need(None), GateMode::Advise, now()).unwrap();
        assert_eq!(out.kept.len(), 2);
        assert_eq!(out.excluded.len(), 1);
    }

    #[test]
    fn off_does_nothing() {
        let accounts = vec![account("codex-b", Some("free"))];
        let out = gate_accounts(&accounts, &need(None), GateMode::Off, now()).unwrap();
        assert_eq!(out.kept.len(), 1);
        assert!(out.excluded.is_empty());
    }

    #[test]
    fn enforce_fails_closed_when_no_account_is_entitled() {
        let accounts = vec![account("codex-b", Some("free")), account("codex-c", None)];
        let err = gate_accounts(&accounts, &need(None), GateMode::Enforce, now()).unwrap_err();
        match err {
            EntitlementError::NoEntitledAccount { exclusions, .. } => {
                assert_eq!(exclusions.len(), 2);
                assert_eq!(exclusions[1].reason, ExclusionReason::UnknownNoSignal);
            }
            other => panic!("expected fail-closed error, got {other}"),
        }
    }

    #[test]
    fn a_downgrade_is_detected_and_gated_out() {
        // Entitled as pro, then the id token reads free: the change is recorded and the
        // gate excludes the account on the next selection.
        let mut a = account("codex-a", None);
        a.telemetry.observe_plan_tier("pro", now() - ChronoDuration::hours(2));
        assert!(
            gate_accounts(
                std::slice::from_ref(&a),
                &need(None),
                GateMode::Enforce,
                now()
            )
            .is_ok()
        );

        a.telemetry.observe_plan_tier("free", now());
        assert_eq!(a.telemetry.previous_plan_tier.as_deref(), Some("pro"));
        assert_eq!(a.telemetry.plan_changed_at, Some(now()));
        let err = gate_accounts(
            std::slice::from_ref(&a),
            &need(None),
            GateMode::Enforce,
            now(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("entitlement_plan_lacks_agent"));
    }

    #[test]
    fn mode_parses_only_the_three_values() {
        assert_eq!(GateMode::parse("enforce").unwrap(), GateMode::Enforce);
        assert!(GateMode::parse("on").is_err());
    }
}
