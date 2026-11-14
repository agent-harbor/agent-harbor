// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cells of the native resume history matrix
//! (`tests/resume_from_ahr_matrix.rs`), taken from the recovery capability
//! registry: every agent Agent Harbor can write a session for and then resume
//! natively (`ah_recovery_capability::Registry::seeded_resume_software`).
//!
//! `build.rs` includes this file with `#[path]` and generates, from it, one
//! `<tool>_resume_matrix.rs` per cell (the per-installed-version arm) and the
//! native resume history matrix ([`native_history_matrix_source`]), so the
//! matrix's agent set is the registry's and no hand list can drift from it.
//! What is kept here besides the registry is only how the harness finds
//! installed versions of an agent (its `AH_INSTALLED_*_VERSIONS` variable and
//! install-directory slug), which the registry does not model.
//!
//! The cells also take their resume command lines from the registry: every
//! launch in the resume matrix places the words that select the conversation
//! with [`render_resume_launch`] (the recipe's direct form, with its
//! settings and environment) or [`launcher_selection_args`] (the words an
//! `ah <agent>` launcher hands the agent), and never spells a resume flag
//! itself. `crates/ah-cli/tests/session_supervision_registry_single_source.rs`
//! checks both.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_recovery_capability::{
    PathRole, PolicySetting, RenderInput, SecretRef, SecretResolver, SecretValue, StructuredLaunch,
};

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

/// The resume settings of one matrix launch, in the agent's own vocabulary.
#[derive(Debug, Clone, Default)]
pub struct ResumeSettings {
    /// The model to keep, when the launch names one.
    pub model: Option<String>,
    /// The sandbox setting the launch preserves.
    pub sandbox: Option<PolicySetting>,
    /// The approval setting the launch preserves.
    pub approval: Option<PolicySetting>,
    /// The first turn the resumed agent takes, when the recipe delivers it.
    pub prompt: Option<String>,
    /// The root of the agent's native session store, for a recipe that binds
    /// it (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`).
    pub store_root: Option<PathBuf>,
}

/// The one credential a matrix launch holds: the key of the mocked LLM
/// endpoint. It resolves every credential reference of the cell's own agent
/// (`agent-credential:<cli arg>`) and nothing else, so no real provider key
/// can reach a launch through the recipe.
pub struct MockLlmCredential {
    software: AgentSoftware,
    key: String,
}

impl MockLlmCredential {
    /// The mocked endpoint's `key` for `software`'s recipe.
    pub fn new(software: AgentSoftware, key: impl Into<String>) -> Self {
        Self {
            software,
            key: key.into(),
        }
    }
}

impl SecretResolver for MockLlmCredential {
    fn resolve(&self, reference: &SecretRef) -> Option<SecretValue> {
        (reference.id == format!("agent-credential:{}", self.software.cli_arg()))
            .then(|| SecretValue::new(reference.clone(), self.key.clone()))
    }
}

/// The registry's native resume launch of `software` for `native_id`, run in
/// `cwd`: the recipe's direct argv (its settings, the words that select the
/// conversation and the prompt) and its environment (the store root and the
/// mocked endpoint's credential), rendered by
/// `ah_recovery_capability::LaunchRecipe::render`. Only the registry's
/// seeded resume targets have one.
///
/// # Errors
///
/// The registry does not resume `software` from a session Agent Harbor
/// writes, or its recipe refuses the input (an id of the wrong format, a
/// setting it cannot preserve, a missing store root).
pub fn render_resume_launch(
    software: AgentSoftware,
    native_id: &str,
    cwd: &Path,
    settings: &ResumeSettings,
    credential: &MockLlmCredential,
) -> Result<StructuredLaunch, String> {
    let resume = ah_recovery_capability::registry()
        .seeded_resume(software)
        .map_err(|refusal| refusal.to_string())?;
    let mut paths = BTreeMap::new();
    if let Some(root) = &settings.store_root {
        paths.insert(PathRole::NativeStoreRoot, root.clone());
    }
    let input = RenderInput {
        native_id: Some(native_id.to_string()),
        cwd: cwd.to_path_buf(),
        model: settings.model.clone(),
        sandbox: settings.sandbox.clone(),
        approval: settings.approval.clone(),
        prompt: settings.prompt.clone(),
        paths,
    };
    resume
        .recipe
        .render(resume.id_format, &input, credential)
        .map_err(|error| format!("{software:?}: {error}"))
}

/// The words of `software`'s registry recipe that select the conversation
/// `native_id`, as an `ah <agent>` launcher hands them to the agent after
/// choosing its own mode (goose's `run`, opencode's `run`):
/// `ah_recovery_capability::ResumeRecipe::passthrough_args`.
///
/// # Errors
///
/// As [`render_resume_launch`].
pub fn launcher_selection_args(
    software: AgentSoftware,
    native_id: &str,
) -> Result<Vec<String>, String> {
    ah_recovery_capability::registry()
        .seeded_resume(software)
        .map_err(|refusal| refusal.to_string())?
        .passthrough_args(native_id)
        .map_err(|error| format!("{software:?}: {error}"))
}

/// The module of the native resume history matrix that `build.rs` writes to
/// `$OUT_DIR/native_resume_history_matrix.rs`: one test per cell, named by
/// the cell's `tool_ident`, that runs
/// `run_native_resume_history_cell(AgentSoftware::<variant>)` of the
/// including test (`tests/resume_from_ahr_matrix.rs`).
pub fn native_history_matrix_source(cells: &[ResumeCell]) -> String {
    let mut out = String::from(
        "// Auto-generated by build.rs from the recovery capability registry \
         (src/resume_cells.rs) — do NOT edit by hand.\n\n",
    );
    for cell in cells {
        out.push_str(&format!(
            "/// The registry's native resume cell for {software:?}.\n\
             #[tokio::test(flavor = \"multi_thread\")]\n\
             async fn {ident}() -> anyhow::Result<()> {{\n    \
                 super::run_native_resume_history_cell(ah_domain_types::AgentSoftware::{software:?}).await\n\
             }}\n\n",
            software = cell.software,
            ident = cell.tool_ident,
        ));
    }
    out
}
