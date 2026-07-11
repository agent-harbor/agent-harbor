// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the Multi-Version-Agent-Compatibility test matrices.
//!
//! Both the record arm (`session_file_ahr_agreement.rs`, M4) and the resume
//! arm (`resume_from_ahr_matrix.rs`, M7) iterate every installed claude-code
//! and codex version published via `AH_INSTALLED_CLAUDE_CODE_VERSIONS` /
//! `AH_INSTALLED_CODEX_VERSIONS`. Both arms need the same three helpers:
//!
//! * `workspace_root()` — locate the repo root at test time.
//! * `resolve_agent_binary_in_install(install_dir, tool)` — find the
//!   versioned CLI binary under a per-version install dir.
//! * `agent_archive_dir_for(tool_slug, version)` — compute the path to the
//!   recorded scenario archive dir.
//! * `assert_agent_archive_recorded(tool_slug, version, archive_dir)` — bail
//!   with the canonical "record via `just record-agent-archive`" hint when a
//!   version has no matching `agent-requests/<tool>/<version>/tools.json`.
//!
//! Extracted into the library crate so both integration-test files share one
//! copy — see the M7 milestone in
//! `specs/Public/Multi-Version-Agent-Compatibility.milestones.org`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Locate the workspace root by walking up from `CARGO_MANIFEST_DIR` until
/// we find `Cargo.lock`. `CARGO_MANIFEST_DIR` is baked in at compile time,
/// so this only does a small `ancestors()` walk once per invocation.
pub fn workspace_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .ancestors()
        .find(|candidate| candidate.join("Cargo.lock").exists())
        .map(Path::to_path_buf)
        .unwrap_or(manifest_dir)
}

/// Locate the agent CLI inside an install directory published by
/// `AH_INSTALLED_*_VERSIONS`. On Windows the DIY sync currently stores the
/// raw release archive contents (e.g. `claude.exe` or
/// `codex-x86_64-pc-windows-msvc.exe`); on POSIX / Nix the shape is
/// typically `<dir>/bin/<name>`. We try the well-known layouts in order and
/// finally scan for a triple-suffixed binary before giving up.
pub fn resolve_agent_binary_in_install(install_dir: &Path, tool: &str) -> Result<PathBuf> {
    let ext_variants: &[&str] = if cfg!(windows) {
        &[".exe", ""]
    } else {
        &["", ".exe"]
    };

    let mut tried: Vec<PathBuf> = Vec::new();
    let mut probe = |candidate: PathBuf| -> Option<PathBuf> {
        if candidate.exists() && candidate.is_file() {
            Some(candidate)
        } else {
            tried.push(candidate);
            None
        }
    };

    for ext in ext_variants {
        if let Some(hit) = probe(install_dir.join(format!("{tool}{ext}"))) {
            return Ok(hit);
        }
        if let Some(hit) = probe(install_dir.join("bin").join(format!("{tool}{ext}"))) {
            return Ok(hit);
        }
    }

    // Codex Windows raw archive layout: `codex-<target-triple>.exe` (e.g.
    // `codex-x86_64-pc-windows-msvc.exe`). Match any file with the tool as a
    // `codex-` / `claude-` prefix and a well-formed target-triple suffix, so
    // we skip sibling helpers (`codex-command-runner`,
    // `codex-windows-sandbox-setup`) that also share the prefix but lack the
    // architecture leader.
    if let Ok(entries) = std::fs::read_dir(install_dir) {
        let prefix = format!("{tool}-");
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let stem = name.strip_suffix(".exe").unwrap_or(name);
            if !stem.starts_with(&prefix) {
                continue;
            }
            let suffix = &stem[prefix.len()..];
            // A real target triple starts with an architecture token. This
            // list mirrors the architectures the upstream codex release
            // pipeline actually publishes; extend when a new one appears.
            let looks_like_triple = ["x86_64-", "aarch64-", "arm64-", "i686-", "riscv64-"]
                .iter()
                .any(|arch_prefix| suffix.starts_with(arch_prefix));
            if !looks_like_triple {
                continue;
            }
            if path.is_file() {
                return Ok(path);
            }
        }
    }

    anyhow::bail!(
        "no {tool} binary found under {}. Tried: {:?}",
        install_dir.display(),
        tried,
    );
}

/// Compute the archive dir for a `(tool, version)` cell — the M4 / M7
/// milestones require this path to contain a `tools.json` recorded via
/// `just record-agent-archive <tool> <version>`.
///
/// Both the record arm (session_file_agreement) and the resume arm
/// (resume_from_ahr) depend on the SAME per-version fixture shape: a
/// `tools.json` published under `agent-requests/<tool_slug>/<version>/`.
/// The M6 coverage gate (`scripts/check-agent-archive-coverage.py`)
/// enforces the same invariant offline so the gap surfaces before tests
/// run.
pub fn agent_archive_dir_for(tool_slug: &str, version: &str) -> PathBuf {
    workspace_root().join("agent-requests").join(tool_slug).join(version)
}

/// Return `Ok(())` if the per-version `agent-requests/<tool_slug>/<version>/
/// tools.json` archive exists; bail with the M4/M7 actionable diagnostic
/// otherwise. Both matrices call this so the "record via
/// `just record-agent-archive`" wording stays byte-identical across arms.
pub fn assert_agent_archive_recorded(
    tool_slug: &str,
    version: &str,
    archive_dir: &Path,
) -> Result<()> {
    let tools_json = archive_dir.join("tools.json");
    if !tools_json.exists() {
        anyhow::bail!(
            "{tool_slug} {version} is installed but has no scenario archive.\n\
             Expected: {archive}\n\
             Record one with:\n    just record-agent-archive {tool_slug} {version}\n\
             Then re-run this test.",
            tool_slug = tool_slug,
            version = version,
            archive = tools_json.display(),
        );
    }
    Ok(())
}

/// Convenience wrapper: given `(tool_slug, version)` compute the archive dir
/// AND assert the archive was recorded. Returns the resolved archive dir on
/// success.
pub fn require_agent_archive_dir(tool_slug: &str, version: &str) -> Result<PathBuf> {
    let dir = agent_archive_dir_for(tool_slug, version);
    assert_agent_archive_recorded(tool_slug, version, &dir).with_context(|| {
        format!(
            "locating recorded {tool_slug} {version} archive under {}",
            dir.display()
        )
    })?;
    Ok(dir)
}
