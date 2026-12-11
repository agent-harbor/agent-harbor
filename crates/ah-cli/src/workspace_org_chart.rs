// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah workspace org-chart`: the terminal rendering of the workspace Org-Chart &
//! Heartbeat projection (`specs/Workspace-Templates.md` §"WebUI Org-Chart and
//! Heartbeat View"; reference: `specs/CLI/workspace.md#ah-workspace-org-chart`).
//!
//! The chart is the `WorkspaceOrgChartResponse` the server answers at
//! `GET /api/v1/workspaces/{id}/org-chart`. Offline it is built by the same pure
//! function the server runs ([`ah_org_context::org_chart::project_org_chart`])
//! over the workspace's merged configuration, so a newly initialized workspace
//! renders its roles, escalation chains, declared schedule cadences and
//! circuit-breaker ceilings without a server, once its configuration resolves
//! (a template with a spend ceiling needs a person bound to an account on its
//! `spend.approve` chain first); the live columns (last/next run,
//! session status, spend) are present only when the chart came from a server
//! that read them, and the output says which it was.

use std::fmt::Write as _;

use ah_extensions::builtin::InstalledWithBuiltins;
use ah_org_context::org_chart::{OrgChartLive, project_org_chart, workspace_template_name};
use ah_rest_api_contract::org::{
    BreakerWindowStatus, CircuitBreakerStateNode, EscalationChainSource, HeartbeatKind,
    HeartbeatRunStatus, OracleKind, OracleSessionStatus, OrgAutonomyMode, OrgRoleNode,
    SpendEnvelopeNode, WorkspaceOrgChartResponse,
};
use anyhow::Context as _;

/// A projection together with what the reader should be told about how it was
/// built (printed after the chart; never part of the JSON document).
#[derive(Debug)]
pub struct LocalChart {
    /// The projection.
    pub chart: WorkspaceOrgChartResponse,
    /// Degradations, one line each (a template that is not installed, ...).
    pub notes: Vec<String>,
}

/// Project the workspace whose merged configuration is `config`, offline.
///
/// The applied template's manifest (title and each role's department tag) is
/// looked up in `store`; a template that is recorded but not installed here
/// degrades the chart (no department tags) and is reported in
/// [`LocalChart::notes`] rather than failing it, while a manifest that cannot
/// be read is an error.
pub fn project_local(
    workspace_id: Option<&str>,
    config: &serde_json::Value,
    store: &InstalledWithBuiltins,
) -> anyhow::Result<LocalChart> {
    let mut notes = Vec::new();
    let template = match workspace_template_name(config) {
        None => None,
        Some(name) => match store.layered().manifest(name) {
            Ok(Some(manifest)) => {
                let info = manifest.org_chart_template_info();
                if info.is_none() {
                    notes.push(format!(
                        "'{name}' is not a workspace template; role departments are unavailable"
                    ));
                }
                info
            }
            Ok(None) => {
                notes.push(format!(
                    "template '{name}' is not installed here; role departments and the \
                     template title are unavailable"
                ));
                None
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("reading the manifest of template '{name}'"));
            }
        },
    };
    let chart = project_org_chart(
        workspace_id,
        config,
        template.as_ref(),
        &OrgChartLive::default(),
    )
    .context("projecting the workspace's org-chart")?;
    Ok(LocalChart { chart, notes })
}

fn usd(amount: f64) -> String {
    if amount.fract() == 0.0 {
        format!("${amount:.0}")
    } else {
        format!("${amount:.2}")
    }
}

fn envelope(envelope: &SpendEnvelopeNode) -> String {
    match envelope.monthly_usd {
        _ if envelope.unlimited => "unlimited".to_string(),
        Some(cap) => format!("{}/month", usd(cap)),
        None => "unlimited".to_string(),
    }
}

fn grants(role: &OrgRoleNode) -> String {
    if role.grants_all {
        "* (every category)".to_string()
    } else if role.grants.is_empty() {
        "none".to_string()
    } else {
        role.grants.join(", ")
    }
}

/// A left-aligned table: `header` and `rows`, columns padded to the widest
/// cell, two spaces between columns, no trailing spaces.
fn table(indent: &str, header: &[&str], rows: &[Vec<String>]) -> String {
    let columns = header.len();
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (index, cell) in row.iter().enumerate().take(columns) {
            widths[index] = widths[index].max(cell.chars().count());
        }
    }
    let mut out = String::new();
    let mut line = |cells: Vec<&str>| {
        let mut text = String::from(indent);
        for (index, cell) in cells.iter().enumerate() {
            if index > 0 {
                text.push_str("  ");
            }
            let _ = write!(text, "{cell:<width$}", width = widths[index]);
        }
        let _ = writeln!(out, "{}", text.trim_end());
    };
    line(header.to_vec());
    for row in rows {
        line(row.iter().map(String::as_str).collect());
    }
    out
}

fn run_status(status: HeartbeatRunStatus) -> &'static str {
    match status {
        HeartbeatRunStatus::Succeeded => "succeeded",
        HeartbeatRunStatus::Running => "running",
        HeartbeatRunStatus::Failed => "failed",
        HeartbeatRunStatus::Misfired => "misfired",
        HeartbeatRunStatus::Skipped => "skipped",
        HeartbeatRunStatus::Cancelled => "cancelled",
    }
}

fn session_status(status: OracleSessionStatus) -> &'static str {
    match status {
        OracleSessionStatus::Active => "active",
        OracleSessionStatus::Idle => "idle",
        OracleSessionStatus::Compacting => "compacting",
        OracleSessionStatus::Hibernated => "hibernated",
    }
}

fn breaker_window(name: &str, window: &BreakerWindowStatus) -> String {
    let ceiling = match window.ceiling_usd {
        Some(ceiling) => usd(ceiling),
        None => return format!("  {name}: no ceiling\n"),
    };
    match window.spent_usd {
        Some(spent) => format!(
            "  {name}: {} of {ceiling} used ({:.0}%), {} remaining{}\n",
            usd(spent),
            window.used_percent.unwrap_or(0.0),
            usd(window.remaining_usd.unwrap_or(0.0)),
            if window.exhausted == Some(true) {
                " - ceiling reached"
            } else {
                ""
            }
        ),
        None => format!("  {name}: ceiling {ceiling}, spend not read\n"),
    }
}

/// The roles grouped by department in the order each department first appears,
/// roles without a department last.
fn roles_by_department(
    chart: &WorkspaceOrgChartResponse,
) -> Vec<(Option<&str>, Vec<&OrgRoleNode>)> {
    let mut groups: Vec<(Option<&str>, Vec<&OrgRoleNode>)> = Vec::new();
    for role in &chart.roles {
        let department = role.department.as_deref();
        match groups.iter_mut().find(|(d, _)| *d == department) {
            Some((_, roles)) => roles.push(role),
            None => groups.push((department, vec![role])),
        }
    }
    // `None` sorts after every named department; the sort is stable.
    groups.sort_by_key(|(department, _)| department.is_none());
    groups
}

/// Render the chart as text: the role/person tree grouped by department, the
/// escalation chains, the persistent agents, the heartbeat table and the
/// circuit-breaker, followed by `notes`.
pub fn render_text(chart: &WorkspaceOrgChartResponse, notes: &[String]) -> String {
    let mut out = String::new();
    let title = chart
        .template_title
        .as_deref()
        .or(chart.template_name.as_deref())
        .unwrap_or("workspace without a template");
    let _ = writeln!(out, "Org chart: {title}");
    if let Some(name) = &chart.org_name {
        let _ = writeln!(out, "  Organization: {name}");
    }
    if let Some(id) = &chart.workspace_id {
        let _ = writeln!(out, "  Workspace: {id}");
    }
    let _ = writeln!(
        out,
        "  Autonomy: {}; questions: {}",
        match chart.autonomy_mode {
            OrgAutonomyMode::DepartmentOwner => "department-owner",
            OrgAutonomyMode::ZeroHuman => "zero-human",
        },
        chart.question_automation.as_str()
    );
    let sources = &chart.live_sources;
    let consulted: Vec<&str> = [
        (sources.scheduled_tasks, "scheduled tasks"),
        (sources.oracle_sessions, "agent sessions"),
        (sources.spend_ledger, "spend ledger"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    let _ = writeln!(
        out,
        "  Live data: {}",
        if consulted.is_empty() {
            "none (the workspace's configuration only)".to_string()
        } else {
            consulted.join(", ")
        }
    );

    let _ = writeln!(out, "\nRoles and people:");
    if chart.roles.is_empty() {
        let _ = writeln!(out, "  (no roles declared)");
    }
    let groups = roles_by_department(chart);
    for (department, roles) in &groups {
        let _ = writeln!(out, "  {}", department.unwrap_or("(no department)"));
        for role in roles {
            let _ = write!(out, "    {}", role.id);
            if let Some(title) = &role.title {
                let _ = write!(out, " - {title}");
            }
            if let Some(spend) = &role.spend_envelope {
                let _ = write!(out, " [spend {}]", envelope(spend));
            }
            let _ = writeln!(out);
            let _ = writeln!(out, "      grants: {}", grants(role));
            for person in chart.people.iter().filter(|p| p.roles.contains(&role.id)) {
                let _ = write!(out, "      * {}", person.id);
                if let Some(name) = &person.name {
                    let _ = write!(out, " ({name})");
                }
                if !person.channels.is_empty() {
                    let _ = write!(out, " via {}", person.channels.join(", "));
                }
                let _ = writeln!(out);
            }
        }
    }
    let unassigned: Vec<_> = chart
        .people
        .iter()
        .filter(|p| !p.roles.iter().any(|r| chart.roles.iter().any(|role| &role.id == r)))
        .collect();
    if !unassigned.is_empty() {
        let _ = writeln!(out, "  (people without a declared role)");
        for person in unassigned {
            let _ = writeln!(out, "      * {}", person.id);
        }
    }

    let _ = writeln!(out, "\nEscalation chains:");
    if chart.escalation_chains.is_empty() {
        let _ = writeln!(out, "  (no [org.escalation] declared)");
    }
    for chain in &chart.escalation_chains {
        let arrow = chain.roles.join(" -> ");
        let people = if chain.people.is_empty() {
            String::new()
        } else {
            format!("   people: {}", chain.people.join(" -> "))
        };
        let origin = match (chain.category.as_str(), chain.source) {
            ("default", _) => "",
            (_, EscalationChainSource::Default) => " (default)",
            (_, EscalationChainSource::Category) => "",
        };
        let _ = writeln!(
            out,
            "  {}{origin}: {}{people}",
            chain.category,
            if arrow.is_empty() { "(none)" } else { &arrow }
        );
    }

    let _ = writeln!(out, "\nPersistent agents:");
    if chart.oracles.is_empty() {
        let _ = writeln!(out, "  (none declared)");
    }
    for agent in &chart.oracles {
        let kind = match agent.kind {
            OracleKind::Oracle => "oracle",
            OracleKind::Manager => "manager",
        };
        let state = match &agent.live {
            Some(live) => session_status(live.status).to_string(),
            None => "status unknown".to_string(),
        };
        let _ = writeln!(
            out,
            "  {} ({kind}{}) - {state}; declared by {}",
            agent.name,
            if agent.consensus_voter {
                ", consensus voter"
            } else {
                ""
            },
            agent.declared_by.join(", ")
        );
    }

    let _ = writeln!(out, "\nHeartbeats:");
    if chart.heartbeats.is_empty() {
        let _ = writeln!(out, "  (none declared)");
    } else {
        let rows: Vec<Vec<String>> = chart
            .heartbeats
            .iter()
            .map(|h| {
                let cadence = match h.kind {
                    HeartbeatKind::Schedule => h.cron.clone().unwrap_or_default(),
                    HeartbeatKind::Trigger => format!(
                        "{} {}",
                        h.source.as_deref().unwrap_or("?"),
                        h.mode.as_deref().unwrap_or("")
                    )
                    .trim_end()
                    .to_string(),
                };
                let live = h.live.as_ref();
                vec![
                    format!("{}{}", h.id, if h.enabled { "" } else { " (disabled)" }),
                    cadence,
                    h.target.clone().unwrap_or_else(|| "-".into()),
                    h.owner_role.clone().unwrap_or_else(|| "-".into()),
                    h.department.clone().unwrap_or_else(|| "-".into()),
                    live.and_then(|l| l.last_run_status)
                        .map(|s| run_status(s).to_string())
                        .unwrap_or_else(|| "-".into()),
                    live.and_then(|l| l.last_run_at.clone()).unwrap_or_else(|| "-".into()),
                    match live {
                        Some(l) if l.paused => "paused".to_string(),
                        Some(l) => l.next_run_at.clone().unwrap_or_else(|| "-".into()),
                        None => "-".into(),
                    },
                ]
            })
            .collect();
        out.push_str(&table(
            "  ",
            &[
                "ID",
                "CADENCE",
                "TARGET",
                "OWNER",
                "DEPARTMENT",
                "LAST",
                "LAST RUN",
                "NEXT RUN",
            ],
            &rows,
        ));
    }

    let breaker = &chart.circuit_breaker;
    let _ = writeln!(out, "\nCircuit breaker:");
    let _ = writeln!(
        out,
        "  state: {}",
        match breaker.state {
            CircuitBreakerStateNode::Unlimited => "unlimited (no ceiling configured)",
            CircuitBreakerStateNode::Armed => "armed",
            CircuitBreakerStateNode::Tripped => "TRIPPED - autonomous spend is blocked",
            CircuitBreakerStateNode::Unobserved =>
                "unobserved (ceilings configured; no spend reading, so tripped or not is unknown)",
        }
    );
    out.push_str(&breaker_window("daily", &breaker.daily));
    out.push_str(&breaker_window("monthly", &breaker.monthly));
    if breaker.invalid_observation {
        let _ = writeln!(
            out,
            "  the spend reading was invalid; the breaker failed closed"
        );
    }
    if let Some(role) = &breaker.escalation_target_role {
        let _ = writeln!(
            out,
            "  pages: {role}{}",
            if breaker.escalation_people.is_empty() {
                String::new()
            } else {
                format!(" ({})", breaker.escalation_people.join(", "))
            }
        );
    }
    let _ = writeln!(
        out,
        "  independent reviewer vendors required: {}",
        breaker.min_consensus_vendors
    );

    for note in notes {
        let _ = writeln!(out, "\nNote: {note}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_chart() -> WorkspaceOrgChartResponse {
        project_org_chart(None, &serde_json::json!({}), None, &OrgChartLive::default())
            .expect("an empty configuration projects")
    }

    #[test]
    fn an_empty_workspace_renders_every_section_with_a_placeholder() {
        let text = render_text(&empty_chart(), &[]);
        for expected in [
            "Org chart: workspace without a template",
            "Live data: none (the workspace's configuration only)",
            "(no roles declared)",
            "(no [org.escalation] declared)",
            "Persistent agents:\n  (none declared)",
            "Heartbeats:\n  (none declared)",
            "state: unlimited (no ceiling configured)",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
    }

    #[test]
    fn the_table_pads_columns_and_leaves_no_trailing_spaces() {
        let text = table(
            "> ",
            &["A", "BB"],
            &[
                vec!["long cell".into(), "x".into()],
                vec!["y".into(), String::new()],
            ],
        );
        assert_eq!(text, "> A          BB\n> long cell  x\n> y\n");
    }

    #[test]
    fn unobserved_and_tripped_breakers_never_read_as_safe() {
        let mut chart = empty_chart();
        chart.circuit_breaker.state = CircuitBreakerStateNode::Unobserved;
        chart.circuit_breaker.daily.ceiling_usd = Some(100.0);
        let text = render_text(&chart, &[]);
        assert!(text.contains("unobserved"), "{text}");
        assert!(
            text.contains("daily: ceiling $100, spend not read"),
            "{text}"
        );
        chart.circuit_breaker.state = CircuitBreakerStateNode::Tripped;
        chart.circuit_breaker.daily.spent_usd = Some(120.0);
        chart.circuit_breaker.daily.remaining_usd = Some(0.0);
        chart.circuit_breaker.daily.used_percent = Some(120.0);
        chart.circuit_breaker.daily.exhausted = Some(true);
        let text = render_text(&chart, &[]);
        assert!(text.contains("TRIPPED"), "{text}");
        assert!(
            text.contains("$120 of $100 used (120%), $0 remaining - ceiling reached"),
            "{text}"
        );
    }
}
