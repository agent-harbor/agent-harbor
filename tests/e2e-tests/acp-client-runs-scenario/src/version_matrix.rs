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
//! * `agent_archive_dir_for(tool_slug, version)` — resolve the installed
//!   version to its recorded schema change-point archive.
//! * `assert_agent_archive_recorded(tool_slug, version, archive_dir)` — bail
//!   with the canonical "record via `just record-agent-archive`" hint when no
//!   exact or prior in-window change-point archive exists.
//!
//! Extracted into the library crate so both integration-test files share one
//! copy — see the M7 milestone in
//! `specs/Public/Multi-Version-Agent-Compatibility.milestones.org`.

use std::collections::HashSet;
use std::ffi::OsString;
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
    let mut tried: Vec<PathBuf> = Vec::new();
    if let Some(hit) = probe_native_binary(install_dir, tool, &mut tried) {
        return Ok(hit);
    }

    anyhow::bail!(
        "no {tool} binary found under {}. Tried: {:?}",
        install_dir.display(),
        tried,
    );
}

/// Probe the well-known native-executable layouts for `tool` under
/// `install_dir`, recording misses into `tried`. Returns the first spawnable
/// binary (a real PE / ELF), or `None` when the install only ships
/// non-spawnable launcher shims (an npm-style `.bin/<tool>.cmd`), which the
/// caller node-wraps via [`resolve_agent_launch_in_install`].
fn probe_native_binary(
    install_dir: &Path,
    tool: &str,
    tried: &mut Vec<PathBuf>,
) -> Option<PathBuf> {
    let ext_variants: &[&str] = if cfg!(windows) {
        &[".exe", ""]
    } else {
        &["", ".exe"]
    };

    let probe = |candidate: PathBuf, tried: &mut Vec<PathBuf>| -> Option<PathBuf> {
        if candidate.exists() && candidate.is_file() {
            Some(candidate)
        } else {
            tried.push(candidate);
            None
        }
    };

    for ext in ext_variants {
        if let Some(hit) = probe(install_dir.join(format!("{tool}{ext}")), tried) {
            return Some(hit);
        }
        if let Some(hit) = probe(install_dir.join("bin").join(format!("{tool}{ext}")), tried) {
            return Some(hit);
        }
        // Goose's DIY-sync Windows layout nests the real `.exe` one level down
        // in a `<tool>-package/` directory (the extracted release archive), so
        // it is not found by the two probes above.
        if let Some(hit) = probe(
            install_dir.join(format!("{tool}-package")).join(format!("{tool}{ext}")),
            tried,
        ) {
            return Some(hit);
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
                return Some(path);
            }
        }
    }

    None
}

/// A resolved agent launch: the program to spawn plus any argument prefix that
/// must precede the agent's own CLI args.
///
/// For a native `.exe` the prefix is empty and `program` is the binary itself.
/// For an npm-installed CLI (gemini, qwen) whose only Windows entry points are
/// non-spawnable launcher shims — an extension-less `#!/bin/sh` script plus a
/// `.cmd`/`.ps1` wrapper under `node_modules/.bin/` — Rust's `std::process`
/// cannot exec them: the script is not a PE, and post-CVE-2024-24576 `Command`
/// refuses to run a `.cmd` with arguments. We therefore launch `node` against
/// the package's own JS entry (the `bin` field of the installed package), which
/// is exactly what the shim itself execs. Mirrors the webui-e2e Windows fix
/// (commit 024ffa6fa) and `plugin_host_supervisor::host_launcher_command`.
#[derive(Debug, Clone)]
pub struct ResolvedAgentLaunch {
    /// The program to spawn (`<tool>.exe`, or `node` for an npm node-wrap).
    pub program: PathBuf,
    /// Arguments inserted before the agent's own args (the JS entry, for a
    /// node-wrap; empty for a native binary).
    pub prefix_args: Vec<OsString>,
}

impl ResolvedAgentLaunch {
    /// A native launch: spawn `program` directly with no argument prefix.
    pub fn native(program: PathBuf) -> Self {
        Self {
            program,
            prefix_args: Vec::new(),
        }
    }

    /// A human-readable form for logging (`node <js>` or `<binary>`).
    pub fn describe(&self) -> String {
        if self.prefix_args.is_empty() {
            self.program.display().to_string()
        } else {
            let args = self
                .prefix_args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ");
            format!("{} {args}", self.program.display())
        }
    }
}

/// Resolve how to LAUNCH the agent CLI inside an install directory, handling
/// both native-executable layouts and npm installs whose only entry points are
/// non-spawnable launcher shims.
///
/// A native binary (claude, codex, goose, opencode, grok) resolves exactly as
/// [`resolve_agent_binary_in_install`]. An npm install (gemini, qwen) whose top
/// level only holds `package.json` + `node_modules/` node-wraps to
/// `node <package-bin-js>`; see [`ResolvedAgentLaunch`].
pub fn resolve_agent_launch_in_install(
    install_dir: &Path,
    tool: &str,
) -> Result<ResolvedAgentLaunch> {
    let mut tried: Vec<PathBuf> = Vec::new();
    if let Some(hit) = probe_native_binary(install_dir, tool, &mut tried) {
        return Ok(ResolvedAgentLaunch::native(hit));
    }

    // npm install: the CLI exists only as launcher shims under
    // `node_modules/.bin/`. Resolve the JS entry from the installed package's
    // own `bin` field and node-wrap it.
    if let Some(js_entry) = resolve_npm_bin_js(install_dir, tool)? {
        return Ok(ResolvedAgentLaunch {
            program: PathBuf::from("node"),
            prefix_args: vec![js_entry.into_os_string()],
        });
    }

    anyhow::bail!(
        "no {tool} binary found under {}. Tried native layouts {:?} and an npm \
         install (package.json + node_modules/<pkg>/<bin>)",
        install_dir.display(),
        tried,
    );
}

/// For an npm-style install dir (`package.json` naming a single dependency plus
/// its `node_modules/`), resolve the absolute path to the JS entry `node`
/// should run for `tool`.
///
/// Reads the top-level `package.json` to find the dependency package name
/// (e.g. `@google/gemini-cli`), then reads that package's own `package.json`
/// `bin` field (`{ "gemini": "bundle/gemini.js" }` / `{ "qwen": "cli.js" }`) to
/// locate the JS file, mirroring how the `.bin/<tool>` shim resolves it.
fn resolve_npm_bin_js(install_dir: &Path, tool: &str) -> Result<Option<PathBuf>> {
    let top_manifest = install_dir.join("package.json");
    let node_modules = install_dir.join("node_modules");
    if !top_manifest.is_file() || !node_modules.is_dir() {
        return Ok(None);
    }

    let top: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&top_manifest)
            .with_context(|| format!("read {}", top_manifest.display()))?,
    )
    .with_context(|| format!("parse {}", top_manifest.display()))?;

    // The DIY-sync manifest declares exactly one dependency: the agent package.
    let pkg_name = top
        .get("dependencies")
        .and_then(|d| d.as_object())
        .and_then(|deps| deps.keys().next())
        .map(String::to_owned);
    let Some(pkg_name) = pkg_name else {
        return Ok(None);
    };

    // `@scope/name` maps to `node_modules/@scope/name` on disk.
    let pkg_dir = pkg_name.split('/').fold(node_modules, |acc, part| acc.join(part));
    let pkg_manifest = pkg_dir.join("package.json");
    if !pkg_manifest.is_file() {
        return Ok(None);
    }
    let pkg: serde_json::Value = serde_json::from_slice(
        &std::fs::read(&pkg_manifest)
            .with_context(|| format!("read {}", pkg_manifest.display()))?,
    )
    .with_context(|| format!("parse {}", pkg_manifest.display()))?;

    // `bin` is either `{ "<tool>": "<rel>" }` or a bare string (single bin).
    let rel = match pkg.get("bin") {
        Some(serde_json::Value::Object(map)) => map
            .get(tool)
            .or_else(|| map.values().next())
            .and_then(|v| v.as_str())
            .map(str::to_owned),
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        _ => None,
    };
    let Some(rel) = rel else {
        return Ok(None);
    };

    let js_entry = pkg_dir.join(rel);
    if js_entry.is_file() {
        Ok(Some(js_entry))
    } else {
        Ok(None)
    }
}

/// Parse the chronological version list assigned to `key` in
/// `nix/agent-versions.nix`.
///
/// List order is authoritative. Some agents use calendar or opaque versions,
/// so semver sorting would select the wrong schema change-point.
pub fn parse_nix_version_list(text: &str, key: &str) -> Vec<String> {
    fn collect_quoted(line: &str, out: &mut Vec<String>) {
        let mut rest = line;
        while let Some(open) = rest.find('"') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('"') else {
                break;
            };
            out.push(after[..close].to_string());
            rest = &after[close + 1..];
        }
    }

    let mut versions = Vec::new();
    let mut capturing = false;
    for line in text.lines() {
        if !capturing {
            let trimmed = line.trim_start();
            let Some(rest) = trimmed.strip_prefix(key) else {
                continue;
            };
            let rest = rest.trim_start();
            let Some(rest) = rest.strip_prefix('=') else {
                continue;
            };
            let rest = rest.trim_start();
            if !rest.starts_with('[') {
                continue;
            }
            capturing = true;
            collect_quoted(&rest[1..], &mut versions);
            if rest.contains(']') {
                break;
            }
        } else {
            collect_quoted(line, &mut versions);
            if line.contains(']') {
                break;
            }
        }
    }
    versions
}

/// Return the chronological, in-window version order for `tool_slug`.
pub fn nix_window_order(tool_slug: &str) -> Vec<String> {
    let nix = workspace_root().join("nix").join("agent-versions.nix");
    std::fs::read_to_string(nix)
        .map(|text| parse_nix_version_list(&text, tool_slug))
        .unwrap_or_default()
}

/// Resolve `version` to the latest archived version at or before it in the
/// authoritative window order.
///
/// Archives outside the declared window are intentionally excluded. They are
/// capability fixtures, not schema baselines for installed release versions.
pub fn resolve_change_point(
    version: &str,
    window_order: &[String],
    archived: &HashSet<String>,
) -> Option<String> {
    let requested_index = window_order.iter().position(|candidate| candidate == version)?;
    window_order
        .iter()
        .take(requested_index + 1)
        .rposition(|candidate| archived.contains(candidate))
        .map(|index| window_order[index].clone())
}

/// Compute the archive dir for a `(tool, version)` matrix cell.
///
/// The committed corpus stores one archive per tool-schema change-point, not
/// one redundant copy per installed release. Exact archives win. Otherwise an
/// installed in-window version resolves to the latest archived version at or
/// before it. A version outside the window, or before the first archived
/// baseline, remains unresolved so [`assert_agent_archive_recorded`] emits the
/// actionable recording diagnostic.
pub fn agent_archive_dir_for(tool_slug: &str, version: &str) -> PathBuf {
    let root = workspace_root().join("agent-requests").join(tool_slug);
    let exact = root.join(version);
    if exact.join("tools.json").is_file() {
        return exact;
    }

    let archived: HashSet<String> = std::fs::read_dir(&root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().join("tools.json").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let window_order = nix_window_order(tool_slug);
    match resolve_change_point(version, &window_order, &archived) {
        Some(change_point) => {
            tracing::info!(
                tool = tool_slug,
                requested_version = version,
                archive_version = change_point,
                "resolved installed agent version to schema change-point archive"
            );
            root.join(change_point)
        }
        None => exact,
    }
}

/// Return `Ok(())` if the resolved archive contains `tools.json`; otherwise
/// bail with the M4/M7 actionable diagnostic. Both matrices call this so the
/// "record via `just record-agent-archive`" wording stays byte-identical across
/// arms.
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
