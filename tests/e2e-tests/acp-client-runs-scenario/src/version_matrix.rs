// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for the Multi-Version-Agent-Compatibility test matrices.
//!
//! Both the record arm (`session_file_ahr_agreement.rs`, M4) and the resume
//! arm (`resume_from_ahr_matrix.rs`, M7) iterate every installed claude-code
//! and codex version published via `AH_INSTALLED_CLAUDE_CODE_VERSIONS` /
//! `AH_INSTALLED_CODEX_VERSIONS`. The native-TUI latest-version arm
//! (`matrix_native_tui.rs`, M8) pins its build through the same resolver. They
//! share these helpers:
//!
//! * `workspace_root()` — locate the repo root at test time.
//! * `resolve_agent_launch_in_install(install_dir, tool)` — find how to LAUNCH
//!   the versioned CLI under a per-version install dir (native binary, or an
//!   npm install node-wrapped as `node <js-entry>`).
//! * `ResolvedAgentLaunch::{shell_words, command}` — render / execute a
//!   resolved launch, so no arm re-implements the node-wrap by hand and none
//!   can drop its argument prefix.
//! * `probe_launch_version(launch)` / `parse_version_token(text)` — ask a
//!   resolved launch which version it is.
//! * `agent_archive_dir_for(tool_slug, version)` — resolve the installed
//!   version to its recorded schema change-point archive.
//! * `assert_agent_archive_recorded(tool_slug, version, archive_dir)` — bail
//!   with the canonical "record via `just record-agent-archive`" hint when no
//!   exact or prior in-window change-point archive exists.
//!
//! Extracted into the library crate so both integration-test files share one
//! copy — see the M7 milestone in
//! `milestones/Multi-Version-Agent-Compatibility.milestones.org`.

use ah_process_output::ReliableOutput;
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
    /// The package's own JS entry for an npm install (the same path
    /// `prefix_args` node-wraps), or `None` for a native binary. Only consumed
    /// by [`Self::single_program_path`].
    js_entry: Option<PathBuf>,
}

impl ResolvedAgentLaunch {
    /// A native launch: spawn `program` directly with no argument prefix.
    pub fn native(program: PathBuf) -> Self {
        Self {
            program,
            prefix_args: Vec::new(),
            js_entry: None,
        }
    }

    /// An npm node-wrap: `node <js_entry>`, which is exactly what the package's
    /// own `node_modules/.bin/<tool>` launcher shim execs.
    ///
    /// `node` stays a bare name so it resolves from the child's `PATH` at spawn
    /// time (the interpreter is not the thing being version-pinned; the JS entry
    /// is, and that is absolute).
    pub fn node_wrapped(js_entry: PathBuf) -> Self {
        Self {
            program: PathBuf::from("node"),
            prefix_args: vec![js_entry.clone().into_os_string()],
            js_entry: Some(js_entry),
        }
    }

    /// `true` when this launch needs an argument prefix, i.e. it is an npm
    /// node-wrap rather than a directly spawnable native binary. Callers whose
    /// launch channel cannot carry an argument prefix must branch on this
    /// rather than silently dropping [`Self::prefix_args`].
    pub fn is_node_wrapped(&self) -> bool {
        !self.prefix_args.is_empty()
    }

    /// A SINGLE spawnable path, for launch channels that can only carry one
    /// program and no argument prefix.
    ///
    /// One such channel is the product's `AH_<TOOL>_BINARY` override:
    /// `ah_agents::binary_resolver::resolve_preferred_binary` reads the env var
    /// into a bare `String` that each agent feeds straight into `Command::new`,
    /// so there is nowhere to put the node-wrap's JS entry. The per-version
    /// record matrix (`tests/session_file_ahr_agreement.rs`) pins its agent
    /// build through exactly that env var.
    ///
    /// It is also THE IMAGE THAT ACTUALLY RUNS, which is what makes it the right
    /// thing to test for containment inside a pinned install dir (see
    /// `prove_pinned_launch_binds` in `tests/matrix_native_tui.rs`): `program`
    /// alone would be the bare interpreter `node`, which lives nowhere near the
    /// install and would prove nothing.
    ///
    /// For an npm install this is the package's JS ENTRY, not the
    /// `node_modules/.bin/<tool>` launcher shim. The product node-wraps a `.js`
    /// override itself (`ah_agents::binary_resolver::agent_command`), so this
    /// stays byte-equivalent to the node-wrap the direct-spawn arms use.
    /// Pinning the `.cmd` shim instead would be actively broken on Windows:
    /// Rust's post-CVE-2024-24576 batch-file spawn path rejects any argument
    /// containing CR or LF with
    /// `InvalidInput("batch file arguments are invalid")`, and agent prompts
    /// (e.g. every YAML folded scalar in `scenarios/session_format/`) end in a
    /// newline — verified empirically against `node_modules/.bin/qwen.cmd`.
    pub fn single_program_path(&self) -> &Path {
        self.js_entry.as_deref().unwrap_or(&self.program)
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

    /// Render this launch as POSIX shell WORDS, ready to be embedded in a
    /// command string that a POSIX-style parser will split again.
    ///
    /// Both consumers of the recorder's agent-command string are POSIX parsers:
    /// on Unix the string goes to `sh -c` verbatim, and on Windows
    /// `recorder_handle::split_recorder_command` re-splits it with
    /// `shell_words::split` before handing a plain argv to `ah agent record`.
    /// Escaping is therefore pinned to [`shell_escape::unix::escape`] rather
    /// than the platform-dispatching `shell_escape::escape`, whose Windows
    /// branch leaves a backslash path such as `D:\a\b.js` UNQUOTED — after
    /// which `shell_words::split` would eat every `\` and hand the recorder a
    /// nonexistent `D:ab.js`. (`shell_escape::escape` only takes the unix
    /// branch when `MSYSTEM` happens to be set, so relying on it would make
    /// correctness depend on which shell launched the test.)
    pub fn shell_words(&self) -> String {
        std::iter::once(self.program.to_string_lossy().into_owned())
            .chain(self.prefix_args.iter().map(|arg| arg.to_string_lossy().into_owned()))
            .map(|word| shell_escape::unix::escape(word.into()).into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Build a [`std::process::Command`] that runs this launch, ready for the
    /// agent's own arguments to be appended. THE way to actually execute a
    /// resolved launch, so no caller re-implements the node-wrap by hand.
    pub fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(&self.program);
        command.args(&self.prefix_args);
        command
    }
}

/// Extract the first semver-like token (`N.N.N`, optionally with a
/// pre-release/build suffix) from a CLI's `--version` output.
///
/// Agent CLIs decorate their version line differently — bare (`0.50.0`),
/// leading-space (` 1.41.0` from goose), prose with a trailing period
/// (`GitHub Copilot CLI 1.0.78.`) — so the scan tolerates surrounding
/// punctuation rather than requiring one shape per agent.
pub fn parse_version_token(text: &str) -> Option<String> {
    for token in text.split(|c: char| c.is_whitespace() || c == '(' || c == ')') {
        // Trim decoration a version can be wrapped in: a `v` prefix, and
        // sentence punctuation such as the trailing `.` in `… CLI 1.0.78.`.
        let core = token
            .trim_matches(|c: char| c == ',' || c == ';' || c == '.')
            .trim_start_matches('v');
        let mut parts = core.splitn(3, '.');
        let (Some(major), Some(minor), Some(patch)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let numeric = |s: &str| !s.is_empty() && s.chars().all(|ch| ch.is_ascii_digit());
        // Patch may carry a suffix: `123`, `123-rc.1`, `0-acp`.
        let patch_num = patch.split(['-', '+']).next().unwrap_or("");
        if numeric(major) && numeric(minor) && numeric(patch_num) {
            return Some(core.to_string());
        }
    }
    None
}

/// Run `<launch> --version` and return the first semver-like token it prints.
///
/// Returns `None` when the launch cannot be spawned or prints nothing
/// parseable. Both the harness (which threads the real version to the mock
/// proxy) and the native-TUI latest-version matrix (which uses it to PROVE a
/// pin bound to the requested build) go through this one helper, so the two
/// can never disagree about what version a given launch reports.
///
/// A `zcode` is first inspected without being run and is not probed when it
/// is the ZCode desktop app, whose launcher opens the desktop window for any
/// argument, `--version` included (`ah_agents::zcode_probe`,
/// `specs/3rd-Party-Agents/Zai-ZCode.md` § "Identifying the first-party
/// agent"); its version is then unknown (`None`).
pub fn probe_launch_version(launch: &ResolvedAgentLaunch) -> Option<String> {
    let is_zcode = launch.program.file_stem().is_some_and(|stem| {
        stem.eq_ignore_ascii_case(ah_agents::zcode_probe::ZCODE_EXECUTABLE_NAME)
    });
    if is_zcode {
        // A bare `zcode` is resolved as the spawn would resolve it.
        let executable = if launch.program.components().count() > 1 {
            launch.program.clone()
        } else {
            which::which(&launch.program).ok()?
        };
        ah_agents::zcode_probe::check_probe_target(&executable).ok()?;
    }
    let output = launch.command().arg("--version").reliable_output().ok()?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    parse_version_token(&text)
}

/// Resolve how to LAUNCH the agent CLI inside an install directory published by
/// `AH_INSTALLED_*_VERSIONS`, handling both native-executable layouts and npm
/// installs whose only entry points are non-spawnable launcher shims.
///
/// THE single agent-CLI resolver for the version matrices — every call site
/// (record arm, resume arm, native-TUI arm) must go through it so that no arm
/// can regress to a native-only probe and lose the npm installs. On Windows the
/// DIY sync stores the raw release archive contents (e.g. `claude.exe`,
/// `codex-x86_64-pc-windows-msvc.exe`, `goose-package/goose.exe`); on POSIX /
/// Nix the shape is typically `<dir>/bin/<name>`; gemini, qwen and copilot are
/// npm installs (`package.json` + `node_modules/`) whose top level holds no
/// executable at all.
///
/// A native binary (claude, codex, goose, opencode, grok) resolves to itself
/// with an empty argument prefix. An npm install resolves to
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
        return Ok(ResolvedAgentLaunch::node_wrapped(js_entry));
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

/// Read the single `<key> = "<value>";` scalar pin from
/// `nix/agent-versions.nix`, requiring it to be declared exactly once and
/// non-empty.
///
/// `nix/agent-versions.nix` is the one place this repo declares which build of
/// each agent it targets. Scalar pins (`claude-code-default`, `codex-default`,
/// …) name the installed release the native-TUI tests drive; reading the file
/// directly keeps the assertion grounded in the pin on every platform, and
/// needs no `nix` binary to do it.
pub fn nix_scalar_pin(key: &str) -> anyhow::Result<String> {
    let versions_path = workspace_root().join("nix/agent-versions.nix");
    let versions = std::fs::read_to_string(&versions_path)
        .map_err(|e| anyhow::anyhow!("read agent version pins {}: {e}", versions_path.display()))?;
    let pins = versions
        .lines()
        .filter_map(|line| {
            let (name, value) = line.trim().split_once('=')?;
            (name.trim() == key)
                .then(|| value.trim().trim_end_matches(';').trim().trim_matches('"').to_string())
        })
        .collect::<Vec<_>>();
    anyhow::ensure!(
        pins.len() == 1 && !pins[0].is_empty(),
        "{key} in {} was not a unique non-empty pin: {pins:?}",
        versions_path.display()
    );
    Ok(pins.into_iter().next().expect("validated exactly one pin"))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A node-wrap must survive the POSIX re-split the recorder performs
    /// (`recorder_handle::split_recorder_command`) with its Windows path
    /// separators and any spaces intact. Unquoted, `shell_words` would eat every
    /// backslash and hand the recorder a nonexistent file.
    #[test]
    fn node_wrapped_shell_words_survive_a_posix_resplit() {
        let js_entry = PathBuf::from(r"D:\install dir\node_modules\@scope\pkg\cli.js");
        let launch = ResolvedAgentLaunch::node_wrapped(js_entry.clone());

        let words = shell_words::split(&launch.shell_words()).expect("re-split launch words");

        assert_eq!(words.len(), 2, "expected `node <js entry>`, got {words:?}");
        assert_eq!(words[0], "node");
        assert_eq!(PathBuf::from(&words[1]), js_entry);
    }

    /// A native launch renders as its single absolute program, likewise intact.
    #[test]
    fn native_shell_words_survive_a_posix_resplit() {
        let program = PathBuf::from(r"D:\blocksense-dev-deps\goose\1.41.0\goose-package\goose.exe");
        let launch = ResolvedAgentLaunch::native(program.clone());

        let words = shell_words::split(&launch.shell_words()).expect("re-split launch words");

        assert_eq!(words.len(), 1, "expected one program word, got {words:?}");
        assert_eq!(PathBuf::from(&words[0]), program);
        assert!(!launch.is_node_wrapped());
    }

    /// `--version` output shapes seen first-hand from the installed agent CLIs.
    /// The trailing-period case (`GitHub Copilot CLI 1.0.78.`) is why the scan
    /// trims sentence punctuation rather than requiring a bare token.
    #[test]
    fn version_tokens_are_recovered_from_real_cli_output_shapes() {
        assert_eq!(parse_version_token("0.50.0\n").as_deref(), Some("0.50.0"));
        assert_eq!(parse_version_token(" 1.41.0\n").as_deref(), Some("1.41.0"));
        assert_eq!(parse_version_token("1.17.18\n").as_deref(), Some("1.17.18"));
        assert_eq!(
            parse_version_token("GitHub Copilot CLI 1.0.78.\nRun 'copilot update' …\n").as_deref(),
            Some("1.0.78")
        );
        assert_eq!(
            parse_version_token("codex-cli 0.144.1 (rust)").as_deref(),
            Some("0.144.1")
        );
        assert_eq!(
            parse_version_token("v1.19.0-rc.1").as_deref(),
            Some("1.19.0-rc.1")
        );
        assert_eq!(parse_version_token("no version here").as_deref(), None);
    }
}
