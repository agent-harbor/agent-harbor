// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X7d — land a Plugin-Framework **ExtraBundle**'s bundled agent skills into the
//! agent adapter layer (`ah-agents`) at install time.
//!
//! An extra (`ah-extra.json`) may bundle plugins (installed into the Plugin Host
//! by [`ah_plugin_protocol::marketplace`]) **and** skill / plugin files for the
//! third-party coding agents (`parts.agentSkills`). X6 parses and enumerates the
//! `agentSkills` part but deliberately delegates the *landing* to `ah-agents` —
//! this module is that delegate. It reuses the exact per-agent skill-directory
//! convention EX2 established for [`crate::extras_translate`]:
//!
//! | Agent       | Skill landing location                       |
//! | ----------- | -------------------------------------------- |
//! | Claude Code | `<root>/.claude/skills/<name>/SKILL.md`      |
//! | Codex       | `<root>/.codex/skills/<name>/SKILL.md`       |
//! | Cursor CLI  | `<root>/.cursor/skills/<name>/SKILL.md`      |
//!
//! (agents with no native skill surface — Goose, Copilot, cloud adapters — are a
//! no-op, never a silent false-materialize.)
//!
//! ## Gating & no-op discipline
//!
//! The whole Plugin Framework is inert unless `experimental.plugins = true`
//! ([`ah_plugin_protocol::gate::plugins_enabled`]). [`install_extra_agent_skills`]
//! consults that single choke point and lands **nothing** when the flag is off,
//! so the default product is unaffected. A bundle that declares **no**
//! `agentSkills` is likewise a strict no-op for this path.
//!
//! ## Enable / disable reconciliation
//!
//! Landing mirrors the [`crate::extras_translate::materialize`] /
//! [`crate::extras_translate::teardown`] model: [`install_extra_agent_skills`]
//! returns the exact [`LandedAgentSkill`]s it wrote, and
//! [`uninstall_extra_agent_skills`] removes exactly those files (pruning the now
//! empty per-skill directory). A disabled / removed extra therefore leaves no
//! skill active — the same presence/absence invariant the marketplace's
//! enable/disable model uses for plugins.

use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use ah_plugin_protocol::gate::plugins_enabled;
use ah_plugin_protocol::marketplace::ExtraBundle;
use serde_json::Value;

use crate::extras_translate::{
    TranslationError, create_dir_all, front_matter_name, remove_file, skills_root_for, write_file,
};

/// One bundled agent skill landed into a specific agent's skill directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedAgentSkill {
    /// The absolute `SKILL.md` path written.
    pub path: PathBuf,
    /// The agent whose skill directory it was landed under.
    pub agent: AgentSoftware,
    /// The skill's directory name (front-matter `name:`, else the part's stem).
    pub skill_name: String,
    /// The extra bundle id that contributed it.
    pub extra: String,
}

/// The agents that expose a native on-disk skill surface EX2 / X7d can land into.
///
/// A convenience default for callers that want an extra's bundled skills landed
/// for every skill-capable coding agent; agents without a skill surface are
/// simply absent (landing for them is a no-op regardless).
pub fn skill_capable_agents() -> &'static [AgentSoftware] {
    &[
        AgentSoftware::Claude,
        AgentSoftware::Codex,
        AgentSoftware::CursorCli,
    ]
}

/// Land an [`ExtraBundle`]'s bundled `agentSkills` into the `ah-agents` skill
/// directories under `root`, for each of `agents` that has a native skill
/// surface.
///
/// * `config` — the resolved config JSON; landing is gated on
///   `experimental.plugins` (off → lands nothing).
/// * `extra_dir` — the directory the extra's `ah-extra.json` and its payload
///   live under; every `agentSkills` entry is resolved relative to it.
/// * `bundle` — the parsed extra bundle (its [`ExtraBundle::agent_skills`] list
///   drives the landing; an empty list is a strict no-op).
/// * `agents` — the target agents to land for (typically [`skill_capable_agents`]).
/// * `root` — the isolated agent HOME / project dir the skill directories hang
///   off.
///
/// Each `agentSkills` entry may point at a directory containing a `SKILL.md`, or
/// directly at a skill file; the skill's directory name is taken from a
/// front-matter `name:` when present, else the entry's file/dir stem. Idempotent:
/// a second call rewrites byte-identical files and returns the same landed set.
pub fn install_extra_agent_skills(
    config: &Value,
    extra_dir: &Path,
    bundle: &ExtraBundle,
    agents: &[AgentSoftware],
    root: &Path,
) -> Result<Vec<LandedAgentSkill>, TranslationError> {
    // Gate: the whole framework is inert unless `experimental.plugins` is on.
    if !plugins_enabled(config) {
        return Ok(Vec::new());
    }
    // Strict no-op when the bundle declares no agent skills.
    if bundle.agent_skills.is_empty() {
        return Ok(Vec::new());
    }

    let mut landed = Vec::new();
    for entry in &bundle.agent_skills {
        let (source_file, content) = read_bundled_skill(extra_dir, entry, &bundle.id)?;
        let skill_name = derive_bundled_skill_name(&content, &source_file);
        for &agent in agents {
            let Some(skills_root) = skills_root_for(agent, root) else {
                continue; // agent has no native skill surface: nothing to land
            };
            let skill_dir = skills_root.join(&skill_name);
            create_dir_all(&skill_dir)?;
            let path = skill_dir.join("SKILL.md");
            write_file(&path, content.as_bytes())?;
            landed.push(LandedAgentSkill {
                path,
                agent,
                skill_name: skill_name.clone(),
                extra: bundle.id.clone(),
            });
        }
    }
    Ok(landed)
}

/// Remove exactly the skills a prior [`install_extra_agent_skills`] landed,
/// pruning each now-empty per-skill directory. Missing files are ignored (safe to
/// run twice, or on a partially-torn-down tree). Returns the paths removed.
///
/// This is the disable / removal reconciliation half: a disabled or uninstalled
/// extra leaves none of its skills active.
pub fn uninstall_extra_agent_skills(
    landed: &[LandedAgentSkill],
) -> Result<Vec<PathBuf>, TranslationError> {
    let mut removed = Vec::new();
    for skill in landed {
        if skill.path.exists() {
            remove_file(&skill.path)?;
            removed.push(skill.path.clone());
        }
        // Best-effort cleanup of the now-empty per-skill directory.
        if let Some(dir) = skill.path.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
    Ok(removed)
}

/// Read a bundled skill part: resolve `extra_dir/<entry>`; if it is a directory
/// read its `SKILL.md`, otherwise read the file directly. Returns the resolved
/// source path (for name derivation) and the skill text.
fn read_bundled_skill(
    extra_dir: &Path,
    entry: &str,
    extra_id: &str,
) -> Result<(PathBuf, String), TranslationError> {
    let resolved = extra_dir.join(entry);
    let source_file = if resolved.is_dir() {
        resolved.join("SKILL.md")
    } else {
        resolved
    };
    let content =
        std::fs::read_to_string(&source_file).map_err(|source| TranslationError::SkillRead {
            path: source_file.clone(),
            extra: extra_id.to_string(),
            source,
        })?;
    Ok((source_file, content))
}

/// Derive a landed skill's directory name: prefer a front-matter `name:`, else
/// the source file's stem — but when that stem is the generic `SKILL`, fall back
/// to the containing directory's name (so `skills/query/SKILL.md` → `query`).
fn derive_bundled_skill_name(content: &str, source_file: &Path) -> String {
    if let Some(name) = front_matter_name(content) {
        return name;
    }
    let stem = source_file.file_stem().and_then(|s| s.to_str()).unwrap_or("skill");
    if stem.eq_ignore_ascii_case("skill") {
        if let Some(dir_name) =
            source_file.parent().and_then(Path::file_name).and_then(|s| s.to_str())
        {
            if !dir_name.is_empty() {
                return dir_name.to_string();
            }
        }
    }
    stem.to_string()
}
