// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cells of the native resume history matrix
//! (`tests/resume_from_ahr_matrix.rs`), taken from the recovery capability
//! registry: every agent Agent Harbor can write a session for and then resume
//! natively (`ah_recovery_capability::Registry::seeded_resume_software`).
//!
//! `build.rs` includes this file with `#[path]` and generates one
//! `<tool>_resume_matrix.rs` per cell, so the matrix's agent set is the
//! registry's and no hand list can drift from it. What is kept here is only
//! how the harness finds installed versions of an agent (its
//! `AH_INSTALLED_*_VERSIONS` variable and install-directory slug), which the
//! registry does not model.

use ah_domain_types::AgentSoftware;

/// One matrix cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeCell {
    /// The agent.
    pub software: AgentSoftware,
    /// The identifier in the generated file and function names
    /// (`claude_code` → `claude_code_resume_matrix.rs`,
    /// `run_resume_from_ahr_claude_code_for_install`).
    pub tool_ident: &'static str,
    /// The variable listing its installed versions.
    pub env_var: &'static str,
    /// The slug its install directories are named with.
    pub install_slug: &'static str,
}

/// How the harness discovers installed versions of `software`, or `None`
/// when it has no install discovery for it.
pub fn install_discovery(
    software: AgentSoftware,
) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match software {
        AgentSoftware::Claude => (
            "claude_code",
            "AH_INSTALLED_CLAUDE_CODE_VERSIONS",
            "claude-code",
        ),
        AgentSoftware::Codex => ("codex", "AH_INSTALLED_CODEX_VERSIONS", "codex"),
        AgentSoftware::Opencode => ("opencode", "AH_INSTALLED_OPENCODE_VERSIONS", "opencode"),
        AgentSoftware::Goose => ("goose", "AH_INSTALLED_GOOSE_VERSIONS", "goose"),
        AgentSoftware::Gemini => ("gemini", "AH_INSTALLED_GEMINI_VERSIONS", "gemini"),
        AgentSoftware::Qwen => ("qwen", "AH_INSTALLED_QWEN_VERSIONS", "qwen"),
        AgentSoftware::Copilot => ("copilot", "AH_INSTALLED_COPILOT_VERSIONS", "copilot"),
        AgentSoftware::Amp => ("amp", "AH_INSTALLED_AMP_VERSIONS", "amp"),
        AgentSoftware::CursorCli => ("cursor", "AH_INSTALLED_CURSOR_VERSIONS", "cursor"),
        AgentSoftware::Grok => ("grok", "AH_INSTALLED_GROK_VERSIONS", "grok"),
        _ => return None,
    })
}

/// The matrix cells, in `AgentSoftware::all()` order.
///
/// # Errors
///
/// A registry resume target the harness has no install discovery for: the
/// matrix must not silently lose a cell.
pub fn resume_cells() -> Result<Vec<ResumeCell>, String> {
    ah_recovery_capability::registry()
        .seeded_resume_software()
        .into_iter()
        .map(|software| {
            let (tool_ident, env_var, install_slug) =
                install_discovery(software).ok_or_else(|| {
                    format!(
                        "the registry resumes {software:?} natively, but the resume matrix has no \
                     install discovery for it; add it to install_discovery"
                    )
                })?;
            Ok(ResumeCell {
                software,
                tool_ident,
                env_var,
                install_slug,
            })
        })
        .collect()
}
