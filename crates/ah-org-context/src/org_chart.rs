// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The deterministic **Org-Chart & Heartbeat projection** of a workspace
//! (`specs/Workspace-Templates.md` §"WebUI Org-Chart and Heartbeat View" ->
//! "REST API Contract").
//!
//! [`project_org_chart`] is a pure function of the merged workspace
//! configuration (JSON), the applied template's manifest data, and whatever
//! live state the caller was able to read ([`OrgChartLive`]). It performs no
//! I/O, so the REST handler (`GET /api/v1/workspaces/{id}/org-chart`) and the
//! offline `ah workspace org-chart` command render the same chart, and a newly
//! initialized workspace with no server, scheduler or ledger still renders its
//! complete structure and declared cadences.
//!
//! What comes from where:
//!
//! - roles, people, escalation chains, spend envelopes, the autonomy and
//!   question modes and the circuit-breaker ceilings: [`OrgContext`], resolved
//!   from the `org`, `workspace_template`, `question_automation` and
//!   `extensions.<template>.options` keys exactly as every other consumer
//!   resolves them ([`OrgContext::from_config`] +
//!   [`OrgContext::with_governance_from_config`]), so the chart cannot
//!   disagree with the authority decisions;
//! - a role's **department tag and title**: the applied template's manifest
//!   ([`TemplateInfo`]) - `[[org.roles]]` has no `department` field
//!   (`Workspace-Templates.md` "Materialization Details");
//! - heartbeats: the `schedules.<id>` and `triggers.<id>` tables the template
//!   materializer writes;
//! - persistent agents: the practices that run them (`workspace-coordinator`
//!   -> `@coordinator`, `spec-index-agent` -> `@spec-index`), the oracles
//!   `oracle-consensus` forks, and any `@agent` a heartbeat targets;
//! - run state, session state and spend: [`OrgChartLive`], absent unless the
//!   caller read it.

use std::collections::BTreeMap;

use ah_domain_types::{ORACLE_CONSENSUS_ORACLES, QuestionAutomationMode};
use ah_rest_api_contract::org::{
    BreakerWindowStatus, CircuitBreakerStateNode, CircuitBreakerStatus,
    DepartmentScheduleHeartbeat, EscalationChainProjection, EscalationChainSource, HeartbeatKind,
    HeartbeatLiveStatus, OracleHeartbeatNode, OracleKind, OracleLiveStatus, OrgAutonomyMode,
    OrgChartLiveSources, OrgPersonNode, OrgRoleNode, RequestCategory, RoleSpendNode,
    SpendEnvelopeNode, WorkspaceOrgChartResponse,
};
use serde_json::Value;

use crate::{
    AutonomyMode, BreakerWindow, CircuitBreakerPolicy, CircuitBreakerState, GRANT_WILDCARD,
    MonthlyUsd, OrgContext, OrgContextError, Role, SpentSoFar, WindowReading, usd_of_microdollars,
};

/// The practice that runs the `@coordinator` oracle.
const COORDINATOR_PRACTICE: &str = "workspace-coordinator";
/// The practice that runs the `@spec-index` oracle.
const SPEC_INDEX_PRACTICE: &str = "spec-index-agent";
/// The handle of the persistent coordinator oracle.
const COORDINATOR: &str = "@coordinator";
/// The handle of the persistent spec-index oracle.
const SPEC_INDEX: &str = "@spec-index";
/// The handle of the workspace Manager Agent ([`Manager-Agent.md`]).
const MANAGER: &str = "@fleet-manager";

/// Why a projection could not be built.
#[derive(Debug, thiserror::Error)]
pub enum OrgChartError {
    /// The workspace's `[org]` / governance configuration does not validate
    /// (dangling role, duplicate id, unknown mode, zero-human without an
    /// escalation chain, ...). The chart is not drawn from a configuration the
    /// authority decisions would refuse.
    #[error("the workspace's organization does not validate: {0}")]
    Org(#[from] OrgContextError),
    /// A configuration section the chart reads has the wrong shape.
    #[error("malformed `{section}` configuration: {reason}")]
    Malformed {
        /// The dotted configuration path at fault.
        section: String,
        /// What is wrong with it.
        reason: String,
    },
}

fn malformed(section: impl Into<String>, reason: impl Into<String>) -> OrgChartError {
    OrgChartError::Malformed {
        section: section.into(),
        reason: reason.into(),
    }
}

/// A role as the applied template's manifest declares it
/// (`[[workspace_template.roles]]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateRoleInfo {
    /// The role id.
    pub id: String,
    /// The role's title.
    pub title: Option<String>,
    /// The department the role owns.
    pub department: Option<String>,
}

/// The manifest data of the applied Workspace Template that the workspace file
/// does not carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateInfo {
    /// The template's Extension name (`workspace_template.name`).
    pub name: String,
    /// The template's title.
    pub title: Option<String>,
    /// The roles the template declares.
    pub roles: Vec<TemplateRoleInfo>,
}

/// The USD top-ups a `spend.approve` holder approved for the breaker's
/// windows (`spend_budget_overrides`), which raise its configured ceilings to
/// the ceilings in force ([`CircuitBreakerPolicy::with_top_ups`],
/// `specs/Spend-Circuit-Breakers.md` §"Workspace-Template Circuit Breaker"
/// item 4). Zero when nobody approved one.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BreakerTopUps {
    /// The current daily window's top-ups, USD.
    pub daily_usd: f64,
    /// The current monthly window's top-ups, USD.
    pub monthly_usd: f64,
}

/// The live state the caller was able to read. Everything is optional: the
/// default is "nothing consulted", which yields the offline projection.
#[derive(Debug, Clone, Default)]
pub struct OrgChartLive {
    /// Which sources were consulted (reported verbatim in the response).
    pub sources: OrgChartLiveSources,
    /// Cumulative spend, from the spend ledger.
    pub spent: Option<SpentSoFar>,
    /// The top-ups that raise the breaker's ceilings; applied only with
    /// [`Self::spent`].
    pub top_ups: BreakerTopUps,
    /// Each role's spend in the current calendar month (UTC), integer
    /// microdollars, by role id: the `role` scope's `monthly` rollup of the
    /// spend ledger. `None` when the ledger was not read, which leaves every
    /// `roles[].periodSpend` absent; in a map that was read, a role with no
    /// entry spent nothing.
    pub role_spent_microdollars: Option<BTreeMap<String, u64>>,
    /// Live persistent sessions by handle (`@coordinator`).
    pub oracle_sessions: BTreeMap<String, OracleLiveStatus>,
    /// Scheduler state by `schedules.<id>`.
    pub schedules: BTreeMap<String, HeartbeatLiveStatus>,
    /// Trigger binding state by `triggers.<id>`.
    pub triggers: BTreeMap<String, HeartbeatLiveStatus>,
}

/// The name of the applied template recorded in `config`
/// (`workspace_template.name`), so a caller can look its manifest up.
pub fn workspace_template_name(config: &Value) -> Option<&str> {
    config.get("workspace_template")?.get("name")?.as_str()
}

/// Look up `snake_case` in `obj`, falling back to its kebab-case spelling.
fn key<'a>(obj: &'a Value, snake: &str) -> Option<&'a Value> {
    obj.get(snake).or_else(|| obj.get(snake.replace('_', "-")))
}

fn optional_text(obj: &Value, section: &str, snake: &str) -> Result<Option<String>, OrgChartError> {
    match key(obj, snake) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(malformed(format!("{section}.{snake}"), "expected a string")),
    }
}

fn required_text(obj: &Value, section: &str, snake: &str) -> Result<String, OrgChartError> {
    optional_text(obj, section, snake)?
        .ok_or_else(|| malformed(format!("{section}.{snake}"), "is required"))
}

fn enabled_flag(obj: &Value, section: &str) -> Result<bool, OrgChartError> {
    match obj.get("enabled") {
        None | Some(Value::Null) => Ok(true),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(malformed(
            format!("{section}.enabled"),
            "expected a boolean",
        )),
    }
}

fn envelope_node(monthly: &MonthlyUsd) -> SpendEnvelopeNode {
    match monthly {
        MonthlyUsd::Unlimited => SpendEnvelopeNode {
            unlimited: true,
            monthly_usd: None,
        },
        MonthlyUsd::Amount(cap) => SpendEnvelopeNode {
            unlimited: false,
            monthly_usd: Some(*cap),
        },
    }
}

/// A role's spend this month against its `[org.spend]` envelope; `None` when
/// the ledger was not read (absent, never zero-filled).
fn role_spend(
    role: &Role,
    ctx: &OrgContext,
    spent: Option<&BTreeMap<String, u64>>,
) -> Option<RoleSpendNode> {
    let spent_usd = usd_of_microdollars(spent?.get(&role.id).copied().unwrap_or(0));
    let envelope = ctx.spend.as_ref().and_then(|spend| spend.0.get(&role.id)).and_then(|env| {
        match env.monthly_usd {
            MonthlyUsd::Amount(cap) => Some(cap),
            MonthlyUsd::Unlimited => None,
        }
    });
    // The breaker's window arithmetic, over the envelope as the ceiling.
    let reading = WindowReading::read(envelope, spent_usd);
    Some(RoleSpendNode {
        spent_usd,
        envelope_used_percent: reading.used_percent,
        envelope_remaining_percent: reading.used_percent.map(|used| (100.0 - used).max(0.0)),
    })
}

fn role_node(
    role: &Role,
    ctx: &OrgContext,
    template: Option<&TemplateInfo>,
    spent: Option<&BTreeMap<String, u64>>,
) -> OrgRoleNode {
    let declared = template.and_then(|t| t.roles.iter().find(|r| r.id == role.id));
    let grants_all = role.grants.iter().any(|g| g == GRANT_WILDCARD);
    // `BTreeSet` order is the category vocabulary's declaration order.
    let categories: std::collections::BTreeSet<RequestCategory> = if grants_all {
        RequestCategory::ALL.into_iter().collect()
    } else {
        role.grants.iter().filter_map(|g| RequestCategory::parse(g)).collect()
    };
    OrgRoleNode {
        id: role.id.clone(),
        title: declared.and_then(|r| r.title.clone()).or_else(|| role.description.clone()),
        department: declared.and_then(|r| r.department.clone()),
        grants: categories.iter().map(|c| c.as_str().to_string()).collect(),
        grants_all,
        spend_envelope: ctx
            .spend
            .as_ref()
            .and_then(|spend| spend.0.get(&role.id))
            .map(|env| envelope_node(&env.monthly_usd)),
        period_spend: role_spend(role, ctx, spent),
    }
}

/// The ordered, de-duplicated people holding any role of `roles`
/// (the expansion `OrgContext::escalation_people` performs for a category).
fn people_holding(ctx: &OrgContext, roles: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for role_id in roles {
        for person in &ctx.people {
            if person.roles.iter().any(|r| r == role_id) && !out.contains(&person.id) {
                out.push(person.id.clone());
            }
        }
    }
    out
}

fn escalation_chains(ctx: &OrgContext) -> Vec<EscalationChainProjection> {
    let Some(escalation) = ctx.escalation.as_ref() else {
        return Vec::new();
    };
    let mut chains: Vec<EscalationChainProjection> = RequestCategory::ALL
        .into_iter()
        .map(|category| {
            let own = escalation
                .by_category
                .get(category.as_str())
                .is_some_and(|chain| !chain.is_empty());
            let roles = ctx.escalation_chain(category);
            EscalationChainProjection {
                category: category.as_str().to_string(),
                source: if own {
                    EscalationChainSource::Category
                } else {
                    EscalationChainSource::Default
                },
                people: people_holding(ctx, &roles),
                roles: roles.into_iter().map(str::to_string).collect(),
            }
        })
        .collect();
    let default: Vec<&str> = escalation.default.iter().map(String::as_str).collect();
    chains.push(EscalationChainProjection {
        category: "default".to_string(),
        source: EscalationChainSource::Default,
        people: people_holding(ctx, &default),
        roles: escalation.default.clone(),
    });
    chains
}

fn window_status(ceiling: Option<f64>, reading: Option<&WindowReading>) -> BreakerWindowStatus {
    match reading {
        Some(reading) => BreakerWindowStatus {
            ceiling_usd: reading.ceiling_usd,
            spent_usd: Some(reading.spent_usd),
            remaining_usd: reading.remaining_usd,
            used_percent: reading.used_percent,
            exhausted: Some(reading.exhausted),
        },
        None => BreakerWindowStatus {
            ceiling_usd: ceiling,
            spent_usd: None,
            remaining_usd: None,
            used_percent: None,
            exhausted: None,
        },
    }
}

fn circuit_breaker(
    ctx: &OrgContext,
    spent: Option<SpentSoFar>,
    top_ups: BreakerTopUps,
) -> CircuitBreakerStatus {
    let configured: CircuitBreakerPolicy =
        ctx.circuit_breaker_policy().cloned().unwrap_or_default();
    let escalation_people = ctx
        .circuit_breaker_escalation_people()
        .into_iter()
        .map(str::to_string)
        .collect();
    let common = |state, spent_known, daily, monthly, tripped, invalid| CircuitBreakerStatus {
        state,
        spent_known,
        daily,
        monthly,
        tripped_windows: tripped,
        invalid_observation: invalid,
        min_consensus_vendors: configured.min_consensus_vendors,
        escalation_target_role: configured.escalation_target_role.clone(),
        escalation_people,
    };
    match spent {
        Some(spent) => {
            // The ceilings in force, as the dispatch gate weighs them
            // (`WorkspaceBreaker::evaluate` in the REST server).
            let policy = configured.with_top_ups(top_ups.daily_usd, top_ups.monthly_usd);
            let status = policy.evaluate(spent);
            let state = match status.state {
                CircuitBreakerState::Unlimited => CircuitBreakerStateNode::Unlimited,
                CircuitBreakerState::Armed => CircuitBreakerStateNode::Armed,
                CircuitBreakerState::Tripped => CircuitBreakerStateNode::Tripped,
            };
            let tripped = status
                .tripped_windows
                .iter()
                .map(|w| match w {
                    BreakerWindow::Daily => "daily".to_string(),
                    BreakerWindow::Monthly => "monthly".to_string(),
                })
                .collect();
            common(
                state,
                true,
                window_status(policy.daily_ceiling_usd, Some(&status.daily)),
                window_status(policy.monthly_ceiling_usd, Some(&status.monthly)),
                tripped,
                status.invalid_observation,
            )
        }
        None => {
            // No ledger reading: the ceilings are known, whether one is
            // reached is not. A configured breaker is `unobserved`, never
            // `armed` - a reader must not take "no data" for "safe".
            let policy = &configured;
            let unlimited =
                policy.daily_ceiling_usd.is_none() && policy.monthly_ceiling_usd.is_none();
            common(
                if unlimited {
                    CircuitBreakerStateNode::Unlimited
                } else {
                    CircuitBreakerStateNode::Unobserved
                },
                false,
                window_status(policy.daily_ceiling_usd, None),
                window_status(policy.monthly_ceiling_usd, None),
                Vec::new(),
                false,
            )
        }
    }
}

/// The declared `schedules.<id>` / `triggers.<id>` entries as heartbeats:
/// schedules by id, then triggers by id.
fn heartbeats(
    config: &Value,
    roles: &[OrgRoleNode],
    live: &OrgChartLive,
) -> Result<Vec<DepartmentScheduleHeartbeat>, OrgChartError> {
    let department_of_role = |role: &Option<String>| -> Option<String> {
        let role = role.as_deref()?;
        roles.iter().find(|r| r.id == role)?.department.clone()
    };
    let mut out = Vec::new();
    for (table, kind) in [
        ("schedules", HeartbeatKind::Schedule),
        ("triggers", HeartbeatKind::Trigger),
    ] {
        let entries = match config.get(table) {
            None | Some(Value::Null) => continue,
            Some(Value::Object(map)) => map,
            Some(_) => return Err(malformed(table, "expected a table of entries by id")),
        };
        // `serde_json::Map` is insertion-ordered or sorted depending on the
        // feature set of the whole build; sort so the order never depends on it.
        let mut ids: Vec<&String> = entries.keys().collect();
        ids.sort();
        for id in ids {
            let entry = &entries[id];
            let section = format!("{table}.{id}");
            if !entry.is_object() {
                return Err(malformed(&section, "expected a table"));
            }
            let owner_role = optional_text(entry, &section, "owner_role")?;
            let department = optional_text(entry, &section, "department")?
                .or_else(|| department_of_role(&owner_role));
            let (cron, source, mode, live_status) = match kind {
                HeartbeatKind::Schedule => (
                    Some(required_text(entry, &section, "cron")?),
                    None,
                    None,
                    live.schedules.get(id.as_str()),
                ),
                HeartbeatKind::Trigger => (
                    None,
                    Some(required_text(entry, &section, "source")?),
                    optional_text(entry, &section, "mode")?,
                    live.triggers.get(id.as_str()),
                ),
            };
            out.push(DepartmentScheduleHeartbeat {
                id: id.clone(),
                kind,
                title: optional_text(entry, &section, "title")?,
                department,
                cron,
                source,
                mode,
                target: optional_text(entry, &section, "target")?,
                owner_role,
                enabled: enabled_flag(entry, &section)?,
                live: live_status.cloned(),
            });
        }
    }
    Ok(out)
}

/// The persistent agents the workspace declares, `@coordinator` and
/// `@spec-index` first.
fn oracles(
    config: &Value,
    mode: QuestionAutomationMode,
    heartbeats: &[DepartmentScheduleHeartbeat],
    live: &OrgChartLive,
) -> Result<Vec<OracleHeartbeatNode>, OrgChartError> {
    let mut declared: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut declare = |name: &str, why: String| {
        let reasons = declared.entry(name.to_string()).or_default();
        if !reasons.contains(&why) {
            reasons.push(why);
        }
    };

    let practices = match config.get("workspace_template").and_then(|t| key(t, "enabled_practices"))
    {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| {
                    malformed("workspace_template.enabled_practices", "expected strings")
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(malformed(
                "workspace_template.enabled_practices",
                "expected a list",
            ));
        }
    };
    for practice in &practices {
        let agent = match practice.as_str() {
            COORDINATOR_PRACTICE => COORDINATOR,
            SPEC_INDEX_PRACTICE => SPEC_INDEX,
            _ => continue,
        };
        declare(agent, format!("practice:{practice}"));
    }
    if mode == QuestionAutomationMode::OracleConsensus {
        for agent in ORACLE_CONSENSUS_ORACLES {
            declare(agent, "question-automation:oracle-consensus".to_string());
        }
    }
    for heartbeat in heartbeats {
        if let Some(target) = heartbeat.target.as_deref().filter(|t| t.starts_with('@')) {
            let table = match heartbeat.kind {
                HeartbeatKind::Schedule => "schedule",
                HeartbeatKind::Trigger => "trigger",
            };
            declare(target, format!("{table}:{}", heartbeat.id));
        }
    }

    let rank = |name: &str| match name {
        COORDINATOR => 0,
        SPEC_INDEX => 1,
        _ => 2,
    };
    let mut names: Vec<String> = declared.keys().cloned().collect();
    names.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a.cmp(b)));
    Ok(names
        .into_iter()
        .map(|name| OracleHeartbeatNode {
            kind: if name == MANAGER {
                OracleKind::Manager
            } else {
                OracleKind::Oracle
            },
            consensus_voter: mode == QuestionAutomationMode::OracleConsensus
                && ORACLE_CONSENSUS_ORACLES.contains(&name.as_str()),
            declared_by: declared.remove(&name).unwrap_or_default(),
            live: live.oracle_sessions.get(&name).cloned(),
            name,
        })
        .collect())
}

/// Project the workspace's organizational topology, persistent agents,
/// recurring heartbeats and circuit-breaker.
///
/// - `workspace_id` is echoed into the response (absent for a local,
///   not-enrolled workspace).
/// - `config` is the merged workspace configuration as JSON (`org`,
///   `workspace_template`, `question_automation`, `extensions`, `schedules`,
///   `triggers`).
/// - `template` is the manifest data of the template `config` names; it is
///   ignored when its name differs from `workspace_template.name`, so a stale
///   lookup can never label the wrong workspace.
/// - `live` is what the caller read; [`OrgChartLive::default`] is the offline
///   projection.
///
/// **Fail-closed on configuration**, like every consumer of the same keys: a
/// configuration `OrgContext` would refuse, or a schedule without a `cron`, is
/// an error rather than a partial chart.
pub fn project_org_chart(
    workspace_id: Option<&str>,
    config: &Value,
    template: Option<&TemplateInfo>,
    live: &OrgChartLive,
) -> Result<WorkspaceOrgChartResponse, OrgChartError> {
    let org_config = match config.get("org") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<ah_config_types::org::OrgConfig>(value.clone())
                .map_err(|error| malformed("org", error.to_string()))?,
        ),
    };
    let ctx = OrgContext::from_config(org_config.as_ref())?.with_governance_from_config(config)?;
    let template_name = workspace_template_name(config).map(str::to_string);
    let template = template.filter(|t| Some(t.name.as_str()) == template_name.as_deref());

    let role_spent = live.role_spent_microdollars.as_ref();
    let roles: Vec<OrgRoleNode> =
        ctx.roles.iter().map(|r| role_node(r, &ctx, template, role_spent)).collect();
    let people: Vec<OrgPersonNode> = ctx
        .people
        .iter()
        .map(|person| OrgPersonNode {
            id: person.id.clone(),
            name: person.name.clone(),
            roles: person.roles.clone(),
            channels: person
                .chat
                .as_ref()
                .map(|chat| chat.keys().cloned().collect())
                .unwrap_or_default(),
            spend_envelope: ctx.spend_envelope(&person.id).as_ref().map(envelope_node),
        })
        .collect();
    let heartbeats = heartbeats(config, &roles, live)?;
    let question_automation = ctx.question_automation_mode();

    Ok(WorkspaceOrgChartResponse {
        workspace_id: workspace_id.map(str::to_string),
        org_name: ctx.org.as_ref().and_then(|org| org.name.clone()),
        template_name,
        template_title: template.and_then(|t| t.title.clone()),
        autonomy_mode: match ctx.autonomy_mode() {
            AutonomyMode::DepartmentOwner => OrgAutonomyMode::DepartmentOwner,
            AutonomyMode::ZeroHuman => OrgAutonomyMode::ZeroHuman,
        },
        question_automation,
        roles,
        people,
        escalation_chains: escalation_chains(&ctx),
        oracles: oracles(config, question_automation, &heartbeats, live)?,
        heartbeats,
        circuit_breaker: circuit_breaker(&ctx, live.spent, live.top_ups),
        live_sources: live.sources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{seat_bound_trustee, template_workspace_config};
    use ah_extensions::builtin::BuiltinCatalog;
    use ah_rest_api_contract::org::{HeartbeatRunStatus, OracleSessionStatus};
    use serde_json::json;

    /// The applied template's manifest data, from the real embedded manifest.
    fn template_info(name: &str) -> TemplateInfo {
        let catalog = BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
        let manifest = &catalog.get(name).expect("built-in template").manifest;
        let spec = manifest.workspace_template.as_ref().expect("workspace template");
        TemplateInfo {
            name: name.to_string(),
            title: manifest.title.clone(),
            roles: spec
                .roles
                .iter()
                .map(|r| TemplateRoleInfo {
                    id: r.id.clone(),
                    title: r.title.clone(),
                    department: r.department.clone(),
                })
                .collect(),
        }
    }

    /// `template_workspace_config` plus the `schedules` / `triggers` /
    /// `enabled_practices` keys the materializer writes for `template`, and a
    /// trustee bound to an account on its `spend.approve` chain, without whom
    /// a template with a ceiling does not resolve (`seat_bound_trustee`).
    fn full_config(name: &str) -> Value {
        let catalog = BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
        let manifest = &catalog.get(name).expect("built-in template").manifest;
        let spec = manifest.resolve_workspace_template(&Default::default()).expect("resolves");
        let mut config = template_workspace_config(name, &[]);
        seat_bound_trustee(&mut config);
        config["workspace_template"]["enabled_practices"] = json!(spec.enabled_practices);
        let mut schedules = serde_json::Map::new();
        for s in &spec.schedules {
            schedules.insert(
                s.id.clone(),
                json!({
                    "enabled": true,
                    "title": s.title,
                    "department": s.department,
                    "cron": s.cron,
                    "target": s.target,
                    "owner-role": s.owner_role,
                    "prompt": s.prompt,
                }),
            );
        }
        config["schedules"] = Value::Object(schedules);
        let mut triggers = serde_json::Map::new();
        for t in &spec.triggers {
            triggers.insert(
                t.id.clone(),
                json!({
                    "enabled": true,
                    "source": t.source,
                    "mode": t.mode,
                    "target": t.target,
                    "owner-role": t.owner_role,
                }),
            );
        }
        if !triggers.is_empty() {
            config["triggers"] = Value::Object(triggers);
        }
        config
    }

    fn offline(name: &str) -> WorkspaceOrgChartResponse {
        project_org_chart(
            None,
            &full_config(name),
            Some(&template_info(name)),
            &OrgChartLive::default(),
        )
        .expect("the shipped template projects")
    }

    /// Every shipped template projects offline with no live state: a newly
    /// initialized workspace renders its structure and declared cadences, and
    /// each live field is absent (not zero-filled).
    #[test]
    fn every_shipped_template_projects_offline_with_declared_cadences() {
        let catalog = BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded());
        let names: Vec<String> = catalog.workspace_templates().map(|e| e.name.clone()).collect();
        assert_eq!(names.len(), 6, "{names:?}");
        for name in names {
            let chart = offline(&name);
            let spec = template_info(&name);
            assert_eq!(chart.template_name.as_deref(), Some(name.as_str()));
            assert_eq!(chart.template_title, spec.title, "{name}");
            assert_eq!(
                chart.roles.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
                spec.roles.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
                "{name}: role topology"
            );
            assert!(!chart.heartbeats.is_empty(), "{name}: declared cadences");
            assert!(
                chart.heartbeats.iter().all(|h| h.live.is_none()),
                "{name}: no live state offline"
            );
            assert!(chart.oracles.iter().all(|o| o.live.is_none()), "{name}");
            assert_eq!(chart.live_sources, OrgChartLiveSources::default());
            assert!(!chart.circuit_breaker.spent_known, "{name}");
            assert!(
                chart.roles.iter().all(|r| r.period_spend.is_none()),
                "{name}: no per-role spend offline"
            );
            // The two persistent oracles the practices run are on every chart.
            let names: Vec<&str> = chart.oracles.iter().map(|o| o.name.as_str()).collect();
            assert_eq!(&names[..2], ["@coordinator", "@spec-index"], "{name}");
            // Deterministic: projecting twice yields the same chart.
            assert_eq!(chart, offline(&name), "{name}");
        }
    }

    #[test]
    fn department_owner_template_reads_department_and_title_from_the_manifest() {
        let chart = offline("solo-full-company");
        assert_eq!(chart.autonomy_mode, OrgAutonomyMode::DepartmentOwner);
        assert_eq!(chart.question_automation, QuestionAutomationMode::Manager);
        let founder = chart.roles.iter().find(|r| r.id == "founder_owner").expect("founder");
        assert!(founder.grants_all, "founder holds `*`");
        assert_eq!(founder.grants.len(), RequestCategory::ALL.len());
        let marketing = chart.roles.iter().find(|r| r.id == "marketing_owner").expect("marketing");
        assert_eq!(marketing.department.as_deref(), Some("marketing"));
        assert!(marketing.title.is_some());
        // The materialized `[[org.roles]]` carries the title as its description
        // and no department: the department could only come from the manifest.
        let config = full_config("solo-full-company");
        assert!(config["org"]["roles"][0].get("department").is_none());
        // A stale template lookup never labels the wrong workspace.
        let stale = project_org_chart(
            None,
            &config,
            Some(&template_info("engineering-department")),
            &OrgChartLive::default(),
        )
        .expect("projects");
        assert!(stale.template_title.is_none());
        assert!(stale.roles.iter().all(|r| r.department.is_none()));
        // Heartbeats take their department from the entry.
        let briefing = chart
            .heartbeats
            .iter()
            .find(|h| h.id == "daily-cross-department-briefing")
            .expect("briefing");
        assert_eq!(briefing.kind, HeartbeatKind::Schedule);
        assert_eq!(briefing.cron.as_deref(), Some("0 8 * * *"));
        assert_eq!(briefing.target.as_deref(), Some("@coordinator"));
    }

    #[test]
    fn escalation_chains_cover_every_category_and_the_default() {
        let mut config = full_config("solo-full-company");
        config["org"]["people"] = json!([
            { "id": "ada", "name": "Ada", "roles": ["founder_owner"], "chat": { "slack": "U1", "telegram": "@ada" },
              "ah-user-ids": ["acct-ada"] },
            { "id": "bob", "roles": ["marketing_owner"] },
        ]);
        let chart = project_org_chart(
            Some("ws_X"),
            &config,
            Some(&template_info("solo-full-company")),
            &OrgChartLive::default(),
        )
        .expect("projects");
        assert_eq!(chart.workspace_id.as_deref(), Some("ws_X"));
        assert_eq!(
            chart.escalation_chains.len(),
            RequestCategory::ALL.len() + 1
        );
        let publication = chart
            .escalation_chains
            .iter()
            .find(|c| c.category == "publication.approve")
            .expect("publication.approve");
        assert_eq!(publication.source, EscalationChainSource::Category);
        assert_eq!(
            publication.roles.first().map(String::as_str),
            Some("marketing_owner")
        );
        assert_eq!(
            publication.people,
            ["bob", "ada"],
            "role order, then roster"
        );
        assert_eq!(
            chart.escalation_chains.last().expect("default").category,
            "default"
        );
        let ada = chart.people.iter().find(|p| p.id == "ada").expect("ada");
        assert_eq!(ada.channels, ["slack", "telegram"], "channel names only");
        assert!(
            serde_json::to_string(&chart).expect("json").find("U1").is_none(),
            "chat handles are not projected"
        );
        // No `[org.escalation]` -> no chains. Nobody could be paged on a
        // trip, so the template's ceiling is taken out too, or the
        // configuration would be refused.
        let mut bare = config.clone();
        bare["org"].as_object_mut().expect("org").remove("escalation");
        bare["extensions"]["solo-full-company"]["options"]
            .as_object_mut()
            .expect("options")
            .remove("monthly_spend_cap_usd");
        let chart = project_org_chart(None, &bare, None, &OrgChartLive::default());
        assert!(chart.expect("projects").escalation_chains.is_empty());
    }

    #[test]
    fn zero_human_template_projects_oracle_consensus_and_an_unobserved_breaker() {
        let chart = offline("zero-human-company");
        assert_eq!(chart.autonomy_mode, OrgAutonomyMode::ZeroHuman);
        assert_eq!(
            chart.question_automation,
            QuestionAutomationMode::OracleConsensus
        );
        assert!(chart.oracles.iter().take(2).all(|o| o.consensus_voter));
        assert!(
            chart.oracles[0]
                .declared_by
                .contains(&"question-automation:oracle-consensus".to_string())
        );
        let breaker = &chart.circuit_breaker;
        assert_eq!(breaker.state, CircuitBreakerStateNode::Unobserved);
        assert!(!breaker.spent_known);
        assert_eq!(breaker.daily.ceiling_usd, Some(100.0));
        assert_eq!(breaker.monthly.ceiling_usd, Some(2500.0));
        assert_eq!(breaker.daily.spent_usd, None);
        assert_eq!(breaker.daily.exhausted, None);
        assert_eq!(breaker.min_consensus_vendors, 3);
        assert_eq!(
            breaker.escalation_target_role.as_deref(),
            Some("human_trustee")
        );
    }

    #[test]
    fn a_ledger_reading_arms_trips_and_fails_closed() {
        let config = full_config("zero-human-company");
        let template = template_info("zero-human-company");
        let with = |spent| {
            let live = OrgChartLive {
                sources: OrgChartLiveSources {
                    spend_ledger: true,
                    ..Default::default()
                },
                spent: Some(spent),
                ..Default::default()
            };
            project_org_chart(None, &config, Some(&template), &live)
                .expect("projects")
                .circuit_breaker
        };
        let armed = with(SpentSoFar {
            daily_usd: 25.0,
            monthly_usd: 500.0,
        });
        assert_eq!(armed.state, CircuitBreakerStateNode::Armed);
        assert!(armed.spent_known);
        assert_eq!(armed.daily.used_percent, Some(25.0));
        assert_eq!(armed.monthly.remaining_usd, Some(2000.0));
        assert_eq!(armed.daily.exhausted, Some(false));

        let tripped = with(SpentSoFar {
            daily_usd: 100.0,
            monthly_usd: 500.0,
        });
        assert_eq!(tripped.state, CircuitBreakerStateNode::Tripped);
        assert_eq!(tripped.tripped_windows, ["daily"]);

        let invalid = with(SpentSoFar {
            daily_usd: -1.0,
            monthly_usd: 0.0,
        });
        assert_eq!(invalid.state, CircuitBreakerStateNode::Tripped);
        assert!(invalid.invalid_observation);

        // No ceilings at all: unlimited, with or without a reading.
        let bare = project_org_chart(None, &json!({}), None, &OrgChartLive::default())
            .expect("an empty configuration projects");
        assert_eq!(
            bare.circuit_breaker.state,
            CircuitBreakerStateNode::Unlimited
        );
        assert!(bare.roles.is_empty() && bare.oracles.is_empty() && bare.heartbeats.is_empty());
    }

    /// The ledger's per-role spend and the breaker's top-ups (Spend
    /// Circuit-Breakers M8): a role with an envelope reports the share used
    /// and left, an `unlimited` role its spend only, a role the ledger has no
    /// row for a real zero; an approved top-up raises the ceiling in force, so
    /// the spend that tripped the configured ceiling reads armed against it.
    #[test]
    fn ledger_role_spend_and_top_ups_are_projected() {
        let config = full_config("zero-human-company");
        let template = template_info("zero-human-company");
        let mut live = OrgChartLive {
            sources: OrgChartLiveSources {
                spend_ledger: true,
                ..Default::default()
            },
            spent: Some(SpentSoFar {
                daily_usd: 120.0,
                monthly_usd: 625.0,
            }),
            role_spent_microdollars: Some(BTreeMap::from([(
                "autonomous_governor".to_string(),
                625_000_000,
            )])),
            ..Default::default()
        };
        let chart = project_org_chart(None, &config, Some(&template), &live).expect("projects");
        assert_eq!(
            chart.circuit_breaker.state,
            CircuitBreakerStateNode::Tripped
        );
        let role =
            |id: &str| chart.roles.iter().find(|r| r.id == id).and_then(|r| r.period_spend.clone());
        assert_eq!(
            role("autonomous_governor"),
            Some(RoleSpendNode {
                spent_usd: 625.0,
                envelope_used_percent: Some(25.0),
                envelope_remaining_percent: Some(75.0),
            })
        );
        assert_eq!(
            role("human_trustee"),
            Some(RoleSpendNode {
                spent_usd: 0.0,
                envelope_used_percent: None,
                envelope_remaining_percent: None,
            }),
            "read and unspent is a zero; an unlimited envelope has no share"
        );

        live.top_ups = BreakerTopUps {
            daily_usd: 30.0,
            monthly_usd: 0.0,
        };
        let raised = project_org_chart(None, &config, Some(&template), &live)
            .expect("projects")
            .circuit_breaker;
        assert_eq!(raised.state, CircuitBreakerStateNode::Armed);
        assert_eq!(raised.daily.ceiling_usd, Some(130.0));
        assert_eq!(raised.daily.remaining_usd, Some(10.0));
        assert_eq!(raised.monthly.ceiling_usd, Some(2500.0));

        // Top-ups without a reading change nothing: the breaker is
        // unobserved against the configured ceilings.
        live.spent = None;
        live.role_spent_microdollars = None;
        live.sources.spend_ledger = false;
        let unread = project_org_chart(None, &config, Some(&template), &live).expect("projects");
        assert_eq!(
            unread.circuit_breaker.state,
            CircuitBreakerStateNode::Unobserved
        );
        assert_eq!(unread.circuit_breaker.daily.ceiling_usd, Some(100.0));
        assert!(unread.roles.iter().all(|r| r.period_spend.is_none()));
    }

    #[test]
    fn live_state_attaches_by_id_and_handle_and_triggers_are_listed() {
        let config = full_config("zero-human-maintainer");
        let template = template_info("zero-human-maintainer");
        let mut live = OrgChartLive::default();
        live.sources.scheduled_tasks = true;
        live.sources.oracle_sessions = true;
        live.schedules.insert(
            "daily-dependency-and-security-audit".to_string(),
            HeartbeatLiveStatus {
                paused: false,
                last_run_at: Some("2026-11-04T04:00:00Z".to_string()),
                last_run_status: Some(HeartbeatRunStatus::Succeeded),
                next_run_at: Some("2026-11-05T04:00:00Z".to_string()),
                latest_session_id: None,
                latest_task_id: Some("t1".to_string()),
            },
        );
        live.oracle_sessions.insert(
            "@coordinator".to_string(),
            OracleLiveStatus {
                status: OracleSessionStatus::Idle,
                session_id: Some("s1".to_string()),
                last_event_cursor: None,
                fork_cache_hit_rate: Some(0.75),
            },
        );
        let chart = project_org_chart(None, &config, Some(&template), &live).expect("projects");
        let audit = chart
            .heartbeats
            .iter()
            .find(|h| h.id == "daily-dependency-and-security-audit")
            .expect("audit");
        assert_eq!(
            audit.live.as_ref().expect("live").last_run_status,
            Some(HeartbeatRunStatus::Succeeded)
        );
        assert!(
            chart.heartbeats.iter().filter(|h| h.id != audit.id).all(|h| h.live.is_none()),
            "live state attaches only to its own entry"
        );
        let trigger = chart
            .heartbeats
            .iter()
            .find(|h| h.kind == HeartbeatKind::Trigger)
            .expect("the maintainer's webhook trigger");
        assert_eq!(trigger.id, "issue-and-pr-webhook-triage");
        assert_eq!(trigger.source.as_deref(), Some("http-webhook"));
        assert_eq!(trigger.mode.as_deref(), Some("per-event"));
        assert!(trigger.cron.is_none());
        let coordinator = &chart.oracles[0];
        assert_eq!(coordinator.name, "@coordinator");
        assert_eq!(
            coordinator.live.as_ref().expect("live").status,
            OracleSessionStatus::Idle
        );
        // Schedules sort before triggers.
        let kinds: Vec<HeartbeatKind> = chart.heartbeats.iter().map(|h| h.kind).collect();
        let first_trigger = kinds.iter().position(|k| *k == HeartbeatKind::Trigger).unwrap();
        assert!(kinds[first_trigger..].iter().all(|k| *k == HeartbeatKind::Trigger));
        assert!(chart.live_sources.scheduled_tasks);
        assert!(!chart.live_sources.spend_ledger);
        // `@fleet-manager` is declared by the schedules that target it.
        let manager = chart.oracles.iter().find(|o| o.name == "@fleet-manager").expect("manager");
        assert_eq!(manager.kind, OracleKind::Manager);
        assert!(!manager.consensus_voter);
    }

    #[test]
    fn malformed_and_invalid_configuration_is_refused() {
        let project =
            |config: Value| project_org_chart(None, &config, None, &OrgChartLive::default());
        // A schedule without a cron.
        let error =
            project(json!({ "schedules": { "x": { "title": "t" } } })).expect_err("no cron");
        assert!(error.to_string().contains("schedules.x.cron"), "{error}");
        // A trigger without a source.
        let error = project(json!({ "triggers": { "y": {} } })).expect_err("no source");
        assert!(error.to_string().contains("triggers.y.source"), "{error}");
        // A non-table `schedules`.
        assert!(project(json!({ "schedules": [] })).is_err());
        // A configuration OrgContext refuses (dangling role in a chain).
        let error = project(json!({
            "org": { "roles": [{ "id": "a", "grants": ["task.create"] }],
                     "escalation": { "default": ["ghost"] } }
        }))
        .expect_err("dangling role");
        assert!(
            matches!(
                error,
                OrgChartError::Org(OrgContextError::UndefinedRole { .. })
            ),
            "{error}"
        );
        // An unknown autonomy mode.
        assert!(
            project(json!({ "workspace_template": { "autonomy_mode": "telepathy" } })).is_err()
        );
    }
}
