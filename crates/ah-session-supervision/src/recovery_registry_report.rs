// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The developer capability report, rendered from the versioned recovery
//! capability registry (`ah_recovery_capability`,
//! `specs/Agent-Session-Supervision.md` §6).
//!
//! The registry is the single source of truth for what each agent integration
//! can recover. This module only renders it: every row is one
//! `AgentSoftware`, its cells list that software's registry entries (key,
//! revision, test disposition) and the native resume command its recipe
//! renders. [`validate_inventory_against_registry`] keeps the admission
//! inventory (`AGENT_RECOVERY_INVENTORY`) from claiming support the registry
//! does not record.

use ah_domain_types::AgentSoftware;
use ah_recovery_capability::{RecoveryCapability, TestDisposition, registry};

use crate::inventory::{AgentRecoveryInventoryEntry, CapabilityEvidence};

/// One registry entry as the report shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryCapabilityRow {
    /// The canonical software.
    pub software: AgentSoftware,
    /// `<software>/<backend>@<range>`.
    pub key: String,
    /// The revision a session obligation would store.
    pub revision_id: String,
    /// `supported by <test>`, `unproven: <reason>` or `blocked: <reason>`.
    pub disposition: String,
    /// The native resume command's template, when resume is a launch.
    pub resume: Option<String>,
}

impl RegistryCapabilityRow {
    fn of(entry: &RecoveryCapability) -> Self {
        Self {
            software: entry.key.software,
            key: entry.key.to_string(),
            revision_id: entry.revision_id(),
            disposition: disposition_text(&entry.disposition),
            resume: entry.resume_recipe().map(|recipe| recipe.template()),
        }
    }
}

fn disposition_text(disposition: &TestDisposition) -> String {
    match disposition {
        TestDisposition::Supported { evidence_test } => format!("supported by `{evidence_test}`"),
        TestDisposition::Unproven { reason } => format!("unproven: {reason}"),
        TestDisposition::Blocked { reason } => format!("blocked: {reason}"),
    }
}

/// Every registry entry, in registry order.
pub fn registry_capability_rows() -> Vec<RegistryCapabilityRow> {
    registry().entries().iter().map(RegistryCapabilityRow::of).collect()
}

/// The capability report: one table row per `AgentSoftware` (in
/// `AgentSoftware::all()` order), whose cells are rendered from that
/// software's registry entries. No hand-maintained support table
/// participates.
pub fn render_registry_capability_report_markdown() -> String {
    let rows = registry_capability_rows();
    let mut report = String::from(
        "# Agent Session Supervision Recovery Capabilities\n\n\
         Generated from `ah_recovery_capability::registry()`.\n\n\
         | Agent | Canonical key | Admission evidence | Recovery capability | Native resume |\n\
         |---|---|---|---|---|\n",
    );
    for software in AgentSoftware::all() {
        let entries: Vec<&RegistryCapabilityRow> =
            rows.iter().filter(|row| row.software == *software).collect();
        let evidence = if entries.is_empty() {
            "unclassified".to_string()
        } else {
            entries
                .iter()
                .map(|row| format!("{}: {}", row.key, row.disposition))
                .collect::<Vec<_>>()
                .join("<br>")
        };
        let capability = entries
            .iter()
            .map(|row| format!("`{}`", row.revision_id))
            .collect::<Vec<_>>()
            .join("<br>");
        let resume = entries
            .iter()
            .filter_map(|row| row.resume.as_ref().map(|resume| format!("`{resume}`")))
            .collect::<Vec<_>>()
            .join("<br>");
        report.push_str(&format!(
            "| {} | `{}` | {} | {} | {} |\n",
            software.display_name(),
            software.cli_arg(),
            table_cell(&evidence),
            if capability.is_empty() {
                "—".to_string()
            } else {
                capability
            },
            if resume.is_empty() {
                "—".to_string()
            } else {
                table_cell(&resume)
            },
        ));
    }
    report
}

/// A Markdown table cell cannot hold `|` or a line break.
fn table_cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// The admission inventory may claim support only where the registry records
/// it: an inventory entry is `Supported` exactly when one of its software's
/// registry entries is `Supported` with that evidence test.
pub fn validate_inventory_against_registry(
    entries: &[AgentRecoveryInventoryEntry],
) -> Result<(), String> {
    for entry in entries {
        let supported: Vec<String> = registry()
            .entries()
            .iter()
            .filter(|capability| capability.key.software == entry.software)
            .filter_map(|capability| match &capability.disposition {
                TestDisposition::Supported { evidence_test } => Some(evidence_test.clone()),
                _ => None,
            })
            .collect();
        match entry.evidence {
            CapabilityEvidence::Supported { evidence_test, .. }
                if !supported.iter().any(|test| test == evidence_test) =>
            {
                return Err(format!(
                    "{:?} is Supported by `{evidence_test}` in the inventory, but no registry \
                     entry records that evidence",
                    entry.software
                ));
            }
            CapabilityEvidence::Unproven if !supported.is_empty() => {
                return Err(format!(
                    "{:?} is Unproven in the inventory, but the registry records support by \
                     {supported:?}",
                    entry.software
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::AGENT_RECOVERY_INVENTORY;

    #[test]
    fn the_inventory_agrees_with_the_registry() {
        validate_inventory_against_registry(AGENT_RECOVERY_INVENTORY)
            .expect("the inventory claims nothing the registry does not record");
    }

    #[test]
    fn every_registry_entry_appears_in_the_report() {
        let report = render_registry_capability_report_markdown();
        for row in registry_capability_rows() {
            assert!(report.contains(&row.revision_id), "{}", row.key);
            if let Some(resume) = &row.resume {
                assert!(report.contains(&table_cell(resume)), "{}", row.key);
            }
        }
    }
}
