// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Requirement-to-test ownership for supervision and privileged prerequisites.

use std::collections::{HashMap, HashSet};

use orgize::ast::{List, ListItem, Paragraph};
use orgize::{Org, SyntaxKind};
use rowan::ast::AstNode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequirementOwnerStatus {
    Planned,
    Passing,
    Failing,
}

impl RequirementOwnerStatus {
    fn parse(value: &str) -> Option<Self> {
        // Match the governing milestone format and ah-cli's lint/status gate:
        // only the leading token matters; annotations may follow punctuation.
        let token = value.split_whitespace().next()?.trim_end_matches([',', ';', ':']);
        match token {
            "pending" => Some(Self::Planned),
            "passing" | "passed" | "completed" | "done" => Some(Self::Passing),
            "failing" | "failed" => Some(Self::Failing),
            _ => None,
        }
    }
}

/// One test declaration parsed from a `*** Verification` registry in the
/// authoritative milestone file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationRegistryEntry {
    pub test_name: String,
    pub status: RequirementOwnerStatus,
    pub file: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequirementOwner {
    pub test_name: &'static str,
    pub status: RequirementOwnerStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequirementTestMapping {
    pub requirement_id: &'static str,
    pub specification_path: &'static str,
    pub section: &'static str,
    pub invariant_ordinal: u8,
    pub owner: RequirementOwner,
}

macro_rules! planned {
    ($id:literal, $path:literal, $section:literal, $ordinal:literal, $test:literal) => {
        RequirementTestMapping {
            requirement_id: $id,
            specification_path: $path,
            section: $section,
            invariant_ordinal: $ordinal,
            owner: RequirementOwner {
                test_name: $test,
                status: RequirementOwnerStatus::Planned,
            },
        }
    };
}

/// Same mapping as [`planned!`] for an owner whose milestone verification entry
/// is `passing`: `validate_requirement_manifest` requires the manifest status
/// to equal the registry status, so a promoted entry is promoted here too.
macro_rules! passing {
    ($id:literal, $path:literal, $section:literal, $ordinal:literal, $test:literal) => {
        RequirementTestMapping {
            requirement_id: $id,
            specification_path: $path,
            section: $section,
            invariant_ordinal: $ordinal,
            owner: RequirementOwner {
                test_name: $test,
                status: RequirementOwnerStatus::Passing,
            },
        }
    };
}

pub const REQUIREMENT_TEST_MANIFEST: &[RequirementTestMapping] = &[
    passing!(
        "ASS-14.1",
        "specs/Agent-Session-Supervision.md",
        "14",
        1,
        "test_session_supervision_start_intent_precedes_spawn"
    ),
    planned!(
        "ASS-14.2",
        "specs/Agent-Session-Supervision.md",
        "14",
        2,
        "test_session_supervision_completion_requires_proof"
    ),
    planned!(
        "ASS-14.3",
        "specs/Agent-Session-Supervision.md",
        "14",
        3,
        "test_session_supervision_decision_table_exhaustive"
    ),
    planned!(
        "ASS-14.4",
        "specs/Agent-Session-Supervision.md",
        "14",
        4,
        "test_session_supervision_stale_epoch_outputs_rejected"
    ),
    passing!(
        "ASS-14.5",
        "specs/Agent-Session-Supervision.md",
        "14",
        5,
        "test_session_supervision_native_resume_history_matrix"
    ),
    planned!(
        "ASS-14.6",
        "specs/Agent-Session-Supervision.md",
        "14",
        6,
        "test_session_supervision_recovery_request_history_and_message_matrix"
    ),
    planned!(
        "ASS-14.7",
        "specs/Agent-Session-Supervision.md",
        "14",
        7,
        "test_session_supervision_real_agent_process_loss_matrix"
    ),
    planned!(
        "ASS-14.8",
        "specs/Agent-Session-Supervision.md",
        "14",
        8,
        "test_session_supervision_linux_service_boot_recovers"
    ),
    planned!(
        "ASS-14.9",
        "specs/Agent-Session-Supervision.md",
        "14",
        9,
        "test_session_supervision_blocked_notification_deduplicated"
    ),
    planned!(
        "ASS-14.10",
        "specs/Agent-Session-Supervision.md",
        "14",
        10,
        "test_session_supervision_prerequisite_local_vm_devcontainer_order"
    ),
    passing!(
        "ASS-14.11",
        "specs/Agent-Session-Supervision.md",
        "14",
        11,
        "test_session_supervision_runtime_payload_pinned_while_dormant"
    ),
    planned!(
        "ASS-14.12",
        "specs/Agent-Session-Supervision.md",
        "14",
        12,
        "test_session_supervision_continuation_crash_boundary_campaign"
    ),
    passing!(
        "ASS-14.13",
        "specs/Agent-Session-Supervision.md",
        "14",
        13,
        "test_session_supervision_continuation_obligation_matrix"
    ),
    planned!(
        "ASS-14.14",
        "specs/Agent-Session-Supervision.md",
        "14",
        14,
        "test_session_supervision_product_event_contract"
    ),
    planned!(
        "PSP-8.1",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        1,
        "test_session_supervision_prerequisite_unprivileged_reconciliation_matrix"
    ),
    planned!(
        "PSP-8.2",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        2,
        "test_session_supervision_prerequisite_human_bless_only"
    ),
    planned!(
        "PSP-8.3",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        3,
        "test_session_supervision_prerequisite_config_approval_digest"
    ),
    planned!(
        "PSP-8.4",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        4,
        "test_session_supervision_prerequisite_supervisor_crash_campaign"
    ),
    planned!(
        "PSP-8.5",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        5,
        "test_session_supervision_prerequisite_concurrent_sessions_run_once"
    ),
    planned!(
        "PSP-8.6",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        6,
        "test_session_supervision_prerequisite_hot_upgrade_adopts_state"
    ),
    planned!(
        "PSP-8.7",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        7,
        "test_session_supervision_prerequisite_privileged_drop_contract"
    ),
    planned!(
        "PSP-8.8",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        8,
        "test_session_supervision_prerequisite_failure_preserves_obligations"
    ),
    planned!(
        "PSP-8.9",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        9,
        "test_session_supervision_prerequisite_guest_profile_scope"
    ),
    planned!(
        "PSP-8.10",
        "specs/Privileged-Session-Prerequisites.md",
        "8",
        10,
        "test_session_supervision_windows_user_daemon_boot_recovers"
    ),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequirementValidationError {
    MissingRequirement(String),
    StaleRequirement(String),
    DuplicateRequirement(String),
    DuplicateOwner(String),
    InvalidOwner(String),
    MalformedVerificationEntry(String),
    AmbiguousVerificationRegistry(String),
    MalformedVerificationStatus {
        test_name: String,
        status: String,
    },
    MissingRegisteredOwner(String),
    DuplicateRegisteredOwner(String),
    FailingRegisteredOwner(String),
    OwnerStatusMismatch {
        test_name: String,
        manifest: RequirementOwnerStatus,
        registry: RequirementOwnerStatus,
    },
}

/// Extract the authoritative verification registry of an inline milestone file.
/// Org AST scope is `* Milestones` -> direct milestone heading -> direct
/// `*** Verification` -> immediate list items. Explanatory headings, examples,
/// source blocks, and nested lists cannot supply requirement evidence.
///
/// This is not a wiki/index resolver: callers must resolve a split plan before
/// asking for its inline registry. Missing authoritative owners fail validation.
pub fn parse_milestone_verification_registry(
    document: &str,
) -> Result<Vec<VerificationRegistryEntry>, RequirementValidationError> {
    let mut entries = Vec::new();
    let org = Org::parse(document);
    // Use the same heading vocabulary as the canonical milestone linter
    // (`milestone.recommended` in `ah-lib/specs/milestones-file.schema.toml`;
    // Milestones-Files.md "Milestone ID Format"): `M0`, `IP-M1`, `DEL-9`.
    let milestone_title = regex::Regex::new(
        r"^(([A-Z][A-Z0-9]*-)*[A-Z][A-Za-z0-9_.]*\d|([A-Z][A-Z0-9]*-)+\d)[A-Za-z0-9_.]*:\s*.+$",
    )
    .expect("constant milestone heading expression");
    let execution_sections: Vec<_> = org
        .document()
        .headlines()
        .filter(|headline| headline.level() == 1 && headline.title_raw().trim() == "Milestones")
        .collect();
    if execution_sections.len() > 1 {
        return Err(RequirementValidationError::AmbiguousVerificationRegistry(
            "multiple authoritative Milestones sections".to_string(),
        ));
    }
    for execution in execution_sections {
        for milestone in execution.headlines().filter(|headline| {
            headline.level() == 2 && milestone_title.is_match(headline.title_raw().trim())
        }) {
            let verification_sections: Vec<_> = milestone
                .headlines()
                .filter(|headline| {
                    headline.level() == 3 && headline.title_raw().trim() == "Verification"
                })
                .collect();
            if verification_sections.len() > 1 {
                return Err(RequirementValidationError::AmbiguousVerificationRegistry(
                    format!(
                        "multiple Verification sections in {}",
                        milestone.title_raw()
                    ),
                ));
            }
            for verification in verification_sections {
                if let Some(section) = verification.section() {
                    for list in section.syntax().children().filter_map(List::cast) {
                        for item in list.items() {
                            if let Some(entry) = parse_verification_item(&item)? {
                                entries.push(entry);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(entries)
}

fn parse_verification_item(
    item: &ListItem,
) -> Result<Option<VerificationRegistryEntry>, RequirementValidationError> {
    let mut fields = HashMap::new();
    for content in item
        .syntax()
        .children()
        .filter(|node| node.kind() == SyntaxKind::LIST_ITEM_CONTENT)
    {
        for paragraph in content.children().filter_map(Paragraph::cast) {
            for line in paragraph.raw().lines() {
                let Some((key, value)) = line.trim().split_once(':') else {
                    continue;
                };
                let key = key.trim().to_ascii_lowercase();
                if matches!(key.as_str(), "test_name" | "status" | "file")
                    && fields.insert(key.clone(), value.trim().to_string()).is_some()
                {
                    return Err(RequirementValidationError::MalformedVerificationEntry(
                        format!("duplicate verification field: {key}"),
                    ));
                }
            }
        }
    }
    let Some(test_name) = fields.remove("test_name") else {
        return Ok(None);
    };
    // This registry can contain other verification categories even though the
    // supervision manifest below currently requires Rust test_ owners only.
    if !["test_", "e2e_", "smoke_", "verify_"]
        .iter()
        .any(|prefix| test_name.starts_with(prefix))
        && !test_name.starts_with("just ")
    {
        return Err(RequirementValidationError::MalformedVerificationEntry(
            test_name,
        ));
    }
    let raw_status = fields
        .remove("status")
        .ok_or_else(|| RequirementValidationError::MalformedVerificationEntry(test_name.clone()))?;
    let status = RequirementOwnerStatus::parse(&raw_status).ok_or_else(|| {
        RequirementValidationError::MalformedVerificationStatus {
            test_name: test_name.clone(),
            status: raw_status,
        }
    })?;
    Ok(Some(VerificationRegistryEntry {
        test_name,
        status,
        file: fields.remove("file"),
    }))
}

/// Validate exact coverage against the invariant counts parsed from governing
/// specifications by the caller. This keeps the library reusable without
/// embedding repository filesystem access.
pub fn validate_requirement_manifest(
    manifest: &[RequirementTestMapping],
    expected_ids: &HashSet<String>,
    registry: &[VerificationRegistryEntry],
) -> Result<(), RequirementValidationError> {
    let mut ids = HashSet::new();
    let mut owners = HashSet::new();
    for mapping in manifest {
        if !ids.insert(mapping.requirement_id.to_string()) {
            return Err(RequirementValidationError::DuplicateRequirement(
                mapping.requirement_id.to_string(),
            ));
        }
        if !owners.insert(mapping.owner.test_name.to_string()) {
            return Err(RequirementValidationError::DuplicateOwner(
                mapping.owner.test_name.to_string(),
            ));
        }
        if !mapping.owner.test_name.starts_with("test_") {
            return Err(RequirementValidationError::InvalidOwner(
                mapping.owner.test_name.to_string(),
            ));
        }
        if !expected_ids.contains(mapping.requirement_id) {
            return Err(RequirementValidationError::StaleRequirement(
                mapping.requirement_id.to_string(),
            ));
        }
    }
    if let Some(missing) = expected_ids.iter().find(|id| !ids.contains(*id)) {
        return Err(RequirementValidationError::MissingRequirement(
            missing.clone(),
        ));
    }

    let mut registered: HashMap<&str, Vec<&VerificationRegistryEntry>> = HashMap::new();
    for entry in registry {
        registered.entry(&entry.test_name).or_default().push(entry);
    }
    for mapping in manifest {
        let owner = mapping.owner.test_name;
        let Some(matches) = registered.get(owner) else {
            return Err(RequirementValidationError::MissingRegisteredOwner(
                owner.to_string(),
            ));
        };
        if matches.len() != 1 {
            return Err(RequirementValidationError::DuplicateRegisteredOwner(
                owner.to_string(),
            ));
        }
        let registry_status = matches[0].status;
        if registry_status == RequirementOwnerStatus::Failing {
            return Err(RequirementValidationError::FailingRegisteredOwner(
                owner.to_string(),
            ));
        }
        if mapping.owner.status != registry_status {
            return Err(RequirementValidationError::OwnerStatusMismatch {
                test_name: owner.to_string(),
                manifest: mapping.owner.status,
                registry: registry_status,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Milestones-Files.md "Milestone ID Format": a `PREFIX-<digits>` heading
    /// (`DEL-9`) owns verification evidence like `M0` and `IP-M1` do; a
    /// numeric heading with no prefix (`9`) is prose and owns none.
    #[test]
    fn verification_registry_reads_prefix_numeric_milestone_headings() {
        let document = "\
* Milestones
** M0: Phase letter
*** Verification
    - test_name: test_m0
      status: passing
** IP-M1: Workflow prefix
*** Verification
    - test_name: test_ip_m1
      status: passing
** DEL-9: Prefix and digits
*** Verification
    - test_name: test_del_9
      status: passing
** CXP-EVM-6: Two prefixes
*** Verification
    - test_name: test_cxp_evm_6
      status: pending
** 9: Not a milestone
*** Verification
    - test_name: test_bare_number
      status: passing
";
        let names: Vec<String> = parse_milestone_verification_registry(document)
            .expect("valid registry")
            .into_iter()
            .map(|entry| entry.test_name)
            .collect();
        assert_eq!(
            names,
            ["test_m0", "test_ip_m1", "test_del_9", "test_cxp_evm_6"]
        );
    }
}
