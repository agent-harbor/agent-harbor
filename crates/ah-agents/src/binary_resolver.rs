// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers for resolving agent CLI binaries.
//!
//! Agent Harbor commonly runs inside a Nix dev shell, but developers may also have
//! user-local installs (e.g. `~/.local/bin`). This module provides a consistent way
//! to pick the intended binary without relying solely on PATH ordering.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResolvedBinarySource {
    /// Explicitly provided via an environment variable override.
    EnvOverride,
    /// Resolved via a user-home preferred location (e.g. `~/.local/bin`).
    UserPreferred,
    /// Resolved via PATH lookup.
    Path,
    /// Fallback to the raw binary name (PATH lookup at spawn time).
    Fallback,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedBinary {
    pub(crate) path: String,
    pub(crate) source: ResolvedBinarySource,
}

pub(crate) fn resolve_preferred_binary(
    binary_name: &str,
    override_env_var: &str,
) -> ResolvedBinary {
    resolve_preferred_binary_in(binary_name, &BinaryLookup::of_process(override_env_var))
}

/// What [`resolve_preferred_binary`] consults: the override variable's value,
/// the real user home and `PATH`. Production reads them from the process
/// ([`Self::of_process`]); tests hand them in, because the process
/// environment is shared by every test of the crate, and a `PATH` narrowed to
/// a test's stubs would break every other test's spawn of a bare `sh` meanwhile.
#[derive(Clone, Debug)]
struct BinaryLookup {
    override_value: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    path: Option<std::ffi::OsString>,
}

impl BinaryLookup {
    fn of_process(override_env_var: &str) -> Self {
        Self {
            override_value: std::env::var_os(override_env_var),
            home: ah_core::resolve_real_user_home(),
            path: std::env::var_os("PATH"),
        }
    }

    /// Every executable named `binary_name` on [`Self::path`], in order.
    fn which_all(&self, binary_name: &str) -> Vec<PathBuf> {
        let Ok(cwd) = std::env::current_dir() else {
            return Vec::new();
        };
        which::which_in_all(binary_name, self.path.as_ref(), cwd)
            .map(Iterator::collect)
            .unwrap_or_default()
    }
}

fn resolve_preferred_binary_in(binary_name: &str, lookup: &BinaryLookup) -> ResolvedBinary {
    resolve_preferred_binary_ranked(binary_name, lookup, true)
}

/// [`resolve_preferred_binary_in`], ranking Codex candidates by running each
/// with `--version` only when `run_candidates` is set. A caller that must not
/// execute what `lookup` names (a daemon rechecking a record an agent could
/// write) takes the first `codex` on `PATH` instead.
fn resolve_preferred_binary_ranked(
    binary_name: &str,
    lookup: &BinaryLookup,
    run_candidates: bool,
) -> ResolvedBinary {
    // 1. Explicit environment variable override takes highest priority.
    if let Some(value) = &lookup.override_value {
        let value = value.to_string_lossy();
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            let expanded = expand_tilde(trimmed, lookup.home.as_deref());
            return ResolvedBinary {
                path: expanded.to_string_lossy().to_string(),
                source: ResolvedBinarySource::EnvOverride,
            };
        }
    }

    // 2. Check user-preferred directories FIRST (e.g., ~/.local/bin, ~/.cargo/bin).
    //    This ensures locally-installed binaries are preferred over Nix devshell
    //    versions even when the Nix binary is on PATH.
    if let Some(home) = &lookup.home {
        for candidate_dir in preferred_user_bin_dirs(home) {
            let candidate = candidate_dir.join(binary_name);
            if is_executable_candidate(&candidate) {
                return ResolvedBinary {
                    path: candidate.to_string_lossy().to_string(),
                    source: ResolvedBinarySource::UserPreferred,
                };
            }

            // Best-effort Windows support: allow `.exe` suffix in preferred dirs.
            #[cfg(windows)]
            {
                let candidate_exe = candidate.with_extension("exe");
                if is_executable_candidate(&candidate_exe) {
                    return ResolvedBinary {
                        path: candidate_exe.to_string_lossy().to_string(),
                        source: ResolvedBinarySource::UserPreferred,
                    };
                }
            }
        }
    }

    // 3. For Codex specifically, do version-aware PATH resolution to pick the
    //    highest version available (preferring non-Nix binaries when available).
    if run_candidates && binary_name.eq_ignore_ascii_case("codex") {
        if let Some(path) = resolve_latest_codex_on_path(binary_name, lookup) {
            return ResolvedBinary {
                path,
                source: ResolvedBinarySource::Path,
            };
        }
    }

    // 4. Fall back to standard PATH lookup.
    let binary_path = lookup
        .which_all(binary_name)
        .into_iter()
        .next()
        .and_then(|p| p.to_str().map(|s| s.to_string()));
    if let Some(path) = binary_path {
        return ResolvedBinary {
            path,
            source: ResolvedBinarySource::Path,
        };
    }

    ResolvedBinary {
        path: binary_name.to_string(),
        source: ResolvedBinarySource::Fallback,
    }
}

/// Build the `Command` that launches a resolved agent CLI, node-wrapping npm
/// JavaScript entry points.
///
/// EVERY agent in this crate must spawn (and version-probe) its CLI through
/// this helper instead of `Command::new(&self.binary_path)`, because several
/// agent CLIs ship ONLY as npm packages — gemini (`@google/gemini-cli`), qwen
/// (`@qwen-code/qwen-code`), copilot (`@github/copilot`), and claude-code when
/// installed via `npm i -g` — and an npm package has no native executable on
/// Windows. All npm links there are launcher shims under `node_modules/.bin/`:
/// an extension-less `#!/bin/sh` script plus `.cmd` / `.ps1` wrappers.
///
/// Spawning the `.cmd` wrapper is NOT a viable substitute. Rust's fix for
/// CVE-2024-24576 ("BatBadBut") routes `.bat`/`.cmd` programs through
/// `cmd.exe` with strict quoting, and rejects any argument containing CR or LF
/// with `InvalidInput("batch file arguments are invalid")`. Agent prompts
/// routinely contain newlines, so every such launch fails at spawn time with
/// `Failed to spawn agent process: batch file arguments are invalid`.
/// See https://blog.rust-lang.org/2024/04/09/cve-2024-24576.html.
///
/// We therefore run `node <js-entry>` — exactly what the shim itself execs —
/// which has no argument restrictions. Non-npm paths are returned untouched, so
/// native agents (codex, goose, opencode, grok, cursor) are unaffected.
pub(crate) fn agent_command(binary_path: &str) -> Command {
    match node_wrap_target(Path::new(binary_path)) {
        Some(launch) => {
            let mut cmd = Command::new(launch.node);
            cmd.arg(launch.js_entry);
            cmd
        }
        None => Command::new(binary_path),
    }
}

/// A node-wrapped agent launch: the `node` executable to spawn plus the
/// JavaScript entry handed to it as the first argument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeLaunch {
    /// The `node` executable to spawn. Either the interpreter a launcher shim
    /// names explicitly, or the bare name `node` (resolved from `PATH` at spawn
    /// time) when the shim leaves it implicit.
    pub node: PathBuf,
    /// The JavaScript entry `node` must run.
    pub js_entry: PathBuf,
}

impl NodeLaunch {
    /// The program plus argument prefix this launch expands to, as strings —
    /// the shape a `Command`-style API (or a PTY spawn) consumes.
    pub fn program_and_prefix_args(&self) -> (String, Vec<String>) {
        (
            self.node.to_string_lossy().into_owned(),
            vec![self.js_entry.to_string_lossy().into_owned()],
        )
    }
}

/// Resolve a command word — a bare name such as `gemini`, or an explicit path —
/// to the node-wrapped launch it actually needs, or `None` when it is already
/// directly spawnable.
///
/// This is the shared entry point for launch channels that start from a NAME
/// rather than from an already-resolved [`resolve_preferred_binary`] path: the
/// `ah agent record` recorder is handed `<command> <args…>` on its own command
/// line and must reach the same launchable program that `ah agent start` does.
///
/// `path` is the `PATH` the CHILD will run with. The recorder applies `--env`
/// overrides to its PTY child (the version matrices pin a build by prepending a
/// directory that way), so resolving against the caller's own `PATH` would pin
/// the wrong binary. `None` means "use this process's `PATH`".
///
/// Returning `None` for everything it does not positively recognize is
/// deliberate: the caller then spawns exactly what it was given, so this can
/// only ever turn an unspawnable shim into a working launch, never redirect a
/// working one.
pub fn node_launch_for_command(command: &str, path: Option<&OsStr>) -> Option<NodeLaunch> {
    node_wrap_target(&resolve_command_path(command, path)?)
}

/// [`resolve_command_path`], public for the recorder, which asks whether the
/// command it was handed is the agent or `ah` itself.
pub fn resolve_command_path_in(command: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    resolve_command_path(command, path)
}

/// Resolve a command word to a filesystem path the way the spawning OS would.
///
/// A word containing a separator is already a path and is used verbatim. A bare
/// name goes through `which`, which honours Windows `PATHEXT` — the whole point
/// here, because the agents installed only as `<name>.cmd` are invisible to a
/// plain exact-filename `PATH` scan (notably MSYS/git-bash `sh`).
fn resolve_command_path(command: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let as_path = Path::new(command);
    if as_path.components().count() > 1 {
        return Some(as_path.to_path_buf());
    }
    match path {
        Some(path) => which::which_in(command, Some(path), std::env::current_dir().ok()?).ok(),
        None => which::which(command).ok(),
    }
}

/// The `node` launch `binary_path` really performs, or `None` when the path is a
/// normal native executable that must be spawned directly.
///
/// Recognizes three shapes:
///
/// 1. The JS entry itself (`.js` / `.mjs` / `.cjs`) — what the version matrix
///    pins through `AH_<TOOL>_BINARY`, and what a user gets by pointing the
///    override at `node_modules/<pkg>/<bin>` directly.
/// 2. An npm launcher shim under a `node_modules/.bin/` directory — what
///    `which::which` resolves to on a machine with an npm-installed agent. The
///    shim (`.cmd`, `.ps1`, or the extension-less `sh` script) always names its
///    JS target as a quoted path relative to the shim's own directory
///    (`"%dp0%\..\<pkg>\<entry>.js"` / `"$basedir/../<pkg>/<entry>.js"`), so we
///    read it back out and verify the file exists before trusting it. The
///    interpreter is left implicit (`%_prog%` / `exec node`), so it falls back
///    to `node` from `PATH`.
/// 3. A Windows batch launcher (`.cmd` / `.bat`) ANYWHERE that names BOTH an
///    interpreter and its JS entry — e.g. the DIY toolchain's
///    `call "…\node.exe" "…\@google\gemini-cli\bundle\gemini.js" %*`, which is
///    how gemini and qwen are installed on a Windows dev box (no extension-less
///    sibling exists, so `sh` cannot launch them at all). A batch file is never
///    directly launchable — it is not a PE, so `CreateProcessW` silently
///    re-enters through `%COMSPEC% /c`; MSYS `sh` ignores `PATHEXT` and cannot
///    find it; and Rust's CVE-2024-24576 mitigation rejects every argument
///    containing CR or LF — so re-deriving the launch it performs is strictly
///    better than launching it as-is. Requiring the batch file to name its
///    interpreter keeps that reinterpretation faithful: a batch file that does
///    anything more interesting than "run this JS with this node" does not
///    match and is left alone.
///
/// Anything we cannot positively resolve falls through to `None`, i.e. the
/// previous behaviour of spawning the path as-is — never a hard failure.
fn node_wrap_target(binary_path: &Path) -> Option<NodeLaunch> {
    let extension = binary_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if matches!(extension.as_str(), "js" | "mjs" | "cjs") {
        return binary_path.is_file().then(|| NodeLaunch {
            node: PathBuf::from("node"),
            js_entry: binary_path.to_path_buf(),
        });
    }

    let shim_dir = binary_path.parent()?;
    // Only shims npm itself generated live in a `node_modules/.bin` directory;
    // that ancestry is what lets us trust a shim that leaves its interpreter
    // implicit, and what keeps us from parsing unrelated extension-less scripts.
    let npm_shim_dir = shim_dir.file_name() == Some(OsStr::new(".bin"))
        && shim_dir.parent().and_then(Path::file_name) == Some(OsStr::new("node_modules"));
    let parseable = if npm_shim_dir {
        matches!(extension.as_str(), "cmd" | "bat" | "ps1" | "")
    } else {
        // Outside `node_modules/.bin` only batch files qualify — see shape 3.
        matches!(extension.as_str(), "cmd" | "bat")
    };
    if !parseable {
        return None;
    }

    let shim = std::fs::read_to_string(binary_path).ok()?;
    let (node, js_entry) = node_launch_in_shim(&shim, shim_dir)?;
    let node = match node {
        Some(node) => node,
        // npm's own shims exec `node` from `PATH` (`%_prog%` / `exec node`), so
        // an unnamed interpreter is expected there and preserves the historical
        // `Command::new("node")` behaviour. A batch file elsewhere that never
        // names one is not a shim we understand.
        None if npm_shim_dir => PathBuf::from("node"),
        None => return None,
    };
    Some(NodeLaunch { node, js_entry })
}

/// Extract `(interpreter, js-entry)` from a launcher shim, resolved against the
/// shim's own directory. The interpreter is `None` when the shim leaves it
/// implicit. Returns `None` unless the JS entry actually exists on disk, so a
/// shim shape we do not understand degrades to "spawn the path as-is".
fn node_launch_in_shim(shim: &str, shim_dir: &Path) -> Option<(Option<PathBuf>, PathBuf)> {
    let mut node: Option<PathBuf> = None;
    let mut js_entry: Option<PathBuf> = None;

    for quoted in shim.split('"').skip(1).step_by(2) {
        let Some(resolved) = resolve_shim_path_token(quoted, shim_dir) else {
            continue;
        };
        if is_javascript_entry(&resolved) {
            js_entry.get_or_insert(resolved);
        } else if node.is_none() && is_node_interpreter(&resolved) {
            node = Some(resolved);
        }
    }

    js_entry.map(|js_entry| (node, js_entry))
}

/// Resolve one quoted token of a launcher shim to an existing file, or `None`.
fn resolve_shim_path_token(quoted: &str, shim_dir: &Path) -> Option<PathBuf> {
    // Both npm shim flavours anchor their target at the shim's own directory:
    // cmd.exe expands `%dp0%` to it (with a trailing separator), the `sh` shim
    // assigns it to `$basedir`. Every other token is taken as written, so an
    // absolute path (what the DIY toolchain shims emit) survives intact and a
    // leftover cmd.exe variable such as `%_prog%` simply fails to exist.
    let token = ["%dp0%", "%~dp0", "$basedir"]
        .iter()
        .find_map(|prefix| quoted.strip_prefix(prefix))
        .map(|rest| rest.trim_start_matches(['\\', '/']))
        .unwrap_or(quoted);
    if token.is_empty() {
        return None;
    }
    let candidate = shim_dir.join(token.replace('\\', "/"));
    candidate.is_file().then_some(candidate)
}

fn is_javascript_entry(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "js" | "mjs" | "cjs"))
}

fn is_node_interpreter(path: &Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("node"))
}

fn resolve_latest_codex_on_path(binary_name: &str, lookup: &BinaryLookup) -> Option<String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    for candidate in lookup.which_all(binary_name) {
        if seen.insert(candidate.clone()) {
            candidates.push(candidate);
        }
    }

    if candidates.is_empty() {
        return None;
    }

    if candidates.len() == 1 {
        return Some(candidates[0].to_string_lossy().to_string());
    }

    // Prefer locally-installed binaries (non-Nix) over Nix devshell binaries when available.
    // This allows developers to use their own installed versions (e.g., from npm/homebrew)
    // rather than being forced to use the potentially older Nix-pinned version.
    // The AH_CODEX_BINARY env var can still be used for explicit overrides.
    if let Some(best_local_idx) = select_best_version_index(&candidates, |p| !is_nix_store_path(p))
    {
        return Some(candidates[best_local_idx].to_string_lossy().to_string());
    }
    if let Some(first_local_idx) = first_matching_index(&candidates, |p| !is_nix_store_path(p)) {
        return Some(candidates[first_local_idx].to_string_lossy().to_string());
    }

    // Among Nix-store candidates, prefer the Agent Harbor pinned build
    // (path contains the `-ah` suffix on the package name) over generic
    // nixpkgs builds. The AH-pinned codex is the version the rest of the
    // stack (e.g. llm-api-proxy) is tested against, so picking a newer
    // Nix-profile codex from elsewhere on PATH would silently break
    // protocol compatibility. The AH_CODEX_BINARY env var still wins.
    if let Some(idx) = first_matching_index(&candidates, is_ah_pinned_nix_path) {
        return Some(candidates[idx].to_string_lossy().to_string());
    }

    // Otherwise use the first PATH entry (matching `which` semantics).
    // The previous behaviour of "highest version among all Nix candidates"
    // overrode the user's PATH ordering and broke pinned dev-shell setups.
    Some(candidates[0].to_string_lossy().to_string())
}

fn is_ah_pinned_nix_path(path: &Path) -> bool {
    // Profile entries (e.g. `~/.nix-profile/bin/codex`) are symlinks into
    // /nix/store; resolve them so we can inspect the package name segment.
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy();
    // Match the Nix store package name segment (e.g. ".../nix/store/HASH-codex-rs-0.118.0-ah/bin/codex").
    s.contains("/nix/store/") && s.contains("-ah/")
}

fn is_nix_store_path(path: &Path) -> bool {
    // Resolve symlinks so we don't classify nix-profile entries as non-Nix.
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    resolved.to_string_lossy().contains("/nix/store/")
}

fn first_matching_index<F>(candidates: &[PathBuf], mut predicate: F) -> Option<usize>
where
    F: FnMut(&Path) -> bool,
{
    candidates.iter().position(|candidate| predicate(candidate))
}

fn select_best_version_index<F>(candidates: &[PathBuf], mut predicate: F) -> Option<usize>
where
    F: FnMut(&Path) -> bool,
{
    let mut best: Option<((u64, u64, u64), usize)> = None;

    for (index, candidate) in candidates.iter().enumerate() {
        if !predicate(candidate) {
            continue;
        }

        let Some(version) = read_semver_triplet(candidate) else {
            continue;
        };

        let should_replace = match best {
            None => true,
            Some((best_version, best_index)) => {
                version > best_version || (version == best_version && index < best_index)
            }
        };
        if should_replace {
            best = Some((version, index));
        }
    }

    best.map(|(_, index)| index)
}

/// How long a candidate's `--version` may take while choosing among several
/// installed binaries. The version only ranks candidates, so a slow one is not
/// waited on for long: a native build answers in milliseconds and an npm shim
/// in a second or two on a cold cache.
const RESOLUTION_VERSION_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn read_semver_triplet(binary_path: &Path) -> Option<(u64, u64, u64)> {
    read_semver_triplet_within(binary_path, RESOLUTION_VERSION_PROBE_TIMEOUT)
}

/// The `X.Y.Z` a candidate's `--version` reports, or `None` when its version is
/// unknown.
///
/// The probe is bounded by `timeout` and killed, with its process group, when
/// it does not answer ([`ah_proc_contain::bounded_output::output_within`]):
/// an unbounded probe of a binary whose `--version` never returns (observed
/// with a Homebrew `codex`) hung every launch that resolved it. A candidate
/// whose probe fails or times out is ranked as "version unknown" — resolution
/// does not stop on it — and a warning names the binary and the reason, so
/// the hung install is visible rather than silently skipped.
fn read_semver_triplet_within(
    binary_path: &Path,
    timeout: std::time::Duration,
) -> Option<(u64, u64, u64)> {
    let mut command = std::process::Command::new(binary_path);
    command.arg("--version");
    let output = match ah_proc_contain::bounded_output::output_within(command, timeout) {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!(
                component = "ah-agents",
                operation = "binary_resolution_version_probe",
                binary = %binary_path.display(),
                timeout_secs = timeout.as_secs_f64(),
                "`{} --version` gave no answer ({error}); ranking the candidate as version unknown",
                binary_path.display()
            );
            return None;
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let version_output = if !stdout.trim().is_empty() {
        stdout.as_ref()
    } else {
        stderr.as_ref()
    };

    let version_regex = regex::Regex::new(r"(\d+)\.(\d+)\.(\d+)").ok()?;
    let captures = version_regex.captures(version_output)?;

    let major = captures.get(1)?.as_str().parse().ok()?;
    let minor = captures.get(2)?.as_str().parse().ok()?;
    let patch = captures.get(3)?.as_str().parse().ok()?;

    Some((major, minor, patch))
}

fn preferred_user_bin_dirs(home: &Path) -> Vec<PathBuf> {
    // Ordered by typical install precedence.
    vec![
        home.join(".local").join("bin"),
        home.join(".cargo").join("bin"),
        // npm global prefix (when configured to be user-local)
        home.join(".npm-global").join("bin"),
        // pnpm global bin directory
        home.join(".local").join("share").join("pnpm"),
        home.join("bin"),
    ]
}

fn expand_tilde(value: &str, home: Option<&Path>) -> PathBuf {
    if value == "~" {
        if let Some(home) = home {
            return home.to_path_buf();
        }
    }

    if let Some(stripped) = value.strip_prefix("~/") {
        if let Some(home) = home {
            return home.join(stripped);
        }
    }

    PathBuf::from(value)
}

fn is_executable_candidate(path: &Path) -> bool {
    if !path.exists() || !path.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            // Any execute bit set.
            return meta.permissions().mode() & 0o111 != 0;
        }
        false
    }

    #[cfg(not(unix))]
    {
        true
    }
}

/// How a launch of one agent finds its executable: the name it looks for, the
/// override variable it honours and how, and whether it searches the
/// user-preferred directories before `PATH` (`specs/Live-Upgrades.md`
/// § Detecting a pending upgrade). Every executor resolves through
/// [`resolve_agent_binary`], so this table is what a launch does, and a
/// daemon can ask what a new launch would resolve now
/// ([`resolve_launch_executable`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchResolution {
    pub binary: &'static str,
    pub override_env_var: &'static str,
    /// The override is taken as written: not trimmed, not tilde-expanded, and
    /// set even when empty (Antigravity's launch).
    pub override_verbatim: bool,
    pub user_preferred_dirs: bool,
    /// Other names looked up on `PATH` when nothing else resolves (OpenCode's
    /// dev-shell alias `opencode-local`).
    pub fallback_names: &'static [&'static str],
}

/// The [`LaunchResolution`] of `agent`, or `None` for an agent that is not
/// launched from a local executable (the cloud agents, ACP, the GUI apps).
pub fn launch_resolution(agent: ah_domain_types::AgentSoftware) -> Option<LaunchResolution> {
    use ah_domain_types::AgentSoftware;

    let preferred = |binary, override_env_var| LaunchResolution {
        binary,
        override_env_var,
        override_verbatim: false,
        user_preferred_dirs: true,
        fallback_names: &[],
    };
    Some(match agent {
        AgentSoftware::Claude => preferred("claude", "AH_CLAUDE_BINARY"),
        AgentSoftware::Codex => preferred("codex", "AH_CODEX_BINARY"),
        AgentSoftware::Gemini => preferred("gemini", "AH_GEMINI_BINARY"),
        AgentSoftware::Copilot => preferred("copilot", "AH_COPILOT_BINARY"),
        AgentSoftware::CursorCli => preferred("cursor-agent", "AH_CURSOR_BINARY"),
        AgentSoftware::Goose => preferred("goose", "AH_GOOSE_BINARY"),
        AgentSoftware::Qwen => preferred("qwen", "AH_QWEN_BINARY"),
        AgentSoftware::Grok => preferred("grok", "AH_GROK_BINARY"),
        AgentSoftware::Amp => preferred("amp", "AH_AMP_BINARY"),
        AgentSoftware::Opencode => LaunchResolution {
            fallback_names: &["opencode-local"],
            ..preferred("opencode", "AH_OPENCODE_BINARY")
        },
        AgentSoftware::Muse => preferred(
            crate::muse::MUSE_BINARY,
            crate::muse::MUSE_BINARY_OVERRIDE_ENV,
        ),
        // `AH_AGY_BINARY` names agy for its OAuth client only
        // (`antigravity::agy_binary_for_oauth`), not for the launch.
        AgentSoftware::AntiGravity => LaunchResolution {
            binary: "agy",
            override_env_var: "AH_ANTIGRAVITY_BINARY",
            override_verbatim: true,
            user_preferred_dirs: false,
            fallback_names: &[],
        },
        AgentSoftware::Acp
        | AgentSoftware::CloudCodex
        | AgentSoftware::CloudCopilot
        | AgentSoftware::CloudCursor
        | AgentSoftware::CloudJules
        | AgentSoftware::Antigravity
        | AgentSoftware::Cursor => return None,
    })
}

/// What `resolution` resolves from `lookup`.
fn resolve_with(
    resolution: &LaunchResolution,
    lookup: BinaryLookup,
    run_candidates: bool,
) -> ResolvedBinary {
    if resolution.override_verbatim {
        if let Some(value) = &lookup.override_value {
            return ResolvedBinary {
                path: value.to_string_lossy().into_owned(),
                source: ResolvedBinarySource::EnvOverride,
            };
        }
    }
    let lookup = BinaryLookup {
        override_value: lookup.override_value.filter(|_| !resolution.override_verbatim),
        home: lookup.home.filter(|_| resolution.user_preferred_dirs),
        path: lookup.path,
    };
    let resolved = resolve_preferred_binary_ranked(resolution.binary, &lookup, run_candidates);
    if resolved.source != ResolvedBinarySource::Fallback {
        return resolved;
    }
    resolution
        .fallback_names
        .iter()
        .find_map(|name| lookup.which_all(name).into_iter().next())
        .and_then(|path| path.to_str().map(str::to_string))
        .map_or(resolved, |path| ResolvedBinary {
            path,
            source: ResolvedBinarySource::Path,
        })
}

/// The executable a launch of `agent` resolves from this process's
/// environment. Every executor resolves through this, so its result is what
/// [`resolve_launch_executable`] recomputes later. An agent without a
/// [`LaunchResolution`] falls back to its command name.
pub(crate) fn resolve_agent_binary(agent: ah_domain_types::AgentSoftware) -> ResolvedBinary {
    match launch_resolution(agent) {
        Some(resolution) => resolve_with(
            &resolution,
            BinaryLookup::of_process(resolution.override_env_var),
            true,
        ),
        None => ResolvedBinary {
            path: agent.cli_arg().to_string(),
            source: ResolvedBinarySource::Fallback,
        },
    }
}

/// What a launch with `resolution` resolves from the given inputs instead of
/// this process's environment: the override variable's value, the real user
/// home and the `PATH`, as a session's launch had them. `None` when nothing
/// is found: the bare name a launch would fall back to is not an executable
/// anyone installed, and neither is the empty path an empty verbatim
/// override names (the launch then fails to start).
pub fn resolve_launch_executable(
    resolution: &LaunchResolution,
    override_value: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    path: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    resolved_executable(resolve_with(
        resolution,
        BinaryLookup {
            override_value,
            home,
            path,
        },
        true,
    ))
}

/// [`resolve_launch_executable`] without executing anything it finds: Codex's
/// newest-of-several choice, which runs each candidate, becomes the first
/// `codex` on `PATH` (`specs/Live-Upgrades.md` § Detecting a pending upgrade,
/// the security requirement: a daemon's recheck runs nothing a record names).
pub fn resolve_launch_executable_without_running(
    resolution: &LaunchResolution,
    override_value: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    path: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    resolved_executable(resolve_with(
        resolution,
        BinaryLookup {
            override_value,
            home,
            path,
        },
        false,
    ))
}

/// Every executable named `resolution`'s binary on `path`, in `PATH` order,
/// found without running any: the candidates a launch that ranks them
/// (Codex) chooses among.
pub fn path_candidates_without_running(
    resolution: &LaunchResolution,
    path: Option<std::ffi::OsString>,
) -> Vec<PathBuf> {
    BinaryLookup {
        override_value: None,
        home: None,
        path,
    }
    .which_all(resolution.binary)
}

/// Whether a launch with `resolution` chooses among several `PATH` candidates
/// by running them (Codex's newest-of-several), so that a check that runs
/// nothing cannot tell which one it would choose.
pub fn ranks_path_candidates_by_running(resolution: &LaunchResolution) -> bool {
    resolution.binary.eq_ignore_ascii_case("codex")
}

/// The executable a resolution found, or `None` when it fell back to a bare
/// name or names the empty path.
fn resolved_executable(resolved: ResolvedBinary) -> Option<PathBuf> {
    match resolved.source {
        ResolvedBinarySource::Fallback => None,
        _ if resolved.path.is_empty() => None,
        _ => Some(PathBuf::from(resolved.path)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::SystemTime;
    use tempfile::TempDir;

    #[cfg(unix)]
    fn write_probe_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        ah_test_process_tree::write_executable(&path, body).expect("write script");
        path
    }

    /// A binary that answers `--version` is read normally.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn version_probe_reads_a_responsive_binary() {
        let dir = TempDir::new().expect("tempdir");
        let bin = write_probe_script(dir.path(), "mytool", "#!/bin/sh\necho 'mytool 4.5.6'\n");
        assert_eq!(read_semver_triplet(&bin), Some((4, 5, 6)));
    }

    /// Regression: a binary that hangs on `--version` must not hang the probe.
    /// It is killed at the timeout and treated as "version unknown", and the
    /// probe returns promptly rather than waiting forever. Uses `exec` so the
    /// killed child is the `sleep` itself, leaving no orphan.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn version_probe_times_out_on_a_hanging_binary_instead_of_blocking() {
        let dir = TempDir::new().expect("tempdir");
        let bin = write_probe_script(dir.path(), "hang", "#!/bin/sh\nexec sleep 30\n");
        let start = std::time::Instant::now();
        let result = read_semver_triplet_within(&bin, std::time::Duration::from_millis(200));
        let elapsed = start.elapsed();
        assert_eq!(
            result, None,
            "a hanging probe must be treated as version-unknown"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "the probe must return soon after its timeout, took {elapsed:?}"
        );
    }

    /// A binary that cannot be spawned is simply "version unknown", not a panic.
    #[test]
    #[serial_test::parallel(env)]
    fn version_probe_reports_unknown_for_a_missing_binary() {
        assert_eq!(
            read_semver_triplet(Path::new("/nonexistent/ah-no-such-binary")),
            None
        );
    }

    /// What a new launch resolves, from given inputs: the user-preferred
    /// directory before `PATH`, the override before both, and nothing when no
    /// executable exists; Antigravity skips the preferred directories.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn launch_resolution_from_given_inputs() {
        use ah_domain_types::AgentSoftware;

        let home = TempDir::new().expect("home");
        let on_path = TempDir::new().expect("path dir");
        let preferred = home.path().join(".local/bin");
        std::fs::create_dir_all(&preferred).unwrap();
        let path_claude = write_probe_script(on_path.path(), "claude", "#!/bin/sh\n");
        let path = || Some(on_path.path().as_os_str().to_os_string());
        let claude = launch_resolution(AgentSoftware::Claude).unwrap();
        assert_eq!(claude.override_env_var, "AH_CLAUDE_BINARY");

        assert_eq!(
            resolve_launch_executable(&claude, None, Some(home.path().to_path_buf()), path()),
            Some(path_claude.clone())
        );
        let preferred_claude = write_probe_script(&preferred, "claude", "#!/bin/sh\n");
        assert_eq!(
            resolve_launch_executable(&claude, None, Some(home.path().to_path_buf()), path()),
            Some(preferred_claude)
        );
        assert_eq!(
            resolve_launch_executable(
                &claude,
                Some("/opt/pinned/claude".into()),
                Some(home.path().to_path_buf()),
                path()
            ),
            Some(PathBuf::from("/opt/pinned/claude"))
        );
        let gemini = launch_resolution(AgentSoftware::Gemini).unwrap();
        assert_eq!(
            resolve_launch_executable(&gemini, None, Some(home.path().to_path_buf()), path()),
            None,
            "nothing installed resolves to nothing, not the bare name"
        );

        let agy = launch_resolution(AgentSoftware::AntiGravity).unwrap();
        write_probe_script(&preferred, "agy", "#!/bin/sh\n");
        let path_agy = write_probe_script(on_path.path(), "agy", "#!/bin/sh\n");
        assert_eq!(
            resolve_launch_executable(&agy, None, Some(home.path().to_path_buf()), path()),
            Some(path_agy)
        );
        // Its launch reads `AH_ANTIGRAVITY_BINARY` as written: untrimmed, and
        // set even when empty.
        assert_eq!(agy.override_env_var, "AH_ANTIGRAVITY_BINARY");
        assert_eq!(
            resolve_launch_executable(&agy, Some(" ~/agy ".into()), None, path()),
            Some(PathBuf::from(" ~/agy "))
        );
        assert_eq!(
            resolve_launch_executable(&agy, Some("".into()), None, path()),
            None,
            "an empty override names nothing a launch could run"
        );

        // OpenCode falls back to its dev-shell alias.
        let opencode = launch_resolution(AgentSoftware::Opencode).unwrap();
        let alias = write_probe_script(on_path.path(), "opencode-local", "#!/bin/sh\n");
        assert_eq!(
            resolve_launch_executable(&opencode, None, None, path()),
            Some(alias)
        );
        assert_eq!(launch_resolution(AgentSoftware::CloudCodex), None);
    }

    fn create_test_log(test_name: &str) -> (std::fs::File, PathBuf) {
        let mut dir = std::env::temp_dir();
        dir.push("ah_agents_test_logs");
        std::fs::create_dir_all(&dir).expect("create log directory");

        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        let file_name = format!(
            "{}_{}_{}.log",
            test_name,
            std::process::id(),
            timestamp.as_nanos()
        );
        dir.push(file_name);
        let file = std::fs::File::create(&dir).expect("create log file");
        (file, dir)
    }

    fn format_log_hint(log_path: &Path, log: &mut std::fs::File) -> String {
        let _ = log.flush();
        let size = std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0);
        format!("{} ({} bytes)", log_path.display(), size)
    }

    #[cfg(unix)]
    fn write_executable(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        ah_test_process_tree::write_executable(path, "#!/bin/sh\nexit 0\n").expect("write stub");
    }

    #[cfg(unix)]
    fn write_codex_executable(path: &Path, version: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }

        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"codex-cli {}\"\n  exit 0\nfi\nexit 0\n",
            version
        );
        ah_test_process_tree::write_executable(path, script).expect("write codex stub");
        warm_up_stub(path);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn uses_env_override_and_expands_tilde() {
        let (mut log, log_path) = create_test_log("uses_env_override_and_expands_tilde");

        let home = TempDir::new().expect("temp home");
        let lookup = BinaryLookup {
            override_value: Some("~/bin/codex-custom".into()),
            home: Some(home.path().to_path_buf()),
            path: None,
        };

        let resolved = resolve_preferred_binary_in("codex", &lookup);
        writeln!(log, "Resolved: {:?}", resolved).ok();

        let expected = home.path().join("bin").join("codex-custom");
        assert_eq!(
            std::path::Path::new(&resolved.path),
            expected.as_path(),
            "expected tilde expansion; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::EnvOverride,
            "expected EnvOverride source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn codex_prefers_highest_version_on_path() {
        let (mut log, log_path) = create_test_log("codex_prefers_highest_version_on_path");

        let home = TempDir::new().expect("temp home");

        let old_dir = TempDir::new().expect("old path dir");
        let old_codex = old_dir.path().join("codex");
        write_codex_executable(&old_codex, "0.64.0");

        let new_dir = TempDir::new().expect("new path dir");
        let new_codex = new_dir.path().join("codex");
        write_codex_executable(&new_codex, "0.98.0");

        // Intentionally put the older Codex first in PATH to verify version-based
        // selection rather than first-hit ordering.
        let joined = std::env::join_paths([old_dir.path(), new_dir.path()]).expect("join PATH");
        let lookup = BinaryLookup {
            override_value: None,
            home: Some(home.path().to_path_buf()),
            path: Some(joined),
        };

        let resolved = resolve_preferred_binary_in("codex", &lookup);
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            new_codex.to_string_lossy().to_string(),
            "expected highest Codex version on PATH; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::Path,
            "expected Path source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn codex_prefers_user_local_bin_over_nix_store() {
        let (mut log, log_path) = create_test_log("codex_prefers_user_local_bin_over_nix_store");

        let home = TempDir::new().expect("temp home");

        // Put a codex in the user-preferred directory (~/.local/bin)
        let local_bin = home.path().join(".local").join("bin");
        let local_codex = local_bin.join("codex");
        write_codex_executable(&local_codex, "0.98.0");

        let nix_root = TempDir::new().expect("nix path root");
        let nix_bin = nix_root.path().join("nix").join("store").join("codex-rs").join("bin");
        let nix_codex = nix_bin.join("codex");
        write_codex_executable(&nix_codex, "0.64.0");

        // Only nix Codex is on PATH; local install is in user-preferred dir.
        let joined = std::env::join_paths([&nix_bin]).expect("join PATH");
        let lookup = BinaryLookup {
            override_value: None,
            home: Some(home.path().to_path_buf()),
            path: Some(joined),
        };

        let resolved = resolve_preferred_binary_in("codex", &lookup);
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            local_codex.to_string_lossy().to_string(),
            "expected user-local Codex over nix-store; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::UserPreferred,
            "expected UserPreferred source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn codex_falls_back_to_nix_store_when_no_local_install() {
        let (mut log, log_path) =
            create_test_log("codex_falls_back_to_nix_store_when_no_local_install");

        let home = TempDir::new().expect("temp home");

        // Only provide a nix-store Codex (no local install).
        let nix_root = TempDir::new().expect("nix path root");
        let nix_bin = nix_root.path().join("nix").join("store").join("codex-rs").join("bin");
        let nix_codex = nix_bin.join("codex");
        write_codex_executable(&nix_codex, "0.64.0");

        let joined = std::env::join_paths([&nix_bin]).expect("join PATH");
        let lookup = BinaryLookup {
            override_value: None,
            home: Some(home.path().to_path_buf()),
            path: Some(joined),
        };

        let resolved = resolve_preferred_binary_in("codex", &lookup);
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            nix_codex.to_string_lossy().to_string(),
            "expected Nix-store Codex when no local install; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::Path,
            "expected Path source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn falls_back_to_path_when_no_user_candidate() {
        let (mut log, log_path) = create_test_log("falls_back_to_path_when_no_user_candidate");

        let home = TempDir::new().expect("temp home");

        let path_dir = TempDir::new().expect("temp path dir");
        let path_codex = path_dir.path().join("codex");
        write_executable(&path_codex);

        let joined = std::env::join_paths([path_dir.path()]).expect("join PATH");
        let lookup = BinaryLookup {
            override_value: None,
            home: Some(home.path().to_path_buf()),
            path: Some(joined),
        };

        let resolved = resolve_preferred_binary_in("codex", &lookup);
        writeln!(log, "Resolved: {:?}", resolved).ok();

        assert_eq!(
            resolved.path,
            path_codex.to_string_lossy().to_string(),
            "expected PATH-based resolution; log: {}",
            format_log_hint(&log_path, &mut log)
        );
        assert_eq!(
            resolved.source,
            ResolvedBinarySource::Path,
            "expected Path source; log: {}",
            format_log_hint(&log_path, &mut log)
        );
    }

    /// Build a throwaway npm install layout: the package's real JS entry plus
    /// the launcher shims npm links into `node_modules/.bin/`. Mirrors the
    /// gemini / qwen / copilot install layouts the version matrix pins.
    fn write_npm_install(root: &Path, tool: &str, package: &str, entry: &str) -> PathBuf {
        let pkg_dir = package.split('/').fold(root.join("node_modules"), |acc, p| acc.join(p));
        std::fs::create_dir_all(&pkg_dir).expect("create package dir");
        let js_entry = pkg_dir.join(entry);
        std::fs::write(&js_entry, "#!/usr/bin/env node\n").expect("write js entry");

        let bin_dir = root.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin_dir).expect("create .bin");
        // The exec lines npm's `cmd-shim` emits, verbatim.
        let cmd_shim = format!(
            r#"@ECHO off
GOTO start
:find_dp0
SET dp0=%~dp0
EXIT /b
:start
SETLOCAL
CALL :find_dp0

endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & "%_prog%"  "%dp0%\..\{pkg}\{entry}" %*
"#,
            pkg = package.replace('/', "\\"),
        );
        std::fs::write(bin_dir.join(format!("{tool}.cmd")), cmd_shim).expect("write cmd shim");
        let sh_shim = format!(
            r#"#!/bin/sh
basedir=$(dirname "$0")
exec node  "$basedir/../{package}/{entry}" "$@"
"#
        );
        std::fs::write(bin_dir.join(tool), sh_shim).expect("write sh shim");
        js_entry
    }

    /// A `.js` entry (what the version matrix pins through `AH_<TOOL>_BINARY`)
    /// must be node-wrapped rather than spawned directly — nothing can exec a
    /// bare `.js`.
    #[test]
    #[serial_test::parallel(env)]
    fn node_wraps_a_javascript_entry_point() {
        let dir = TempDir::new().expect("tempdir");
        let js_entry =
            write_npm_install(dir.path(), "qwen", "@qwen-code/qwen-code", "cli-entry.js");

        let resolved = node_wrap_target(&js_entry).expect("js entry must node-wrap");
        assert_eq!(resolved.js_entry, js_entry);
        assert_eq!(
            resolved.node,
            PathBuf::from("node"),
            "a bare JS entry must keep resolving `node` from PATH at spawn time",
        );
    }

    /// REGRESSION: an npm launcher shim — what `which::which("qwen")` resolves
    /// to on Windows — must resolve to the package's JS entry. Spawning the
    /// `.cmd` instead makes every prompt containing a newline die at spawn with
    /// `InvalidInput("batch file arguments are invalid")` (Rust's
    /// CVE-2024-24576 mitigation), which is exactly how the per-version qwen /
    /// gemini / copilot agreement cells failed.
    #[test]
    #[serial_test::parallel(env)]
    fn node_wraps_npm_launcher_shims() {
        let dir = TempDir::new().expect("tempdir");
        let js_entry =
            write_npm_install(dir.path(), "qwen", "@qwen-code/qwen-code", "cli-entry.js");
        let bin_dir = dir.path().join("node_modules").join(".bin");

        for shim in ["qwen.cmd", "qwen"] {
            let resolved = node_wrap_target(&bin_dir.join(shim))
                .unwrap_or_else(|| panic!("{shim} must node-wrap"));
            assert_eq!(
                std::fs::canonicalize(&resolved.js_entry).expect("canonicalize resolved"),
                std::fs::canonicalize(&js_entry).expect("canonicalize entry"),
                "{shim} must resolve to the package JS entry",
            );
            assert_eq!(
                resolved.node,
                PathBuf::from("node"),
                "{shim} leaves its interpreter implicit, so `node` must come from PATH",
            );
        }
    }

    /// REGRESSION (Windows DIY toolchain): gemini and qwen are installed ONLY as
    /// `<name>.cmd` launchers in the toolchain's shim directory — there is no
    /// extension-less sibling and no `node_modules/.bin` ancestry. A `.cmd` is
    /// not launchable: `CreateProcessW` has to re-enter through `%COMSPEC% /c`,
    /// MSYS `sh` ignores `PATHEXT` and reports `command not found` (exit 127),
    /// and Rust rejects any argument containing CR/LF. The shim names its
    /// interpreter and JS entry outright, so it must resolve to `node <entry>`.
    #[test]
    #[serial_test::parallel(env)]
    fn node_wraps_a_toolchain_batch_launcher_naming_its_interpreter() {
        let dir = TempDir::new().expect("tempdir");
        let node = dir.path().join("node").join("node.exe");
        std::fs::create_dir_all(node.parent().expect("node dir")).expect("create node dir");
        std::fs::write(&node, "binary").expect("write node stub");
        let js_entry = write_npm_install(
            &dir.path().join("gemini"),
            "gemini",
            "@google/gemini-cli",
            "bundle-gemini.js",
        );

        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        let shim = bin_dir.join("gemini.cmd");
        std::fs::write(
            &shim,
            format!(
                "@echo off\r\ncall \"{}\" \"{}\" %*\r\n",
                node.display(),
                js_entry.display()
            ),
        )
        .expect("write toolchain shim");

        let resolved = node_wrap_target(&shim).expect("toolchain .cmd shim must node-wrap");
        assert_eq!(
            std::fs::canonicalize(&resolved.js_entry).expect("canonicalize resolved"),
            std::fs::canonicalize(&js_entry).expect("canonicalize entry"),
        );
        assert_eq!(
            std::fs::canonicalize(&resolved.node).expect("canonicalize node"),
            std::fs::canonicalize(&node).expect("canonicalize node stub"),
            "the shim's own interpreter must be used, not whatever `node` PATH holds",
        );
    }

    /// A batch launcher outside `node_modules/.bin` that never names an
    /// interpreter is not a shim we understand, so it must be left alone rather
    /// than silently rewritten into a `node` launch.
    #[test]
    #[serial_test::parallel(env)]
    fn batch_launcher_without_an_interpreter_is_not_node_wrapped() {
        let dir = TempDir::new().expect("tempdir");
        let js_entry = dir.path().join("tool.js");
        std::fs::write(&js_entry, "#!/usr/bin/env node\n").expect("write js");

        let shim = dir.path().join("tool.cmd");
        std::fs::write(
            &shim,
            format!(
                "@echo off\r\nsetlocal\r\nmy-runner \"{}\" %*\r\n",
                js_entry.display()
            ),
        )
        .expect("write shim");

        assert!(node_wrap_target(&shim).is_none());
    }

    /// Native agent binaries (codex, goose, opencode, grok, cursor) must be
    /// spawned untouched — the node-wrap is strictly an npm-layout affordance.
    #[test]
    #[serial_test::parallel(env)]
    fn native_binaries_are_not_node_wrapped() {
        let dir = TempDir::new().expect("tempdir");
        let native = dir.path().join(if cfg!(windows) { "codex.exe" } else { "codex" });
        std::fs::write(&native, "binary").expect("write native stub");
        assert!(node_wrap_target(&native).is_none());

        // A batch file whose named target does not exist on disk must be left
        // alone: every token a shim names is verified before it is trusted.
        let stray = dir.path().join("helper.cmd");
        std::fs::write(&stray, "@echo off\r\nnode \"whatever.js\"\r\n").expect("write stray");
        assert!(node_wrap_target(&stray).is_none());
    }

    /// REGRESSION: `node_launch_for_command` must find a `.cmd`-only agent BY
    /// NAME against a caller-supplied PATH — the recorder's channel is a bare
    /// command word plus the PATH its PTY child will run with, and resolving
    /// against the launching process's own PATH would pin the wrong build.
    #[cfg(windows)]
    #[test]
    #[serial_test::parallel(env)]
    fn resolves_a_cmd_only_agent_by_name_against_the_child_path() {
        let dir = TempDir::new().expect("tempdir");
        let node = dir.path().join("node.exe");
        std::fs::write(&node, "binary").expect("write node stub");
        let js_entry = dir.path().join("gemini.js");
        std::fs::write(&js_entry, "#!/usr/bin/env node\n").expect("write js");

        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        std::fs::write(
            bin_dir.join("gemini.cmd"),
            format!(
                "@echo off\r\ncall \"{}\" \"{}\" %*\r\n",
                node.display(),
                js_entry.display()
            ),
        )
        .expect("write toolchain shim");

        // Deliberately NOT on this process's PATH: only the child PATH has it.
        let launch = node_launch_for_command("gemini", Some(bin_dir.as_os_str()))
            .expect("a .cmd-only agent must resolve to a node launch");
        assert_eq!(
            std::fs::canonicalize(&launch.js_entry).expect("canonicalize entry"),
            std::fs::canonicalize(&js_entry).expect("canonicalize expected"),
        );

        let (program, prefix) = launch.program_and_prefix_args();
        assert_eq!(prefix.len(), 1, "node takes exactly the JS entry as prefix");
        assert!(
            program.to_ascii_lowercase().ends_with("node.exe"),
            "unexpected program {program}",
        );
    }

    /// A command that is already a real executable must resolve to `None` so the
    /// caller spawns exactly what it was handed. This is what keeps the recorder
    /// change inert for every native agent, and on Unix generally.
    #[test]
    #[serial_test::parallel(env)]
    fn a_native_executable_command_is_left_untouched() {
        let dir = TempDir::new().expect("tempdir");
        let native = dir.path().join(if cfg!(windows) { "codex.exe" } else { "codex" });
        std::fs::write(&native, "binary").expect("write native stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&native).expect("stat").permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&native, perms).expect("chmod");
        }

        assert!(node_launch_for_command("codex", Some(dir.path().as_os_str())).is_none());
        assert!(
            node_launch_for_command(native.to_str().expect("utf8 path"), None).is_none(),
            "an explicit path must not be re-resolved through PATH either",
        );
    }

    /// A shim shape we cannot parse (or whose target is missing) must degrade to
    /// "spawn the path as-is", never to a hard failure or a bogus node target.
    #[test]
    #[serial_test::parallel(env)]
    fn unparseable_shim_falls_through_to_the_raw_path() {
        let dir = TempDir::new().expect("tempdir");
        let bin_dir = dir.path().join("node_modules").join(".bin");
        std::fs::create_dir_all(&bin_dir).expect("create .bin");

        let mystery = bin_dir.join("mystery.cmd");
        std::fs::write(&mystery, "@echo off\r\nrem nothing quoted here\r\n").expect("write shim");
        assert!(node_wrap_target(&mystery).is_none());

        let dangling = bin_dir.join("dangling.cmd");
        std::fs::write(&dangling, "\"%dp0%\\..\\gone\\missing.js\" %*\r\n")
            .expect("write dangling shim");
        assert!(node_wrap_target(&dangling).is_none());
    }

    /// A `--version` stand-in that never answers: it starts a payload (as an
    /// npm shim would), records the payload's PID in `pid_file` and waits on
    /// it. Any other invocation exits at once.
    #[cfg(unix)]
    fn write_hung_version_executable(path: &Path, pid_file: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  sleep 600 &\n  echo $! > '{}'\n  wait\nfi\nexit 0\n",
            pid_file.display()
        );
        ah_test_process_tree::write_executable(path, script).expect("write hung stub");
        warm_up_stub(path);
    }

    /// Run a freshly written stub once, so the first-exec cost of a new file
    /// is not charged to the bounded `--version` probe that the test is
    /// measuring.
    ///
    /// CAREFUL: EVERY stub a test puts on `PATH` for a version-aware
    /// resolution needs this, not only the one whose probe is meant to hang.
    /// On macOS the first exec of a new file waits for the system to scan it,
    /// and on a loaded host that scan outlasts
    /// [`RESOLUTION_VERSION_PROBE_TIMEOUT`]. When it is the *working* stub
    /// that is scanned, its probe is abandoned too, every candidate is ranked
    /// "version unknown", and
    /// [`resolve_latest_codex_on_path`]'s last resort -- `which` semantics,
    /// the first entry on `PATH` -- returns the HUNG candidate. That is how
    /// `codex_resolution_is_bounded_when_a_candidates_version_probe_hangs`
    /// failed on m3 while the whole suite ran beside it: 11.484 s elapsed,
    /// which is both probes spending their full budget, and the hung stub
    /// resolved in place of the good one. The warm-up was already here for
    /// the hung stub alone; the asymmetry was the bug.
    fn warm_up_stub(path: &Path) {
        let status = std::process::Command::new(path)
            .arg("warm-up")
            .stdin(std::process::Stdio::null())
            .status()
            .expect("run the stub once");
        assert!(status.success(), "the stub's warm-up run failed: {status}");
    }

    #[cfg(unix)]
    fn wait_for_pid_file(pid_file: &Path) -> i32 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            if let Some(pid) = std::fs::read_to_string(pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
            {
                return pid;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the stand-in never started its payload"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn assert_process_gone(pid: i32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        // SAFETY: signal 0 only checks for the process's existence.
        while unsafe { libc::kill(pid, 0) } == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // SAFETY: as above.
        assert!(
            unsafe { libc::kill(pid, 0) } != 0,
            "the hung probe's payload {pid} outlived the probe"
        );
    }

    /// A candidate whose `--version` never answers (a Homebrew `codex` was
    /// observed doing so) must not hang resolution: its probe is killed with
    /// its payload, its version is unknown, and the candidate whose version is
    /// known is chosen.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn codex_resolution_is_bounded_when_a_candidates_version_probe_hangs() {
        let home = TempDir::new().expect("temp home");
        let hung_dir = TempDir::new().expect("hung path dir");
        let pid_file = hung_dir.path().join("payload.pid");
        let hung_codex = hung_dir.path().join("bin").join("codex");
        write_hung_version_executable(&hung_codex, &pid_file);
        let good_dir = TempDir::new().expect("good path dir");
        let good_codex = good_dir.path().join("codex");
        write_codex_executable(&good_codex, "0.98.0");

        let joined = std::env::join_paths([hung_codex.parent().expect("bin dir"), good_dir.path()])
            .expect("join PATH");
        let lookup = BinaryLookup {
            override_value: None,
            home: Some(home.path().to_path_buf()),
            path: Some(joined),
        };

        let started = std::time::Instant::now();
        let resolved = resolve_preferred_binary_in("codex", &lookup);
        let elapsed = started.elapsed();

        assert!(
            elapsed < RESOLUTION_VERSION_PROBE_TIMEOUT + std::time::Duration::from_secs(10),
            "resolution took {elapsed:?} with a hung candidate"
        );
        assert_eq!(resolved.path, good_codex.to_string_lossy());
        assert_eq!(resolved.source, ResolvedBinarySource::Path);
        assert_process_gone(wait_for_pid_file(&pid_file));
    }

    /// The probe itself returns "version unknown" at its limit and kills the
    /// stand-in's payload.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_hung_version_probe_is_unknown_at_its_limit() {
        // The 500 ms limit can kill the stand-in's shell on a loaded host
        // before it has started its payload, and the pid file is then never
        // written. Such an attempt says nothing about the payload, so another
        // stand-in is tried; every attempt makes the probe's own assertions.
        const ATTEMPTS: usize = 5;
        for _ in 0..ATTEMPTS {
            let dir = TempDir::new().expect("tempdir");
            let pid_file = dir.path().join("payload.pid");
            let hung = dir.path().join("codex");
            write_hung_version_executable(&hung, &pid_file);

            let started = std::time::Instant::now();
            let version = read_semver_triplet_within(&hung, std::time::Duration::from_millis(500));
            let elapsed = started.elapsed();

            assert_eq!(version, None);
            assert!(
                elapsed < std::time::Duration::from_secs(10),
                "the probe took {elapsed:?}"
            );
            let recorded = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok());
            if let Some(pid) = recorded {
                assert_process_gone(pid);
                return;
            }
        }
        panic!("in {ATTEMPTS} attempts the probe never let the stand-in start its payload");
    }
}
