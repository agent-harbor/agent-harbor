// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Narrowing a parent's contract for a child session or graph node
//! (`specs/Execution-Profiles.md` § "Merge and narrowing rules").
//!
//! A child may narrow the run's resources but never widen its envelope:
//!
//! - grants (repositories, capabilities, credential references, tool scopes)
//!   must be subsets of the parent's;
//! - the network allowance must be within the parent's;
//! - executor requirements are only **added**: the child's requirements are
//!   the parent's plus its own, never a replacement;
//! - the child's budget is carved out of what remains of the parent's (same
//!   unit, no more than the remainder), and an unset child budget is the
//!   remainder itself (shared accounting);
//! - the child's `max-runtime` cannot exceed the parent's remaining runtime;
//! - the envelope fields (workspace, sandbox, sudo, secret shielding,
//!   sub-session launch, runtime, workspace template, repository source and
//!   path) are inherited and cannot be changed;
//! - permission flags can only be turned off.
//!
//! Every violation is a field-level diagnostic; the child contract is returned
//! only when there is none.

use std::collections::BTreeSet;

use ah_config_types::execution_profiles::parse_max_runtime;
use ah_config_types::execution_profiles::{
    ExecutionProfileBody, ProfileBudget, ProfileExecutor, ProfileTools, render_max_runtime,
};
use ah_rest_api_contract::{DiagnosticCode, FieldDiagnostic, FieldOrigin};
use serde_json::Value;

use crate::merge::network_within;

/// What a parent has used of its envelope so far.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ParentUsage {
    /// Spend so far, in the parent budget's unit (its own and its children's).
    pub spent: f64,
    /// Runtime elapsed so far, in seconds.
    pub elapsed_secs: u64,
}

fn widens(field: &str, message: String) -> FieldDiagnostic {
    FieldDiagnostic::error(
        field,
        DiagnosticCode::WidensParent,
        message,
        vec![FieldOrigin::Parent],
    )
}

/// A child grant: a subset of the parent's, or inherited when unset.
fn narrow_grant(
    field: &str,
    parent: Option<&Vec<String>>,
    child: Option<&Vec<String>>,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<Vec<String>> {
    match (parent, child) {
        (parent, None) => parent.cloned(),
        (None, Some(child)) => Some(child.clone()),
        (Some(parent), Some(child)) => {
            let allowed: BTreeSet<&String> = parent.iter().collect();
            let extra: Vec<&String> = child.iter().filter(|item| !allowed.contains(item)).collect();
            if extra.is_empty() {
                Some(child.clone())
            } else {
                out.push(widens(
                    field,
                    format!(
                        "the child asks for {} outside the parent's grant",
                        extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                    ),
                ));
                None
            }
        }
    }
}
/// A child grant of a **closed** grant field, where unset grants nothing
/// (`data-sources`, `specs/Sensitive-Data-Sources.md` § "Session
/// availability": "An unset grant grants nothing. Sub-sessions narrow from
/// their parent"). Unlike [`narrow_grant`], a parent without the grant has
/// nothing to hand down, so any source the child names widens it.
fn narrow_closed_grant(
    field: &str,
    parent: Option<&Vec<String>>,
    child: Option<&Vec<String>>,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<Vec<String>> {
    match (parent, child) {
        (None, Some(child)) if !child.is_empty() => {
            out.push(widens(
                field,
                format!(
                    "the child asks for {} but the parent was granted no {field}",
                    child.join(", ")
                ),
            ));
            None
        }
        (None, _) => None,
        (parent, child) => narrow_grant(field, parent, child, out),
    }
}

fn narrow_tools(
    parent: Option<&ProfileTools>,
    child: Option<&ProfileTools>,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<ProfileTools> {
    let (p, c) = match (parent, child) {
        (parent, None) => return parent.cloned(),
        (None, Some(child)) => return Some(child.clone()),
        (Some(p), Some(c)) => (p, c),
    };
    let per_adapter = match (&p.per_adapter, &c.per_adapter) {
        (parent, None) => parent.clone(),
        (None, Some(child)) => Some(child.clone()),
        (Some(parent), Some(child)) => {
            let mut ok = true;
            for (install, tools) in child {
                let granted: BTreeSet<&String> =
                    parent.get(install).into_iter().flatten().collect();
                let extra: Vec<&String> = tools.iter().filter(|t| !granted.contains(t)).collect();
                if !extra.is_empty() {
                    ok = false;
                    out.push(widens(
                        "tools.per-adapter",
                        format!(
                            "the child asks for tools {} of {install} outside the parent's grant",
                            extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                        ),
                    ));
                }
            }
            ok.then(|| child.clone())
        }
    };
    Some(ProfileTools {
        adapter_installs: narrow_grant(
            "tools.adapter-installs",
            p.adapter_installs.as_ref(),
            c.adapter_installs.as_ref(),
            out,
        ),
        per_adapter,
        network_agnostic: narrow_grant(
            "tools.network-agnostic",
            p.network_agnostic.as_ref(),
            c.network_agnostic.as_ref(),
            out,
        ),
        external_mcp: narrow_grant(
            "tools.external-mcp",
            p.external_mcp.as_ref(),
            c.external_mcp.as_ref(),
            out,
        ),
    })
}

/// Union preserving the parent's order, then the child's additions.
fn added<T: PartialEq + Clone>(parent: Option<&Vec<T>>, child: Option<&Vec<T>>) -> Option<Vec<T>> {
    if parent.is_none() && child.is_none() {
        return None;
    }
    let mut out: Vec<T> = parent.cloned().unwrap_or_default();
    for item in child.into_iter().flatten() {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    Some(out)
}

fn narrow_executor(
    parent: Option<&ProfileExecutor>,
    child: Option<&ProfileExecutor>,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<ProfileExecutor> {
    if parent.is_none() && child.is_none() {
        return None;
    }
    let default = ProfileExecutor::default();
    let p = parent.unwrap_or(&default);
    let c = child.unwrap_or(&default);
    let optional_hosts = match (&p.optional_hosts, &c.optional_hosts) {
        (parent, None) => parent.clone(),
        (None, Some(child)) => Some(child.clone()),
        (Some(parent), Some(child)) => {
            narrow_grant("executor.optional-hosts", Some(parent), Some(child), out)
        }
    };
    if c.fleet.is_some() && c.fleet != p.fleet {
        out.push(widens(
            "executor.fleet",
            "the child cannot change the parent's fleet placement".to_string(),
        ));
    }
    Some(ProfileExecutor {
        requires: added(p.requires.as_ref(), c.requires.as_ref()),
        required_hosts: added(p.required_hosts.as_ref(), c.required_hosts.as_ref()),
        optional_hosts,
        fleet: p.fleet.clone(),
    })
}

fn narrow_budget(
    parent: Option<ProfileBudget>,
    child: Option<ProfileBudget>,
    usage: ParentUsage,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<ProfileBudget> {
    let Some(parent) = parent else {
        return child;
    };
    let remaining = (parent.total - usage.spent).max(0.0);
    match child {
        None => Some(ProfileBudget {
            unit: parent.unit,
            total: remaining,
        }),
        Some(child) if child.unit != parent.unit => {
            out.push(FieldDiagnostic::error(
                "budget",
                DiagnosticCode::BudgetUnitMismatch,
                "a child budget is carved out of the parent's and must count the same unit",
                vec![FieldOrigin::Parent],
            ));
            None
        }
        Some(child) if child.total > remaining => {
            out.push(FieldDiagnostic::error(
                "budget",
                DiagnosticCode::ExceedsParentBudget,
                format!(
                    "the child asks for {} but only {remaining} of the parent's budget remains",
                    child.total
                ),
                vec![FieldOrigin::Parent],
            ));
            None
        }
        Some(child) => Some(child),
    }
}

fn narrow_runtime(
    parent: Option<&String>,
    child: Option<&String>,
    usage: ParentUsage,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<String> {
    let parent_secs = parent.and_then(|text| parse_max_runtime(text).ok());
    let child_secs = match child.map(|text| parse_max_runtime(text)) {
        Some(Err(message)) => {
            out.push(FieldDiagnostic::error(
                "max-runtime",
                DiagnosticCode::InvalidValue,
                message,
                Vec::new(),
            ));
            return None;
        }
        Some(Ok(secs)) => Some(secs),
        None => None,
    };
    let Some(parent_secs) = parent_secs else {
        return child_secs.map(render_max_runtime);
    };
    let remaining = parent_secs.saturating_sub(usage.elapsed_secs);
    if remaining == 0 {
        out.push(FieldDiagnostic::error(
            "max-runtime",
            DiagnosticCode::ExceedsParentRuntime,
            "the parent has no runtime left",
            vec![FieldOrigin::Parent],
        ));
        return None;
    }
    match child_secs {
        None => Some(render_max_runtime(remaining)),
        Some(child) if child > remaining => {
            out.push(FieldDiagnostic::error(
                "max-runtime",
                DiagnosticCode::ExceedsParentRuntime,
                format!(
                    "the child asks for {} but only {} of the parent's runtime remains",
                    render_max_runtime(child),
                    render_max_runtime(remaining)
                ),
                vec![FieldOrigin::Parent],
            ));
            None
        }
        Some(child) => Some(render_max_runtime(child)),
    }
}

fn narrow_flag(
    field: &str,
    parent: Option<bool>,
    child: Option<bool>,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<bool> {
    match (parent, child) {
        (Some(false), Some(true)) | (None, Some(true)) => {
            out.push(widens(field, format!("the parent does not allow {field}")));
            None
        }
        (parent, None) => parent,
        (_, child) => child,
    }
}

/// An envelope field: inherited, unchangeable.
fn inherited<T: PartialEq + Clone>(
    field: &str,
    parent: &Option<T>,
    child: &Option<T>,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<T> {
    if child.is_some() && child != parent {
        out.push(widens(
            field,
            format!("{field} is part of the parent's envelope and cannot be changed"),
        ));
    }
    parent.clone()
}

/// The child contract `child` asks for within `parent`'s envelope, given what
/// the parent has used so far.
pub fn narrow_child(
    parent: &ExecutionProfileBody,
    usage: ParentUsage,
    child: &ExecutionProfileBody,
) -> Result<ExecutionProfileBody, Vec<FieldDiagnostic>> {
    let mut out = Vec::new();
    let network = match (&parent.network, &child.network) {
        (parent, None) => parent.clone(),
        (None, Some(child)) => Some(child.clone()),
        (Some(p), Some(c)) => {
            if network_within(c, p) {
                Some(c.clone())
            } else {
                out.push(widens(
                    "network",
                    "the child's network allowance is wider than the parent's".to_string(),
                ));
                None
            }
        }
    };
    let narrowed = ExecutionProfileBody {
        description: child.description.clone(),
        workspace: inherited("workspace", &parent.workspace, &child.workspace, &mut out),
        snapshot_preference: child
            .snapshot_preference
            .clone()
            .or_else(|| parent.snapshot_preference.clone()),
        projects: child.projects.clone().or_else(|| parent.projects.clone()),
        repositories: narrow_grant(
            "repositories",
            parent.repositories.as_ref(),
            child.repositories.as_ref(),
            &mut out,
        ),
        repository_source: inherited(
            "repository-source",
            &parent.repository_source,
            &child.repository_source,
            &mut out,
        ),
        workspace_path: inherited(
            "workspace-path",
            &parent.workspace_path,
            &child.workspace_path,
            &mut out,
        ),
        sandbox_profile: inherited(
            "sandbox-profile",
            &parent.sandbox_profile,
            &child.sandbox_profile,
            &mut out,
        ),
        sandbox: inherited("sandbox", &parent.sandbox, &child.sandbox, &mut out),
        sudo: inherited("sudo", &parent.sudo, &child.sudo, &mut out),
        secret_shielding: inherited(
            "secret-shielding",
            &parent.secret_shielding,
            &child.secret_shielding,
            &mut out,
        ),
        starting_point: child.starting_point.clone().or_else(|| parent.starting_point.clone()),
        working_copy_mode: child
            .working_copy_mode
            .clone()
            .or_else(|| parent.working_copy_mode.clone()),
        agent: if child.agents.is_some() {
            child.agent.clone()
        } else {
            child.agent.clone().or_else(|| parent.agent.clone())
        },
        model: if child.agents.is_some() {
            child.model.clone()
        } else {
            child.model.clone().or_else(|| parent.model.clone())
        },
        agents: if child.agent.is_some() {
            child.agents.clone()
        } else {
            child.agents.clone().or_else(|| parent.agents.clone())
        },
        task_executor: child.task_executor.clone().or_else(|| parent.task_executor.clone()),
        extensions: child.extensions.clone().or_else(|| parent.extensions.clone()),
        auto_answer: child.auto_answer.clone().or_else(|| parent.auto_answer.clone()),
        workspace_template: inherited(
            "workspace-template",
            &parent.workspace_template,
            &child.workspace_template,
            &mut out,
        ),
        capabilities: narrow_grant(
            "capabilities",
            parent.capabilities.as_ref(),
            child.capabilities.as_ref(),
            &mut out,
        ),
        credential_refs: narrow_grant(
            "credential-refs",
            parent.credential_refs.as_ref(),
            child.credential_refs.as_ref(),
            &mut out,
        ),
        data_sources: narrow_closed_grant(
            "data-sources",
            parent.data_sources.as_ref(),
            child.data_sources.as_ref(),
            &mut out,
        ),
        tools: narrow_tools(parent.tools.as_ref(), child.tools.as_ref(), &mut out),
        network,
        allow_lower_tier_sandbox: narrow_flag(
            "allow-lower-tier-sandbox",
            parent.allow_lower_tier_sandbox,
            child.allow_lower_tier_sandbox,
            &mut out,
        ),
        allow_wildcard_egress: narrow_flag(
            "allow-wildcard-egress",
            parent.allow_wildcard_egress,
            child.allow_wildcard_egress,
            &mut out,
        ),
        runtime: inherited("runtime", &parent.runtime, &child.runtime, &mut out),
        executor: narrow_executor(parent.executor.as_ref(), child.executor.as_ref(), &mut out),
        budget: narrow_budget(parent.budget, child.budget, usage, &mut out),
        max_runtime: narrow_runtime(
            parent.max_runtime.as_ref(),
            child.max_runtime.as_ref(),
            usage,
            &mut out,
        ),
        delivery: child.delivery.clone().or_else(|| parent.delivery.clone()),
        sub_sessions: inherited(
            "sub-sessions",
            &parent.sub_sessions,
            &child.sub_sessions,
            &mut out,
        ),
    };
    if out.is_empty() {
        Ok(narrowed)
    } else {
        Err(out)
    }
}

/// The JSON form of a requirement list, for comparisons in tests and
/// diagnostics.
pub fn requirement_set(executor: Option<&ProfileExecutor>) -> BTreeSet<String> {
    executor
        .and_then(|e| e.requires.as_ref())
        .into_iter()
        .flatten()
        .map(Value::to_string)
        .collect()
}
