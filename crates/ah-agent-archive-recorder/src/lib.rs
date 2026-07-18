// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recorder core — reused by the `ah-agent-archive-recorder` binary and its
//! integration tests. See `src/main.rs` for the CLI wrapper and
//! `docs/contributors/recording-agent-archives.md` for the human workflow.
//!
//! Design overview (M5 of Multi-Version-Agent-Compatibility):
//!
//! - **Input**: a *recorded request body* — either the JSON payload the agent
//!   sent to its LLM backend, previously captured under the recorded-corpus
//!   root at `crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/
//!   <tool>/<version>/request.json`, or an ad-hoc file provided via
//!   `--request-file`.
//! - **Canonicalisation**: delegated to [`llm_api_proxy::scenario::
//!   canonical_tool_definitions`] so the recorder's output matches the runtime
//!   capture path byte-for-byte (same key sort, same `cache_control` strip,
//!   same tool ordering under `ToolProfiles::canonical_capability_name`).
//! - **Atomic write**: serialise → write to a sibling tempfile in the target
//!   directory → `persist` (rename) into place. A Ctrl-C between the two
//!   steps leaves either the previous archive untouched or a `.tmp` file the
//!   next successful run will clean up.
//! - **Install-dir discovery**: honours the M2/M3 `AH_INSTALLED_*_VERSIONS`
//!   env vars, then falls back to `<WINDOWS_DIY_INSTALL_ROOT>/<tool>/
//!   <version>/`. An explicit `--install-dir` bypasses discovery.
//!
//! The recorder never spawns the live agent CLI itself: capturing a fresh
//! `request.json` from a newly-installed version is a one-shot manual step
//! documented in `agent-requests/README.md` (start the `llm-api-proxy` mock
//! backend with `--strict-tools-validation` and `FORCE_TOOLS_VALIDATION_
//! FAILURE=1`, then run the versioned CLI against it). The M5 spec
//! (`specs/Public/Multi-Version-Agent-Compatibility.milestones.org`)
//! explicitly leaves programmatic live-capture as follow-up work.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value as JsonValue;

/// The tool slugs the archive recorder covers. Values match the
/// `agent-requests/<tool>/` directory names. Extended past the original M5
/// claude-code/codex pair as agents are wired into the record-arm matrix
/// (M4x); opencode, goose, gemini, qwen, and copilot are drivable end-to-end
/// today.
pub const SUPPORTED_TOOLS: &[&str] = &[
    "claude-code",
    "codex",
    "opencode",
    "goose",
    "gemini",
    "qwen",
    "copilot",
    "amp",
    "grok",
];

/// Options for [`record_archive`]. All paths that are `None` fall back to
/// discovery / repo-relative defaults.
#[derive(Debug, Clone, Default)]
pub struct RecordOptions {
    /// Override the installed-agent directory the recorder checks for
    /// existence (skips the `AH_INSTALLED_*_VERSIONS` / DIY-root fallback
    /// discovery). Useful in tests.
    pub install_dir: Option<PathBuf>,
    /// Override the corpus root that holds
    /// `<corpus>/<tool>/<version>/request.json`. Defaults to
    /// `<workspace-root>/crates/llm-api-proxy/tests/fixtures/
    /// recorded-agent-requests`.
    pub corpus_dir: Option<PathBuf>,
    /// Override an ad-hoc single request-body file (takes precedence over
    /// `corpus_dir`).
    pub request_file: Option<PathBuf>,
    /// Override the output archive root. Defaults to
    /// `<workspace-root>/agent-requests`.
    pub output_dir: Option<PathBuf>,
    /// When true, skip the "install directory must exist" check. The
    /// M5 unit test flips this on; production callers should leave it
    /// off so a newly-added version without the matching Windows/Nix
    /// install still surfaces the mismatch loudly.
    pub skip_install_check: bool,
}

/// Result of a successful [`record_archive`] call.
#[derive(Debug)]
pub struct RecordOutcome {
    /// Final path of the archive that was (re)written.
    pub archive_path: PathBuf,
    /// True when the archive was actually written; false when the
    /// canonicalised tool definitions matched an existing archive
    /// byte-for-byte and the atomic write was skipped.
    pub written: bool,
}

/// Validate `tool_slug` against [`SUPPORTED_TOOLS`]. Returns the slug on
/// success so the caller can chain the result into subsequent operations
/// without cloning.
pub fn validate_tool_slug(tool_slug: &str) -> Result<&str> {
    if SUPPORTED_TOOLS.contains(&tool_slug) {
        Ok(tool_slug)
    } else {
        bail!(
            "unsupported tool `{tool_slug}` — expected one of: {}",
            SUPPORTED_TOOLS.join(", ")
        );
    }
}

/// Resolve the archive output directory for `(tool, version)`.
pub fn resolve_output_archive_dir(output_root: &Path, tool_slug: &str, version: &str) -> PathBuf {
    output_root.join(tool_slug).join(version)
}

/// Discover the versioned install directory for `(tool_slug, version)`.
///
/// Priority order:
///
/// 1. Explicit `opts.install_dir` — returned verbatim.
/// 2. `AH_INSTALLED_CLAUDE_CODE_VERSIONS` / `AH_INSTALLED_CODEX_VERSIONS`
///    published by the M2/M3 dev shell — semicolon-joined list of absolute
///    directories whose final path segment is the version. First entry
///    whose final segment matches `version` wins.
/// 3. Fallback `<WINDOWS_DIY_INSTALL_ROOT>/<tool_slug>/<version>/` for Windows
///    DIY hosts that ran the M2 sync but did not yet re-source `env.ps1`.
///
/// Returns `Ok(None)` when the directory could not be located but the caller
/// asked (via `opts.skip_install_check`) to tolerate that; returns
/// `Ok(Some(_))` when discovery succeeded.
pub fn discover_install_dir(
    tool_slug: &str,
    version: &str,
    opts: &RecordOptions,
) -> Result<Option<PathBuf>> {
    if let Some(dir) = &opts.install_dir {
        return Ok(Some(dir.clone()));
    }

    let env_var = match tool_slug {
        "claude-code" => "AH_INSTALLED_CLAUDE_CODE_VERSIONS",
        "codex" => "AH_INSTALLED_CODEX_VERSIONS",
        "opencode" => "AH_INSTALLED_OPENCODE_VERSIONS",
        "goose" => "AH_INSTALLED_GOOSE_VERSIONS",
        "gemini" => "AH_INSTALLED_GEMINI_VERSIONS",
        "qwen" => "AH_INSTALLED_QWEN_VERSIONS",
        "copilot" => "AH_INSTALLED_COPILOT_VERSIONS",
        "amp" => "AH_INSTALLED_AMP_VERSIONS",
        "grok" => "AH_INSTALLED_GROK_VERSIONS",
        other => bail!("no AH_INSTALLED_*_VERSIONS env var known for tool `{other}`"),
    };

    if let Ok(raw) = std::env::var(env_var) {
        for entry in raw.split(';').map(str::trim).filter(|s| !s.is_empty()) {
            let path = PathBuf::from(entry);
            if path.file_name().and_then(|s| s.to_str()).map(|s| s == version).unwrap_or(false) {
                return Ok(Some(path));
            }
        }
    }

    if let Ok(root) = std::env::var("WINDOWS_DIY_INSTALL_ROOT") {
        let fallback = PathBuf::from(root).join(tool_slug).join(version);
        if fallback.exists() {
            return Ok(Some(fallback));
        }
    }

    Ok(None)
}

/// Locate the recorded-corpus request body for `(tool_slug, version)`.
///
/// - When `opts.request_file` is set, that path is used verbatim (it must
///   exist and be readable).
/// - Otherwise the recorder looks for `<corpus_root>/<tool_slug>/<version>/
///   request.json`, where `corpus_root` is `opts.corpus_dir` or, when
///   unset, `<workspace_root>/crates/llm-api-proxy/tests/fixtures/
///   recorded-agent-requests`.
///
/// Returns `Ok(Some(path))` when a candidate exists, `Ok(None)` when no
/// candidate was found (caller is expected to surface the actionable
/// manual-capture error).
pub fn locate_request_body(
    workspace_root: &Path,
    tool_slug: &str,
    version: &str,
    opts: &RecordOptions,
) -> Result<Option<PathBuf>> {
    if let Some(explicit) = &opts.request_file {
        if !explicit.exists() {
            bail!("--request-file does not exist: {}", explicit.display());
        }
        return Ok(Some(explicit.clone()));
    }

    let corpus_root = opts.corpus_dir.clone().unwrap_or_else(|| default_corpus_dir(workspace_root));
    let candidate = corpus_root.join(tool_slug).join(version).join("request.json");
    if candidate.exists() {
        Ok(Some(candidate))
    } else {
        Ok(None)
    }
}

/// Default corpus root (M5): the recorded-request fixture tree under the
/// `llm-api-proxy` crate.
pub fn default_corpus_dir(workspace_root: &Path) -> PathBuf {
    workspace_root
        .join("crates")
        .join("llm-api-proxy")
        .join("tests")
        .join("fixtures")
        .join("recorded-agent-requests")
}

/// Default archive root (M5): the git-tracked `agent-requests/` tree.
pub fn default_output_dir(workspace_root: &Path) -> PathBuf {
    workspace_root.join("agent-requests")
}

/// Canonicalise `request_body` (an Anthropic/OpenAI-shaped request payload)
/// into the diff-friendly tools.json content — sorted keys, `cache_control`
/// stripped, tools sorted by canonical capability name.
///
/// Delegates to [`llm_api_proxy::scenario::canonical_tool_definitions`] so
/// the recorder's canonicalisation stays in lock-step with the runtime
/// `ScenarioPlayer::save_agent_request` path.
pub fn canonicalise(request_body: &JsonValue) -> Option<JsonValue> {
    llm_api_proxy::scenario::canonical_tool_definitions(request_body)
}

/// Serialise `tools` into the archive's canonical on-disk form.
///
/// Mirrors `write_tool_definitions_fixture` from `llm-api-proxy` — pretty
/// JSON with 2-space indent, no trailing newline. Kept as a separate helper
/// so the atomic-write path can produce the same bytes twice.
pub fn serialise_tools(tools: &JsonValue) -> Result<String> {
    serde_json::to_string_pretty(tools).context("failed to serialise canonical tool definitions")
}

/// Atomically write `contents` to `target`.
///
/// Uses `tempfile::NamedTempFile` created in the target's parent directory
/// (same-filesystem guarantee for the rename) and `persist` to swap it into
/// place. A Ctrl-C between `write_all` and `persist` leaves either the
/// previous `target` untouched or a stray `<target>.tmpXXXXXX` file the
/// next run cleans up.
///
/// If `target` already exists AND its contents match `contents` byte-for-byte,
/// no write is performed — the return value's `written` field is `false`.
/// This keeps `just record-agent-archive` idempotent and CI-friendly.
pub fn write_atomic(target: &Path, contents: &str) -> Result<bool> {
    if let Ok(existing) = std::fs::read_to_string(target) {
        if existing == contents {
            return Ok(false);
        }
    }

    let parent = target.parent().context("target path has no parent directory")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create archive directory {}", parent.display()))?;

    let mut tmp = tempfile::Builder::new()
        .prefix(".tools.json.")
        .suffix(".tmp")
        .tempfile_in(parent)
        .with_context(|| format!("failed to create tempfile in {}", parent.display()))?;

    tmp.as_file_mut()
        .write_all(contents.as_bytes())
        .with_context(|| format!("failed to write tempfile for {}", target.display()))?;
    tmp.as_file_mut()
        .sync_all()
        .with_context(|| format!("failed to fsync tempfile for {}", target.display()))?;

    tmp.persist(target)
        .with_context(|| format!("failed to rename tempfile into {}", target.display()))?;

    Ok(true)
}

/// End-to-end recorder entry point.
///
/// Steps:
///
/// 1. Validate `tool_slug`.
/// 2. Discover the versioned install directory (unless
///    `opts.skip_install_check` bypasses it) and confirm it exists — a
///    newly-added `_VERSIONS` list entry that has not been synced yet
///    should surface HERE with a clear error, not later inside the CLI
///    subprocess.
/// 3. Locate the recorded request body (corpus fixture or
///    `--request-file`).
/// 4. Parse + canonicalise + serialise.
/// 5. Atomically write to `<output_dir>/<tool_slug>/<version>/tools.json`.
pub fn record_archive(
    workspace_root: &Path,
    tool_slug: &str,
    version: &str,
    opts: &RecordOptions,
) -> Result<RecordOutcome> {
    validate_tool_slug(tool_slug)?;

    let install_dir = discover_install_dir(tool_slug, version, opts)?;
    if !opts.skip_install_check {
        match &install_dir {
            Some(dir) if dir.exists() => {
                tracing::info!(
                    "record-agent-archive: located install dir for {tool_slug} {version} at {}",
                    dir.display()
                );
            }
            Some(dir) => {
                bail!(
                    "install dir for {tool_slug} {version} does not exist: {}\n\
                     Sync it first with scripts/windows-devenv/windows-diy-sync.ps1 \
                     (Windows DIY) or `nix develop` (Nix) so the recorder is\n\
                     recording the SAME binary the M4 test matrix will run.",
                    dir.display()
                );
            }
            None => {
                bail!(
                    "could not locate install dir for {tool_slug} {version}.\n\
                     Set AH_INSTALLED_{env_key}_VERSIONS via the DIY / Nix dev shell,\n\
                     or pass --install-dir explicitly.",
                    env_key = match tool_slug {
                        "claude-code" => "CLAUDE_CODE",
                        "codex" => "CODEX",
                        "opencode" => "OPENCODE",
                        "goose" => "GOOSE",
                        "gemini" => "GEMINI",
                        "qwen" => "QWEN",
                        "copilot" => "COPILOT",
                        "amp" => "AMP",
                        "grok" => "GROK",
                        _ => unreachable!("validate_tool_slug rejected other tools"),
                    }
                );
            }
        }
    }

    let request_body_path = locate_request_body(workspace_root, tool_slug, version, opts)?
        .ok_or_else(|| {
            let corpus =
                opts.corpus_dir.clone().unwrap_or_else(|| default_corpus_dir(workspace_root));
            anyhow::anyhow!(
                "no recorded request body found for {tool_slug} {version}.\n\
                 Expected: {}/{}/{}/request.json\n\
                 \n\
                 To capture one from the live CLI (one-time, per new version):\n\
                 \n  1. Start the llm-api-proxy mock backend with\n     \
                        `--strict-tools-validation` and \n     \
                        `FORCE_TOOLS_VALIDATION_FAILURE=1` in the environment.\n\
                    2. Point the versioned {tool_slug} CLI at the proxy and issue\n     \
                       ANY prompt (the tool schema travels on the first request).\n\
                    3. The proxy writes the request body into\n     \
                       LLM_API_PROXY_AGENT_REQUESTS_DIR/{tool_slug}/{version}/tools.json;\n     \
                       copy the underlying request into the corpus above.\n\
                    4. Re-run `just record-agent-archive {tool_slug} {version}`\n     \
                       to canonicalise it into the git-tracked archive.\n\
                    \n\
                    See docs/contributors/recording-agent-archives.md for the\n\
                    step-by-step walkthrough.",
                corpus.display(),
                tool_slug,
                version,
            )
        })?;

    let raw = std::fs::read_to_string(&request_body_path).with_context(|| {
        format!(
            "failed to read request body {}",
            request_body_path.display()
        )
    })?;
    let request_body: JsonValue = serde_json::from_str(&raw).with_context(|| {
        format!(
            "request body {} is not valid JSON",
            request_body_path.display()
        )
    })?;

    // Special-case: when the recorded fixture is ALREADY the canonicalised
    // tools array (e.g. someone pointed --request-file at an existing
    // agent-requests/*/tools.json), re-canonicalise it directly. This is
    // what makes the idempotence test above deterministic against an
    // already-canonical seed.
    let tools_value = if let Some(canonical) = canonicalise(&request_body) {
        canonical
    } else if request_body.is_array() {
        llm_api_proxy_canonicalise_array(&request_body)
    } else {
        bail!(
            "recorded request body {} declares no `tools` array — nothing to canonicalise",
            request_body_path.display()
        );
    };

    let serialised = serialise_tools(&tools_value)?;

    let output_root = opts.output_dir.clone().unwrap_or_else(|| default_output_dir(workspace_root));
    let archive_dir = resolve_output_archive_dir(&output_root, tool_slug, version);
    let archive_path = archive_dir.join("tools.json");

    let written = write_atomic(&archive_path, &serialised)?;

    Ok(RecordOutcome {
        archive_path,
        written,
    })
}

/// Re-canonicalise an already-tools-shaped array by wrapping it in a
/// synthetic `{ "tools": [...] }` envelope and delegating to
/// [`canonicalise`]. Falls back to the raw array when the wrapped call
/// returns nothing (defence in depth — the wrapped call cannot return
/// `None` for a non-empty array, but the recorder must never panic).
fn llm_api_proxy_canonicalise_array(array_value: &JsonValue) -> JsonValue {
    let wrapped = serde_json::json!({ "tools": array_value });
    canonicalise(&wrapped).unwrap_or_else(|| array_value.clone())
}

/// Locate the workspace root by walking up from `start` for a `.git` marker.
/// Falls back to `start` itself when no `.git` is found (offline / worktree
/// edge cases).
pub fn locate_workspace_root(start: &Path) -> PathBuf {
    let mut cursor = start;
    loop {
        if cursor.join(".git").exists() {
            return cursor.to_path_buf();
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => return start.to_path_buf(),
        }
    }
}
