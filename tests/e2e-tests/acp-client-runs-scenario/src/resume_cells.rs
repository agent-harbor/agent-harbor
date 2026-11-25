// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cells of the native resume history matrix
//! (`tests/resume_from_ahr_matrix.rs`), taken from the recovery capability
//! registry. A cell is one of two kinds ([`CellKind`]):
//!
//! - an **AHR-import** cell: an agent Agent Harbor can write a session for
//!   and then resume natively
//!   (`ah_recovery_capability::Registry::seeded_resume_software`); the cell
//!   resumes a session the production import wrote from a recorded AHR;
//! - a **native-id** cell: an agent Agent Harbor writes no session for but
//!   whose CLI resumes its own session by its recorded native id
//!   (`ah_recovery_capability::Registry::native_id_resume_software`: Copilot,
//!   Cursor, and every other such entry); the cell resumes a session the real
//!   agent itself created, so it proves native-id resume, not AHR history.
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

/// What a cell resumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellKind {
    /// A session the production `ah session resume-ahr` import wrote from a
    /// recorded AHR (the registry's seeded resume targets).
    AhrImport,
    /// A session the real agent itself created, resumed by the native id it
    /// recorded (the registry's native-id resume targets; no AHR import).
    NativeId,
}

/// One matrix cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeCell {
    /// The agent.
    pub software: AgentSoftware,
    /// What the cell resumes.
    pub kind: CellKind,
    /// The identifier in the generated file and function names
    /// (`claude_code` → `claude_code_resume_matrix.rs`,
    /// `run_resume_from_ahr_claude_code_for_install`).
    pub tool_ident: &'static str,
    /// The variable listing its installed versions (AHR-import cells; a
    /// native-id cell runs only the dev shell's binary and has none).
    pub env_var: &'static str,
    /// The slug its install directories are named with (AHR-import cells).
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

/// The matrix cells: the AHR-import cells, then the native-id cells, each in
/// `AgentSoftware::all()` order.
///
/// # Errors
///
/// A registry seeded resume target the harness has no install discovery
/// for: the matrix must not silently lose a cell. A native-id cell needs no
/// install discovery; it is named by the agent's CLI name.
pub fn resume_cells() -> Result<Vec<ResumeCell>, String> {
    let registry = ah_recovery_capability::registry();
    let mut cells = registry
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
                kind: CellKind::AhrImport,
                tool_ident,
                env_var,
                install_slug,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    for software in registry.native_id_resume_software() {
        let (tool_ident, env_var, install_slug) =
            install_discovery(software).unwrap_or_else(|| (native_id_ident(software), "", ""));
        cells.push(ResumeCell {
            software,
            kind: CellKind::NativeId,
            tool_ident,
            env_var,
            install_slug,
        });
    }
    Ok(cells)
}

/// The test name of a native-id cell the harness has no install discovery
/// for: its CLI name as an identifier. Each name is a generated test
/// function in one module, so every native-id agent needs its own arm; the
/// fallback is reached only by an agent added without one, and
/// `native_id_cell_names_are_unique` fails before a second such agent can
/// generate a duplicate function.
fn native_id_ident(software: AgentSoftware) -> &'static str {
    match software.cli_arg() {
        "muse" => "muse",
        "agy" => "agy",
        "antigravity" => "antigravity",
        "zcode" => "zcode",
        "minimax-code" => "minimax_code",
        _ => "native_id_cell",
    }
}

/// The registry's resume of a cell's `software`: its seeded resume when Agent
/// Harbor writes the session, otherwise its native resume when it is a
/// native-id target. Anything else is refused.
fn cell_resume(
    software: AgentSoftware,
) -> Result<ah_recovery_capability::ResumeRecipe<'static>, String> {
    let registry = ah_recovery_capability::registry();
    match registry.seeded_resume(software) {
        Ok(resume) => Ok(resume),
        Err(_) if registry.native_id_resume_software().contains(&software) => {
            registry.native_resume(software).map_err(|refusal| refusal.to_string())
        }
        Err(refusal) => Err(refusal.to_string()),
    }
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
/// seeded and native-id resume targets have one.
///
/// # Errors
///
/// The registry resumes `software` neither from a session Agent Harbor
/// writes nor by a native id alone, or its recipe refuses the input (an id of the wrong format, a
/// setting it cannot preserve, a missing store root).
pub fn render_resume_launch(
    software: AgentSoftware,
    native_id: &str,
    cwd: &Path,
    settings: &ResumeSettings,
    credential: &MockLlmCredential,
) -> Result<StructuredLaunch, String> {
    let resume = cell_resume(software)?;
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
    cell_resume(software)?
        .passthrough_args(native_id)
        .map_err(|error| format!("{software:?}: {error}"))
}

/// The module of the native resume history matrix that `build.rs` writes to
/// `$OUT_DIR/native_resume_history_matrix.rs`: one test per cell, named by
/// the cell's `tool_ident`. An AHR-import cell runs
/// `run_native_resume_history_cell(AgentSoftware::<variant>)` of the
/// including test (`tests/resume_from_ahr_matrix.rs`), a native-id cell
/// `run_native_id_resume_cell(AgentSoftware::<variant>)`.
pub fn native_history_matrix_source(cells: &[ResumeCell]) -> String {
    let mut out = String::from(
        "// Auto-generated by build.rs from the recovery capability registry \
         (src/resume_cells.rs) — do NOT edit by hand.\n\n",
    );
    for cell in cells {
        let (what, runner) = match cell.kind {
            CellKind::AhrImport => (
                "AHR-import cell: resumes a session the production import wrote",
                "run_native_resume_history_cell",
            ),
            CellKind::NativeId => (
                "native-id cell: resumes, by its recorded id, a session the agent itself created",
                "run_native_id_resume_cell",
            ),
        };
        out.push_str(&format!(
            "/// The registry's native resume cell for {software:?} ({what}).\n\
             #[tokio::test(flavor = \"multi_thread\")]\n\
             async fn {ident}() -> anyhow::Result<()> {{\n    \
                 super::{runner}(ah_domain_types::AgentSoftware::{software:?}).await\n\
             }}\n\n",
            software = cell.software,
            ident = cell.tool_ident,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every resume cell's `tool_ident` names one generated test function in
    /// a single module (`native_resume_history_matrix.rs`), so the names must
    /// be unique. Regression: ZCode and MiniMax Code both fell through to
    /// `native_id_cell` and the matrix no longer compiled (E0428).
    #[test]
    fn native_id_cell_names_are_unique() {
        let cells = resume_cells().expect("resume cells");
        let mut seen = std::collections::HashSet::new();
        for cell in &cells {
            assert!(
                seen.insert(cell.tool_ident),
                "{:?} reuses the resume-cell name {:?}",
                cell.software,
                cell.tool_ident
            );
            assert_ne!(
                cell.tool_ident, "native_id_cell",
                "{:?} has no native-id cell name; add an arm to native_id_ident",
                cell.software
            );
        }
    }
}
