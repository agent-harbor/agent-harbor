// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cost popup's content (`specs/Session-Viewer-Status-Bar.md` § Cost
//! popup, SVSB-AREQ6, SVSB-AREQ10), built from a view's usage source
//! ([`SessionUsage`]): the two figures, the shown one first, each with its
//! basis; the breakdown by model, role, token kind and account; the lineage
//! total and the agent's own total when known; the spending rate in both
//! figures with its 1-minute history; and the **Show real cost** checkbox.
//!
//! One view model serves every view that opens the popup (the switchable
//! session over the native or the Activity view, and the standalone `.ahr`
//! replay viewer), so they never disagree.

use ah_llm_cost::session_cost::{CostChoice, CostPair, RealCostBasis, SessionCost};

use crate::view_model::context_breakdown::{BreakdownRow, SessionUsage, format_usd};

/// How a role is named in the breakdown (§ Cost popup: "main conversation,
/// subagents, compaction, auxiliary calls").
fn role_label(role: &str) -> &'static str {
    match role {
        "main" => "Main conversation",
        "subagent" => "Subagents",
        "compaction" => "Compaction",
        _ => "Auxiliary calls",
    }
}

/// The name of a figure.
pub fn figure_name(choice: CostChoice) -> &'static str {
    match choice {
        CostChoice::Real => "Real cost",
        CostChoice::ApiEquivalent => "API-equivalent cost",
    }
}

/// A figure written as the row writes it: `~$1.20` when approximate.
fn figure_text(pair: &CostPair, choice: CostChoice) -> String {
    let figure = pair.figure(choice);
    format!(
        "{}{}",
        if figure.approximate { "~" } else { "" },
        format_usd(figure.usd)
    )
}

/// The popup's content at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct CostPopupViewModel {
    /// The rows above the sparkline.
    pub rows: Vec<BreakdownRow>,
    /// The session's rate over its life in the shown figure, one value per
    /// minute, USD per hour, oldest first.
    pub history: Vec<f64>,
    /// The rows below the sparkline.
    pub rows_after_history: Vec<BreakdownRow>,
    /// Whether **Show real cost** is checked.
    pub show_real: bool,
}

impl CostPopupViewModel {
    /// The popup of `usage` now.
    pub fn from_usage(usage: &SessionUsage) -> Self {
        let cost = usage.cost();
        let shown = usage.cost_view().choice;
        let now = usage.now_ms();
        let mut rows = Vec::new();

        // The two figures, the shown one first, each with its basis.
        for choice in [shown, shown.other()] {
            rows.push(BreakdownRow::figure(
                figure_name(choice),
                figure_text(cost.totals(), choice),
            ));
            rows.extend(basis_rows(cost, choice));
        }
        if let Some(lineage) = cost.lineage() {
            let total = cost.lineage_total(shown).unwrap_or(cost.total(shown));
            rows.push(BreakdownRow::figure(
                format!(
                    "Lineage ({} earlier session{})",
                    lineage.sessions,
                    if lineage.sessions == 1 { "" } else { "s" }
                ),
                format!(
                    "{}{}",
                    if total.approximate { "~" } else { "" },
                    format_usd(total.usd)
                ),
            ));
            if lineage.partial {
                rows.push(BreakdownRow::note(
                    "  partial: an earlier session's cost could not be read",
                ));
            }
        }
        // The agent's own total: a cross-check, never the figure
        // (`specs/LLM-Request-Capture.md` § What can be trusted).
        if let Some(agent) = usage.cost_view().agent_reported_usd {
            rows.push(BreakdownRow::figure("Agent's own total", format_usd(agent)));
            rows.push(BreakdownRow::note(
                "  cross-check only; the agent restarts it on /clear",
            ));
        }

        // The spending rate in both figures.
        let window = usage.cost_view().rate_window_minutes.clamp(
            ah_llm_cost::session_cost::MIN_RATE_WINDOW_MINUTES,
            ah_llm_cost::session_cost::MAX_RATE_WINDOW_MINUTES,
        );
        rows.push(BreakdownRow::heading(format!(
            "Spending rate (last {window} min)"
        )));
        for choice in [shown, shown.other()] {
            let approximate = choice == CostChoice::Real && cost.total(choice).approximate;
            rows.push(BreakdownRow::figure(
                figure_name(choice),
                format!(
                    "{}{}/h",
                    if approximate { "~" } else { "" },
                    format_usd(usage.rate_per_hour(choice))
                ),
            ));
        }
        let history = cost.rate_history(shown, now, usage.session_start_ms());

        // The breakdowns, in the shown figure.
        let mut after = Vec::new();
        after.push(BreakdownRow::heading("By model"));
        group_rows(
            &mut after,
            cost.by_model().iter().map(|(k, v)| (k.clone(), v)),
            shown,
        );
        after.push(BreakdownRow::heading("By role"));
        group_rows(
            &mut after,
            cost.by_role().iter().map(|(k, v)| (role_label(k).to_string(), v)),
            shown,
        );
        after.push(BreakdownRow::heading("By token kind (API-equivalent)"));
        let kinds = cost.by_kind();
        for (label, usd) in [
            ("Uncached input", kinds.uncached_input),
            ("Cache reads", kinds.cache_read),
            ("5-minute cache writes", kinds.cache_write_5m),
            ("1-hour cache writes", kinds.cache_write_1h),
            ("Cache writes", kinds.cache_write_default),
            ("Output", kinds.output),
            ("Web searches", kinds.web_search),
            ("Reported by the provider", cost.provider_reported()),
        ] {
            // The provider's single-lifetime writes, the searches and the
            // provider's own dollars appear only when there are any.
            let always = matches!(
                label,
                "Uncached input"
                    | "Cache reads"
                    | "5-minute cache writes"
                    | "1-hour cache writes"
                    | "Output"
            );
            if always || usd > 0.0 {
                after.push(BreakdownRow::figure(label, format_usd(usd)));
            }
        }
        after.push(BreakdownRow::heading("By account"));
        group_rows(
            &mut after,
            cost.by_account().iter().map(|(k, v)| (k.clone(), v)),
            shown,
        );
        if cost.unpriced() > 0 {
            after.push(BreakdownRow::note(format!(
                "{} request{} not priced (model not in the price table)",
                cost.unpriced(),
                if cost.unpriced() == 1 { "" } else { "s" }
            )));
        }
        if cost.partial() {
            after.push(BreakdownRow::note("Partial: some requests may be missing"));
        }
        if cost.estimated() {
            after.push(BreakdownRow::note("Estimated: a response stream was cut"));
        }
        Self {
            rows,
            history,
            rows_after_history: after,
            show_real: shown == CostChoice::Real,
        }
    }
}

/// The basis of a figure (§ Cost popup: "each with its basis").
fn basis_rows(cost: &SessionCost, choice: CostChoice) -> Vec<BreakdownRow> {
    match choice {
        CostChoice::ApiEquivalent => vec![BreakdownRow::note(format!(
            "  list prices, table {}",
            crate::view_model::context_breakdown::price_table().version
        ))],
        CostChoice::Real => {
            let mut rows: Vec<BreakdownRow> = cost
                .by_basis()
                .iter()
                .map(|(basis, count)| {
                    BreakdownRow::note(format!(
                        "  {} ({count} request{})",
                        basis.label(),
                        if *count == 1 { "" } else { "s" }
                    ))
                })
                .collect();
            if cost.by_basis().keys().any(|basis| *basis != RealCostBasis::ApiKey) {
                rows.push(BreakdownRow::note(
                    "  ~: API-equivalent where no real cost is known",
                ));
            }
            rows
        }
    }
}

fn group_rows<'a>(
    rows: &mut Vec<BreakdownRow>,
    groups: impl Iterator<Item = (String, &'a CostPair)>,
    choice: CostChoice,
) {
    let mut any = false;
    for (label, pair) in groups {
        any = true;
        rows.push(BreakdownRow::figure(label, figure_text(pair, choice)));
    }
    if !any {
        rows.push(BreakdownRow::note("No requests yet"));
    }
}
