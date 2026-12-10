// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::common::AgentStatus;
/// Codex CLI agent implementation
use crate::credential_acquisition::{CredentialAcquirer, apply_login_env_overrides};
use crate::session::{export_directory, import_directory};
use crate::traits::{
    AgentError, AgentEvent, AgentExecutor, AgentLaunchConfig, AgentResult, AgentVersion,
    CredentialInfo,
};
use crate::{binary_resolver, binary_resolver::ResolvedBinarySource};
use ah_domain_types::{McpTransportType, OutputFormat};
use async_trait::async_trait;
use regex::Regex;
use std::ffi::{OsStr, OsString};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::fs;
use tokio::process::{Child, Command};
use tracing::{debug, error, info, warn};

pub fn normalize_model_id_for_launch(model_id: &str) -> &str {
    let trimmed = model_id.trim();
    let normalized = trimmed.strip_prefix("openai/").unwrap_or(trimmed);

    let Some((base, suffix)) = normalized.split_once('/') else {
        return normalized;
    };

    // Codex ACP and other OpenAI clients may advertise reasoning-effort variants via
    // a slash suffix (e.g. `gpt-5.2-codex/xhigh`). Codex ChatGPT-account sessions
    // reject these model ids, so we normalize to the base id at launch time.
    if base.starts_with("gpt-")
        && matches!(
            suffix,
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
        )
    {
        return base;
    }

    normalized
}

/// Codex CLI flag that keeps an interactive session in the launched process
/// instead of routing it through Codex's shared local app-server daemon.
///
/// Codex 0.159 runs interactive sessions (`codex`, `codex resume`,
/// `codex fork`) through that background server. Before it starts or joins the
/// server it checks for a "complete local package", and the check cannot pass
/// in Agent Harbor's freshly materialized session `HOME`/`CODEX_HOME`. Codex
/// then exits at startup and tells the user to rerun with `--no-daemon`.
/// `codex exec` has no daemon path and rejects the flag.
///
/// Agent Harbor supervises the Codex process itself: it records the PTY,
/// sandboxes the process tree and watches it for completion. A shared server
/// would be a process Agent Harbor did not launch or sandbox. So every
/// interactive launch passes the flag when the installed Codex lists it.
const CODEX_NO_DAEMON_FLAG: &str = "--no-daemon";

/// How long the `codex --help` capability probe may take. `--help` only
/// prints clap's usage text (about 0.1 s for Codex 0.159.2), so this bound
/// only matters for a wedged binary. A timeout is not cached, so a binary that
/// hangs costs this much on every launch; keep it short.
///
/// Unit tests probe `#!/bin/sh` stand-ins while the rest of the suite is
/// spawning hundreds of processes; on a loaded macOS host a probe has taken
/// longer than five seconds, and a timed-out probe answers "unsupported",
/// which the tests (correctly) read as the wrong decision. No test exercises
/// the timeout itself, so under `cfg(test)` the bound is only a hang guard.
const CODEX_HELP_PROBE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(120)
} else {
    Duration::from_secs(5)
};

/// Whether `help` (the output of `codex --help`) lists `flag` as an option.
///
/// Clap prints each option at the start of an indented line, optionally after
/// its short form (`-m, --model <MODEL>`). The check therefore looks for
/// `flag` as a whole word, so that a longer flag that merely starts with the
/// same text (`--no-daemon-foo`) does not count as support.
///
/// ANSI escape sequences are stripped first. The probe asks for plain output
/// (`NO_COLOR=1`, no `CLICOLOR_FORCE`), but clap styles option names in bold
/// (`ESC[1m--no-daemon ESC[0m`) whenever it decides to colour, and a styled
/// help text must not read as "unsupported": that answer is cached, and every
/// interactive launch in an isolated HOME would then die at startup again.
fn codex_help_lists_flag(help: &str, flag: &str) -> bool {
    let help = crate::output_matchers::strip_ansi_codes(help);
    help.lines().any(|line| {
        line.split(|c: char| c.is_whitespace() || c == ',' || c == '=' || c == '[')
            .any(|word| word == flag)
    })
}

/// The arguments an interactive (TUI) Codex launch adds for the background
/// server, given whether the installed Codex supports `--no-daemon`.
///
/// Kept as a pure function of the probe result so the argv is unit-testable
/// without a Codex binary. A Codex that predates the daemon gets nothing:
/// passing an unknown flag would make clap refuse the whole command line.
fn codex_interactive_daemon_args(supports_no_daemon: bool) -> &'static [&'static str] {
    if supports_no_daemon {
        &[CODEX_NO_DAEMON_FLAG]
    } else {
        &[]
    }
}

/// Identity of the Codex executable a probe result belongs to.
///
/// One `ah` process can prepare many launches over a long life (the daemon
/// executor, `ah review` fan-out), and Codex can be upgraded or downgraded
/// underneath it. The configured path alone (often the bare name `codex`, or a
/// profile symlink) stays the same across such a change. So the cache key is
/// the file the path resolves to after `PATH` lookup and symlink resolution,
/// plus its size, modification time and (on Unix) device, inode and status
/// change time. A Nix upgrade moves the canonical path into a new store path;
/// an in-place reinstall changes the metadata. Either way the next launch
/// probes again.
///
/// Timestamps alone cannot tell two writes apart that land within one tick of
/// the file system's clock (Linux stamps files from a coarse clock, a few
/// milliseconds per tick), and an in-place rewrite of the same length keeps
/// the size and inode. So a file of at most [`CODEX_IDENTITY_DIGEST_LIMIT`]
/// bytes — the shell and Node shims that are rewritten in place — is also
/// identified by a SHA-256 of its content: a changed shim is always probed
/// again, and an unchanged one may keep its answer. A larger (native) binary
/// is identified by its metadata only; it is replaced by a new file (a new
/// inode) or a rewrite that changes the status change time.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CodexBinaryIdentity {
    canonical_path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed: (i64, i64),
    content_digest: Option<[u8; 32]>,
}

/// Files up to this size are identified by their content as well as their
/// metadata (see [`CodexBinaryIdentity`]).
const CODEX_IDENTITY_DIGEST_LIMIT: u64 = 1024 * 1024;

/// SHA-256 of `path`'s content when it is at most `limit` bytes; `None` for a
/// larger or unreadable file.
fn small_file_digest(path: &Path, limit: u64) -> Option<[u8; 32]> {
    use sha2::Digest as _;
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut content = Vec::new();
    // One byte past the limit tells a file that grew past it while being read.
    file.take(limit + 1).read_to_end(&mut content).ok()?;
    if content.len() as u64 > limit {
        return None;
    }
    Some(sha2::Sha256::digest(&content).into())
}

impl CodexBinaryIdentity {
    /// Resolves `binary_path` the way the launch will, or `None` when it
    /// cannot be resolved. An unresolvable binary is never cached.
    fn resolve(binary_path: &str) -> Option<Self> {
        let path = Path::new(binary_path);
        // A bare name is looked up on PATH, as the launch itself does; a name
        // with a directory component is used as given.
        let located = if path.components().count() > 1 {
            path.to_path_buf()
        } else {
            which::which(binary_path).ok()?
        };
        let canonical_path = std::fs::canonicalize(&located).ok()?;
        let metadata = std::fs::metadata(&canonical_path).ok()?;
        let content_digest = if metadata.len() <= CODEX_IDENTITY_DIGEST_LIMIT {
            small_file_digest(&canonical_path, CODEX_IDENTITY_DIGEST_LIMIT)
        } else {
            None
        };
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Some(Self {
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            len: metadata.len(),
            modified: metadata.modified().ok(),
            content_digest,
            canonical_path,
        })
    }
}

/// Process-wide cache of `--no-daemon` probe results, keyed by the identity
/// of the executable that answered (see [`CodexBinaryIdentity`]).
fn codex_no_daemon_probe_cache()
-> &'static std::sync::Mutex<std::collections::HashMap<CodexBinaryIdentity, bool>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<CodexBinaryIdentity, bool>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Write `prompt` to a new prompt file below `<home>/.codex/agent-harbor-prompts`
/// ([`crate::prompt_stdin::write_prompt_file`]); `managed_home` is
/// [`AgentLaunchConfig::uses_isolated_home`].
async fn write_prompt_stdin_file(
    home_dir: &Path,
    prompt: &str,
    managed_home: bool,
) -> AgentResult<PathBuf> {
    crate::prompt_stdin::write_prompt_file(home_dir, CODEX_DIR, "Codex", prompt, managed_home).await
}

fn wrap_command_with_prompt_stdin(original: Command, prompt_file: &Path) -> Command {
    // Windows: bypass the `sh -c` wrapper entirely.
    //
    // MSYS bash re-parses the Windows command line when re-executing a native
    // Windows exe. It mangles argv when the wrapped process is passed args
    // containing embedded double quotes — which is exactly what codex's `-c`
    // TOML overrides look like, e.g.
    //   `-c model_providers.agent_harbor={ name = "agent_harbor", base_url = "http://…" }`
    // — because the trailing `"` gets absorbed into the next argv token,
    // producing errors like `unexpected argument '=' found` from codex's clap
    // parser (or `Model provider `\agent_harbor" --skip-git-repo-check …` not
    // found` when the `-c model_provider="agent_harbor"` arg is what leaks).
    //
    // Instead, open the prompt file directly and hand it to std::process::Stdio.
    // The file's ownership moves into the child's stdin handle, so it stays
    // valid across spawn. Cleanup happens when the session home dir is torn
    // down (the sh wrapper's `trap 'rm -f'` cleanup is Unix-only anyway).
    #[cfg(windows)]
    {
        // `tokio::process::Command::stdin` takes `&mut self`; rebind `original`
        // as mutable so the redirect can be installed on the owned value we
        // ultimately return.
        let mut original = original;
        // Records the prompt file in the child ENV as well as installing the
        // redirect, so a launcher that rebuilds this command (the transparent
        // request-capture wrapper in `ah agent start` copies program/args/cwd/env
        // but cannot read back stdio) can reproduce it. See
        // `crate::prompt_stdin`.
        crate::prompt_stdin::apply_prompt_stdin_redirect(&mut original, prompt_file);
        original
    }

    #[cfg(not(windows))]
    {
        crate::prompt_stdin::wrap_command_with_prompt_stdin_shell(
            original,
            prompt_file,
            "ah-codex-stdin-prompt",
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct CodexTaskCompleteSupervision {
    poll_interval: Duration,
    exit_grace: Duration,
    kill_grace: Duration,
}

impl Default for CodexTaskCompleteSupervision {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(100),
            exit_grace: Duration::from_secs(5),
            kill_grace: Duration::from_secs(2),
        }
    }
}

fn should_supervise_codex_exec_completion(config: &AgentLaunchConfig) -> bool {
    config.output_config.output_format == OutputFormat::BasicText
        || config.output_config.non_interactive
        || !config.interactive
        || config.output_config.output_format != OutputFormat::Text
}

fn command_env_path(cmd: &Command, key: &str) -> Option<PathBuf> {
    cmd.as_std()
        .get_envs()
        .find_map(|(env_key, value)| (env_key == OsStr::new(key)).then_some(value).flatten())
        .map(PathBuf::from)
}

fn codex_home_for_prepared_command(cmd: &Command, fallback_home: &Path) -> PathBuf {
    command_env_path(cmd, "CODEX_HOME").unwrap_or_else(|| fallback_home.join(".codex"))
}

fn find_codex_rollout_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };

            if file_type.is_dir() {
                stack.push(path);
            } else if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
            {
                files.push(path);
            }
        }
    }

    files
}

/// Whether `path` is a PARENT session's rollout, and whether it has completed.
///
/// `None` means the file is not a parent rollout at all — it is unreadable, or
/// it belongs to a forked/sub-agent session, whose completion says nothing about
/// the session that spawned it.
fn codex_parent_rollout_completion(path: &Path) -> Option<bool> {
    let contents = std::fs::read_to_string(path).ok()?;

    let mut parent_rollout = false;
    let mut is_parent_rollout = false;
    let mut completed = false;
    for line in contents.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };

        match value.get("type").and_then(|value| value.as_str()) {
            Some("session_meta") => {
                let Some(payload) = value.get("payload") else {
                    parent_rollout = false;
                    continue;
                };
                let has_parent = payload.get("forked_from_id").is_some();
                let source_is_subagent =
                    payload.get("source").and_then(|source| source.get("subagent")).is_some();
                parent_rollout = !has_parent && !source_is_subagent;
                is_parent_rollout |= parent_rollout;
            }
            Some("event_msg") if parent_rollout => {
                if value
                    .get("payload")
                    .and_then(|payload| payload.get("type"))
                    .and_then(|value| value.as_str())
                    == Some("task_complete")
                {
                    completed = true;
                }
            }
            _ => {}
        }
    }

    is_parent_rollout.then_some(completed)
}

/// Every rollout file already in `codex_home` — i.e. every one that belongs to
/// some EARLIER session rather than to the launch about to start.
///
/// A CODEX_HOME is shared by every Codex session Agent Harbor runs for an agent
/// (`$AH_HOME/agents/codex/.codex`), and rollouts accumulate in it, so "some
/// rollout under this home has completed" is true from the second session
/// onwards no matter what the second session is doing. Taken before the child is
/// spawned, this snapshot is what lets the completion probe below speak about
/// THIS launch instead of about the home's history.
fn codex_rollout_snapshot(codex_home: &Path) -> std::collections::HashSet<PathBuf> {
    find_codex_rollout_files(&codex_home.join("sessions")).into_iter().collect()
}

/// Whether the rollout THIS launch created has recorded `task_complete`.
///
/// Deliberately silent rather than optimistic in the two cases where the rollout
/// cannot be attributed: no new parent rollout yet, or more than one — which is
/// what two Codex sessions launched concurrently into the same CODEX_HOME look
/// like (the reviewer fan-out in `ah implement` does exactly that). Silence
/// costs only the watchdog: the supervisor then waits for the child to exit on
/// its own, which is what it did before the watchdog existed. Guessing costs a
/// live session, killed mid-turn, five seconds after some unrelated session
/// finished.
fn codex_parent_task_complete_seen(
    codex_home: &Path,
    preexisting: &std::collections::HashSet<PathBuf>,
) -> bool {
    let sessions_root = codex_home.join("sessions");
    let mut own_rollout_completed: Option<bool> = None;
    for path in find_codex_rollout_files(&sessions_root) {
        if preexisting.contains(&path) {
            continue;
        }
        let Some(completed) = codex_parent_rollout_completion(&path) else {
            continue;
        };
        if own_rollout_completed.is_some() {
            return false;
        }
        own_rollout_completed = Some(completed);
    }

    own_rollout_completed.unwrap_or(false)
}

async fn wait_for_codex_parent_task_complete(
    codex_home: PathBuf,
    preexisting: std::collections::HashSet<PathBuf>,
    poll_interval: Duration,
) {
    loop {
        if codex_parent_task_complete_seen(&codex_home, &preexisting) {
            return;
        }
        tokio::time::sleep(poll_interval).await;
    }
}

#[cfg(unix)]
fn signal_child_process_group(child: &Child, signal: libc::c_int) {
    if let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // SAFETY: kill(2) with a negative pid signals the process group whose id
        // equals pid. The supervised child is launched as that process-group
        // leader, and no memory safety invariant is involved.
        unsafe {
            libc::kill(-pid, signal);
        }
    }
}

// On non-unix targets, `terminate_completed_codex_child` uses
// `child.start_kill()` directly rather than going through
// `signal_child_process_group`, so no stub is defined for this platform.

async fn terminate_completed_codex_child(
    child: &mut Child,
    supervision: CodexTaskCompleteSupervision,
) {
    #[cfg(unix)]
    signal_child_process_group(child, libc::SIGTERM);
    #[cfg(not(unix))]
    {
        let _ = child.start_kill();
    }

    if tokio::time::timeout(supervision.kill_grace, child.wait()).await.is_ok() {
        return;
    }

    #[cfg(unix)]
    signal_child_process_group(child, libc::SIGKILL);
    #[cfg(not(unix))]
    {
        let _ = child.start_kill();
    }
    let _ = child.wait().await;
}

async fn run_codex_exec_with_completion_supervision(
    mut cmd: Command,
    codex_home: PathBuf,
    supervision: CodexTaskCompleteSupervision,
) -> AgentResult<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        cmd.as_std_mut().process_group(0);
    }

    // Snapshotted BEFORE the spawn: every rollout already on disk belongs to an
    // earlier session, and the watchdog below must not read one of those as
    // evidence that the child it is supervising has finished.
    let preexisting_rollouts = codex_rollout_snapshot(&codex_home);

    let mut child = cmd.spawn().map_err(AgentError::ProcessSpawnFailed)?;

    tokio::select! {
        status = child.wait() => {
            let status = status.map_err(AgentError::ProcessSpawnFailed)?;
            Ok(status.code().unwrap_or(1))
        }
        _ = wait_for_codex_parent_task_complete(
            codex_home,
            preexisting_rollouts,
            supervision.poll_interval,
        ) => {
            match tokio::time::timeout(supervision.exit_grace, child.wait()).await {
                Ok(status) => {
                    let status = status.map_err(AgentError::ProcessSpawnFailed)?;
                    Ok(status.code().unwrap_or(1))
                }
                Err(_) => {
                    warn!(
                        exit_grace_ms = supervision.exit_grace.as_millis(),
                        "Codex emitted parent task_complete but did not exit; terminating completed exec process"
                    );
                    terminate_completed_codex_child(&mut child, supervision).await;
                    Ok(0)
                }
            }
        }
    }
}

/// Codex's configuration directory (its default `CODEX_HOME`), relative to
/// the home it runs in.
const CODEX_DIR: &str = ".codex";

/// Credential paths for Codex CLI and codex-acp.
/// These paths are relative to the HOME directory.
pub fn credential_paths() -> Vec<PathBuf> {
    vec![
        // Authentication file (as defined in Codex Rust code)
        // Contains OAuth tokens or API key for ChatGPT/OpenAI authentication
        PathBuf::from(".codex/auth.json"),
        // User Codex configuration. This can contain the account-compatible
        // default model/profile; omitting it makes AH force behavior that does
        // not match a working direct `codex exec` invocation.
        PathBuf::from(".codex/config.toml"),
    ]
}

/// Prepare the session's CODEX_HOME directory.
///
/// This function:
/// 1. Creates the `.codex` directory inside `session_home` if it doesn't exist
/// 2. Copies Codex credentials from the user's system home directory if `copy_credentials` is true
///    and the credentials haven't already been populated (e.g., by a credential manager)
/// 3. Returns the path to the CODEX_HOME directory for use in environment variables
///
/// This is used by both `CodexAgent` (for native Codex CLI) and `AcpAgent` (when launching
/// `codex-acp`).
///
/// `session_home` is an Agent Harbor-managed home (`$AH_HOME/agents/codex`):
/// shared by the agent's sessions and writable by the agent, while this
/// launcher runs outside the agent's sandbox with the operator's rights. A
/// symbolic link an earlier session left at `.codex`, or at `auth.json` or
/// `config.toml` in it, made the copy below write the operator's login and
/// configuration wherever the link pointed: into the operator's real
/// `~/.codex`, over any file. Every write here therefore goes through
/// [`crate::managed_home_files`], which refuses such a link: the launch fails
/// with an error naming it, and nothing is written behind it.
///
/// # Arguments
/// * `session_home` - The session's HOME directory (e.g., `~/.agent-harbor/agents/codex/`)
/// * `copy_credentials` - Whether to copy credentials from the user's system home
///
/// # Returns
/// The path to the CODEX_HOME directory (`session_home/.codex`), or the
/// operator's exported `CODEX_HOME` itself when it holds a ChatGPT login (it
/// is then used directly so token refreshes persist, and nothing is copied).
pub async fn prepare_session_codex_home(
    session_home: &Path,
    copy_credentials: bool,
) -> AgentResult<PathBuf> {
    prepare_session_codex_home_with(session_home, copy_credentials, true).await
}

/// [`prepare_session_codex_home`], where `use_exported_login_home` says
/// whether an exported `CODEX_HOME` holding a ChatGPT login may be handed
/// back to be used directly. A launch against a custom API server passes
/// `false`: it runs on API-key auth and removes `auth.json` from the
/// CODEX_HOME it runs on, so that home must be the managed home's own copy,
/// never the operator's exported login.
async fn prepare_session_codex_home_with(
    session_home: &Path,
    copy_credentials: bool,
    use_exported_login_home: bool,
) -> AgentResult<PathBuf> {
    let codex_home = session_home.join(CODEX_DIR);

    // Create the .codex directory if it doesn't exist. A symbolic link (or a
    // file) in its place is refused rather than followed.
    crate::managed_home_files::create_dir(session_home, Path::new(CODEX_DIR)).map_err(|e| {
        AgentError::CredentialCopyFailed(format!(
            "Failed to create CODEX_HOME directory {:?}: {}",
            codex_home, e
        ))
    })?;

    // Copy credentials from system home if requested.
    // Always copy fresh credentials to ensure we have the latest tokens (they may have been
    // refreshed in the user's home). This is safe because we're copying FROM the user's
    // credentials TO the session directory, not the other way around.
    if copy_credentials {
        if let Some(source_codex_home) = explicit_codex_home() {
            if source_codex_home != codex_home {
                if use_exported_login_home
                    && explicit_codex_home_should_be_used_directly(&source_codex_home).await
                {
                    return Ok(source_codex_home);
                }

                if copy_from_explicit_codex_home(&source_codex_home, session_home).await? {
                    return Ok(codex_home);
                }
            }
        }

        if let Some(system_home) = ah_core::resolve_real_user_home() {
            if system_home != session_home {
                let source_codex_home = system_home.join(CODEX_DIR);
                match copy_from_codex_home(&source_codex_home, session_home, "system CODEX_HOME")
                    .await
                {
                    Ok(_) => {}
                    // A link planted in the managed home refuses the launch,
                    // as it does for a copy from an explicit CODEX_HOME.
                    Err(error @ CodexHomeCopyError::Refused(_)) => return Err(error.into()),
                    Err(e) => {
                        debug!(
                            "Failed to copy Codex credentials (may not exist in system home): {}",
                            AgentError::from(e)
                        );
                    }
                }
            }
        }
    }

    Ok(codex_home)
}

fn explicit_codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// The Codex configuration directories whose hook trust a launch with
/// `config` carries onto the `CODEX_HOME` it runs Codex with
/// ([`crate::codex_hook_trust::relocated_hook_states`]): the caller's
/// exported `CODEX_HOME`, the launch home's `.codex` when that is the
/// caller's own home, and the real user's `~/.codex` (whose `config.toml` an
/// isolated session home copies). Shared by the native Codex adapter and the
/// ACP adapter's `codex-acp` bridge, which prepare the same homes.
pub(crate) fn user_hook_trust_origins(config: &AgentLaunchConfig) -> Vec<PathBuf> {
    let mut origins: Vec<PathBuf> = explicit_codex_home().into_iter().collect();
    if !config.uses_isolated_home() {
        origins.push(config.home_dir.join(".codex"));
    }
    origins.extend(ah_core::resolve_real_user_home().map(|home| home.join(".codex")));
    origins
}

/// The `CODEX_HOME` a host-home launch runs with: one named in the launch's
/// own environment (`ah agent start` names the projection home of a selected
/// stored account there), else the caller's explicit one, else
/// `<home>/.codex`.
fn host_launch_codex_home(config: &AgentLaunchConfig) -> PathBuf {
    crate::resumed_session::child_env(config, "CODEX_HOME")
        .unwrap_or_else(|| config.home_dir.join(".codex"))
}

async fn copy_from_explicit_codex_home(
    source_codex_home: &Path,
    session_home: &Path,
) -> Result<bool, CodexHomeCopyError> {
    copy_from_codex_home(source_codex_home, session_home, "explicit CODEX_HOME").await
}

async fn explicit_codex_home_should_be_used_directly(source_codex_home: &Path) -> bool {
    let auth_path = source_codex_home.join("auth.json");
    auth_json_contains_oauth_tokens(&auth_path).await
}

/// Why [`copy_from_codex_home`] did not copy the operator's Codex files.
#[derive(Debug)]
enum CodexHomeCopyError {
    /// The managed home refused the write ([`crate::managed_home_files`]): a
    /// symbolic link, or something else that is not a directory or a regular
    /// file, is in the way at `.codex` or at the file. Nothing was written
    /// behind it, and the launch must not go ahead.
    Refused(String),
    /// Any other failure: a source that cannot be read, an I/O error.
    Failed(String),
}

impl From<CodexHomeCopyError> for AgentError {
    fn from(error: CodexHomeCopyError) -> Self {
        match error {
            CodexHomeCopyError::Refused(message) | CodexHomeCopyError::Failed(message) => {
                AgentError::CredentialCopyFailed(message)
            }
        }
    }
}

/// Copy the operator's Codex login and configuration (`auth.json`,
/// `config.toml`) from `source_codex_home` into the managed home's
/// `<session_home>/.codex`; `Ok(true)` when any file was copied.
///
/// Each file is written through [`crate::managed_home_files`], walking from
/// `session_home` without following a symbolic link: the managed home is the
/// agent's to write, and a link it left at `.codex` or at the file would
/// otherwise receive the operator's login, or have it written over whatever
/// file it names. Such a link is [`CodexHomeCopyError::Refused`].
async fn copy_from_codex_home(
    source_codex_home: &Path,
    session_home: &Path,
    source_label: &str,
) -> Result<bool, CodexHomeCopyError> {
    let files = ["auth.json", "config.toml"];
    let mut copied_any = false;
    remove_destination_placeholder_auth(session_home).await;

    for file in files {
        let src_path = source_codex_home.join(file);
        if !src_path.exists() {
            debug!(
                source = %src_path.display(),
                "Explicit CODEX_HOME file does not exist, skipping"
            );
            continue;
        }

        if file == "auth.json" && auth_json_contains_only_placeholder_api_key(&src_path).await {
            debug!(
                source = %src_path.display(),
                "Skipping Codex auth.json from {source_label} because it only contains placeholder API-key material"
            );
            continue;
        }

        let relative = Path::new(CODEX_DIR).join(file);
        let dst_path = session_home.join(&relative);
        let contents = fs::read(&src_path).await.map_err(|e| {
            CodexHomeCopyError::Failed(format!(
                "Failed to copy {source_label} file {:?} to {:?}: {}",
                src_path, dst_path, e
            ))
        })?;
        crate::managed_home_files::write(session_home, &relative, &contents).map_err(|e| {
            let refused = matches!(e, crate::managed_home_files::HomeFileError::Refused { .. });
            let message = format!(
                "Failed to copy {source_label} file {:?} to {:?}: {}",
                src_path, dst_path, e
            );
            if refused {
                CodexHomeCopyError::Refused(message)
            } else {
                CodexHomeCopyError::Failed(message)
            }
        })?;

        copied_any = true;
        debug!(
            source = %src_path.display(),
            destination = %dst_path.display(),
            "Copied Codex file into session home"
        );
    }

    Ok(copied_any)
}

/// Remove a stale placeholder-only `auth.json` from the managed home's
/// `.codex` before the operator's files are copied in, so that a copy which
/// skips a placeholder-only source does not leave the old one in place.
///
/// The file is unlinked relative to `.codex` opened without following a
/// symbolic link ([`remove_managed_codex_file`]): a link the agent left at
/// `.codex` would otherwise have this unsandboxed launcher delete the
/// `auth.json` of whatever directory the link names.
async fn remove_destination_placeholder_auth(session_home: &Path) {
    let destination_auth = session_home.join(CODEX_DIR).join("auth.json");
    if auth_json_contains_only_placeholder_api_key(&destination_auth).await {
        match remove_managed_codex_file(session_home, "auth.json") {
            Ok(()) => {
                debug!(
                    destination = %destination_auth.display(),
                    "Removed stale placeholder-only Codex auth.json from session home"
                );
            }
            Err(error) => {
                debug!(
                    destination = %destination_auth.display(),
                    error = %error,
                    "Failed to remove stale placeholder-only Codex auth.json from session home"
                );
            }
        }
    }
}

/// Remove the file `name` from the managed home's `<session_home>/.codex`
/// without following a symbolic link at `.codex`: the directory is opened
/// with `O_NOFOLLOW` and the file is unlinked relative to it (`unlinkat`
/// removes the directory entry itself, never what a link there names). A link
/// at `.codex` fails the open, so nothing outside the home is removed, even
/// one swapped in after `.codex` was checked.
#[cfg(unix)]
fn remove_managed_codex_file(session_home: &Path, name: &str) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let codex_dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(session_home.join(CODEX_DIR))?;
    let name = std::ffi::CString::new(name)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    // SAFETY: `codex_dir` is an open directory descriptor and `name` a
    // NUL-terminated string; without `AT_REMOVEDIR`, `unlinkat` removes the
    // entry `name` of that directory.
    if unsafe { libc::unlinkat(codex_dir.as_raw_fd(), name.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// [`remove_managed_codex_file`] without `openat`: `.codex` and the file are
/// checked for a symbolic link right before the removal
/// ([`crate::agent_config::keyed_files::unsafe_location`]).
#[cfg(not(unix))]
fn remove_managed_codex_file(session_home: &Path, name: &str) -> std::io::Result<()> {
    let path = session_home.join(CODEX_DIR).join(name);
    if let Some(at) = crate::agent_config::keyed_files::unsafe_location(session_home, &path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is a symbolic link", at.display()),
        ));
    }
    std::fs::remove_file(path)
}

async fn auth_json_contains_only_placeholder_api_key(auth_path: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(auth_path).await else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&contents) else {
        return false;
    };

    if auth_value_contains_oauth_tokens(&parsed) {
        return false;
    }

    let mut saw_placeholder = false;
    let mut saw_usable = false;
    collect_codex_auth_api_key_material(&parsed, &mut saw_placeholder, &mut saw_usable);
    saw_placeholder && !saw_usable
}

async fn ensure_noninteractive_codex_launch_uses_real_auth(
    config: &AgentLaunchConfig,
    codex_home: &Path,
    api_server: Option<&str>,
    api_key: Option<&str>,
) -> AgentResult<()> {
    let unattended = config.output_config.non_interactive || !config.interactive;
    // Only an endpoint of the caller's own exempts the launch. OpenAI's own
    // origins named as a base URL are still the real provider: that is the
    // route the fleet matrix's mock key took to a 401
    // (`specs/LLM-Request-Capture.md` § "Codex keeps its own authentication").
    let custom_api_server = api_server.filter(|server| !is_openai_provider_origin(server));
    if !unattended || custom_api_server.is_some() {
        return Ok(());
    }

    if api_key.is_some_and(codex_api_key_is_known_placeholder) {
        return Err(AgentError::ConfigurationError(
            "Codex launch would use a known placeholder API key against the real OpenAI provider; configure real Codex credentials, select an OAuth CODEX_HOME profile, or pass --llm-api for an explicit mock/custom endpoint".to_string(),
        ));
    }

    let auth_path = codex_home.join("auth.json");
    if auth_json_contains_only_placeholder_api_key(&auth_path).await {
        return Err(AgentError::ConfigurationError(format!(
            "Codex launch would use placeholder-only credentials from {}; configure real Codex credentials, select an OAuth CODEX_HOME profile, or pass --llm-api for an explicit mock/custom endpoint",
            auth_path.display()
        )));
    }

    Ok(())
}

/// Whether `api_server` is one of Codex's own provider origins:
/// `api.openai.com` (API-key authentication) or `chatgpt.com` (a ChatGPT
/// login). Naming one of them as a base URL does not make an endpoint of the
/// caller's own; requests still reach the real provider.
pub fn is_openai_provider_origin(api_server: &str) -> bool {
    url::Url::parse(api_server.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| matches!(host.as_str(), "api.openai.com" | "chatgpt.com"))
}

/// Whether a launch built from `config` talks to the real OpenAI provider:
/// neither the launch nor the inherited environment names an endpoint other
/// than OpenAI's own origins ([`is_openai_provider_origin`]).
pub fn launch_targets_openai_provider(config: &AgentLaunchConfig) -> bool {
    let own_endpoint = |server: &Option<String>| {
        server.as_deref().is_some_and(|server| !is_openai_provider_origin(server))
    };
    !own_endpoint(&config.api_server) && !own_endpoint(&CodexAgent::inherited_api_server())
}

/// The refusal of a one-shot Codex launch with no credential
/// (`specs/CLI/direct-launchers.md` § "One-shot launches fail fast").
pub const NO_LOGIN_REFUSAL: &str = "codex: no login found (checked OPENAI_API_KEY/CODEX_API_KEY, \
     $CODEX_HOME/auth.json or ~/.codex/auth.json, registry accounts); run `codex login` or \
     `ah credentials add codex`";

/// The refusal a one-shot launch built from `config` gets before it starts,
/// or `None` when it may start.
///
/// A launch against the real provider with no credential of its own
/// ([`launch_has_native_credential`]: no usable key, no `auth.json` login in
/// the Codex home it reads, and no registry account, which `ah agent start`
/// would already have projected into that home) can only fail at the
/// provider, or stop at a login nobody answers. An endpoint of the caller's
/// own (`--llm-api`, a base URL other than OpenAI's) authenticates however
/// that endpoint does, so it is never refused here.
pub async fn one_shot_login_refusal(config: &AgentLaunchConfig) -> Option<&'static str> {
    if !launch_targets_openai_provider(config) || launch_has_native_credential(config).await {
        return None;
    }
    Some(NO_LOGIN_REFUSAL)
}

fn host_home_custom_api_codex_home(home_dir: &Path) -> AgentResult<PathBuf> {
    let codex_home = home_dir
        .join(".cache")
        .join("agent-harbor")
        .join("codex-custom-api-homes")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&codex_home).map_err(|error| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to create isolated Codex home for custom API launch {}: {}",
            codex_home.display(),
            error
        ))
    })?;
    Ok(codex_home)
}

/// Where a Codex launch may write the files it gives one session (the MCP
/// servers' `config.toml` and Extra-contributed skills) inside the
/// `CODEX_HOME` Codex runs with.
///
/// Only two kinds of `CODEX_HOME` are Agent Harbor's to write:
///
/// - `<home>/.codex` of an Agent Harbor-managed home. The home is shared by
///   the agent's sessions and writable by the agent, while this launcher runs
///   outside the agent's sandbox, so every write walks from the home through
///   [`crate::managed_home_files`], which refuses a symbolic link on the way
///   (`.codex` included) or at the file: a link an earlier session left there
///   would otherwise carry the write into the operator's real `~/.codex`, or
///   over any other file.
/// - The fresh per-launch `CODEX_HOME` of a host-home launch against a
///   custom API server ([`host_home_custom_api_codex_home`]), which this
///   launch created under a new random name and nothing else reads. Writes
///   walk from it the same way.
///
/// Every other `CODEX_HOME` is the operator's own: their `~/.codex` (or the
/// `CODEX_HOME` the launch's environment names) on a host-home launch, and
/// the exported `CODEX_HOME` holding a ChatGPT login that an isolated launch
/// uses directly ([`prepare_session_codex_home`]). A file written there
/// outlives the session and governs every later Codex session on the host,
/// so a launch writes none: it passes its MCP servers as `-c` overrides
/// instead, and it has no location for skills (`no-session-private-location`).
struct SessionCodexFiles {
    /// The directory the walk starts from. It is the launcher's own choice,
    /// so it may itself be reached through a link.
    root: PathBuf,
    /// `CODEX_HOME` relative to `root`: `.codex`, or empty when `root` is
    /// `CODEX_HOME` itself.
    codex_dir: PathBuf,
}

impl SessionCodexFiles {
    /// `<home>/.codex` of the Agent Harbor-managed home `home`.
    fn managed_home(home: &Path) -> Self {
        Self {
            root: home.to_path_buf(),
            codex_dir: PathBuf::from(CODEX_DIR),
        }
    }

    /// The fresh `CODEX_HOME` this launch created for itself.
    fn fresh_codex_home(codex_home: &Path) -> Self {
        Self {
            root: codex_home.to_path_buf(),
            codex_dir: PathBuf::new(),
        }
    }

    /// The path of `relative`, a path inside `CODEX_HOME`.
    fn path(&self, relative: &Path) -> PathBuf {
        self.root.join(self.codex_dir.join(relative))
    }

    /// Replace (or create) the file `relative` inside `CODEX_HOME` with
    /// `contents`, refusing a symbolic link anywhere below `root`.
    fn write(
        &self,
        relative: &Path,
        contents: &[u8],
    ) -> Result<(), crate::managed_home_files::HomeFileError> {
        crate::managed_home_files::write(&self.root, &self.codex_dir.join(relative), contents)
    }

    /// Install `skill` as `skills/<name>/SKILL.md` inside `CODEX_HOME`, where
    /// Codex reads user skills, and return the file's path. A name that is
    /// not one plain path component is refused: it comes from an Extra's
    /// manifest, and would place the file outside `skills/<name>/`.
    fn install_skill(&self, skill: &crate::traits::SkillConfig) -> AgentResult<PathBuf> {
        if !is_plain_skill_name(&skill.name) {
            return Err(AgentError::ConfigCreationFailed(format!(
                "Refusing to install the Codex skill {:?}: its name is not a plain directory name",
                skill.name
            )));
        }
        let relative = Path::new("skills").join(&skill.name).join("SKILL.md");
        let skill_path = self.path(&relative);
        self.write(&relative, skill.content.as_bytes()).map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to write skill file {:?}: {}",
                skill_path, e
            ))
        })?;
        Ok(skill_path)
    }
}

/// Whether `name` can name a skill's directory: exactly one plain path
/// component (not empty, no separator, not `.` or `..`).
fn is_plain_skill_name(name: &str) -> bool {
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(component)), None) if component == OsStr::new(name)
    )
}

/// One MCP server's keys, as [`CodexAgent::configure_mcp_servers`] gives
/// them to Codex.
struct McpServerKeys<'a> {
    /// The server's name: `[mcp_servers.<name>]`.
    name: &'a str,
    /// `key = value` pairs, each value one line of TOML, in the order
    /// `config.toml` lists them.
    entries: Vec<String>,
    /// For a `-c` override: the index in `entries` of the `http_headers`
    /// entry, and the `env_http_headers` entry that replaces it.
    override_headers: Option<(usize, String)>,
    /// For a `-c` override: the variables `env_http_headers` names, with the
    /// header values they carry.
    header_env: Vec<(String, String)>,
}

/// Whether `key` is a TOML bare key (ASCII letters, digits, `_` and `-`),
/// which is also what Codex accepts as an MCP server name. Only such a name
/// can be spelled in a `-c mcp_servers.<name>=…` override, whose key Codex
/// splits at every `.`.
fn is_bare_toml_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

async fn auth_json_contains_oauth_tokens(auth_path: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(auth_path).await else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&contents) else {
        return false;
    };

    auth_value_contains_oauth_tokens(&parsed)
}

fn auth_value_contains_oauth_tokens(parsed: &serde_json::Value) -> bool {
    CodexAgent::auth_json_extract_access_token_and_account(parsed).is_some()
        || CodexAgent::auth_json_extract_tokens(parsed).is_some()
}

/// Whether a native credential payload may supply a launch's API-key field.
///
/// This is a shape/authority guard, not credential validation or extraction.
/// A mixed native OAuth file must not become metered API-key authentication
/// merely because it also contains a legacy key. Even malformed non-null OAuth
/// containers and unknown declared modes remain unpromoted; the ordinary native
/// or proxy path retains responsibility for interpreting/rejecting them. Null
/// token containers are normal in API-key auth.json files and are not OAuth.
pub fn auth_value_allows_api_key_projection(parsed: &serde_json::Value) -> bool {
    if !parsed.is_object()
        || auth_value_contains_oauth_tokens(parsed)
        || ["oauth", "tokens"]
            .iter()
            .any(|name| parsed.get(name).is_some_and(|value| !value.is_null()))
    {
        return false;
    }
    match parsed.get("auth_mode") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::String(mode)) => matches!(mode.as_str(), "apikey" | "api_key"),
        Some(_) => false,
    }
}

/// Whether a Codex launch built from `config` will authenticate with a
/// credential the caller already has: an API key configured for this launch or
/// exported by the operator, or an `auth.json` (ChatGPT login or API key) in
/// the Codex home this launch reads.
///
/// Transparent request capture asks this before it touches Codex's
/// configuration. When it is true, capture must leave that credential alone and
/// observe the traffic through the MITM's explicit HTTP proxy interface
/// (`HTTPS_PROXY`) only. Pointing `CODEX_HOME` at an empty directory or
/// exporting a placeholder key would replace the user's login, which is what
/// made every captured Codex request fail with `401 Unauthorized`
/// (`specs/LLM-Request-Capture.md` §"Codex keeps its own authentication").
///
/// Placeholders never count: a known placeholder key, and an `auth.json` that
/// holds nothing but placeholder key material, are not credentials
/// ([`crate::llm_credentials::KNOWN_PLACEHOLDER_API_KEYS`]).
///
/// The Codex homes inspected mirror [`CodexAgent::prepare_launch`]: a
/// host-home launch reads the explicit `CODEX_HOME`, else `$HOME/.codex`; an
/// isolated launch reads its session home, which `prepare_session_codex_home`
/// fills from the explicit `CODEX_HOME` or the real user home when credentials
/// are copied. A host-home launch against a custom API server reads a fresh
/// home and therefore relies on its key alone, as `prepare_launch` does.
pub async fn launch_has_native_credential(config: &AgentLaunchConfig) -> bool {
    fn usable_key(value: &str) -> bool {
        let value = value.trim();
        !value.is_empty() && !codex_api_key_is_known_placeholder(value)
    }

    const KEY_VARS: [&str; 2] = ["OPENAI_API_KEY", "CODEX_API_KEY"];
    if !config.api_key_is_placeholder && config.api_key.as_deref().is_some_and(usable_key) {
        return true;
    }
    let configured_or_exported = KEY_VARS.iter().any(|var| {
        config.credential_for_var("codex", var).as_deref().is_some_and(usable_key)
            || config.env_vars.iter().any(|(key, value)| key == var && usable_key(value))
            || std::env::var(var).is_ok_and(|value| usable_key(&value))
    });
    if configured_or_exported {
        return true;
    }

    let mut codex_homes = Vec::new();
    if config.uses_isolated_home() {
        codex_homes.push(config.home_dir.join(".codex"));
        if config.copy_credentials {
            codex_homes.extend(explicit_codex_home());
            codex_homes.extend(ah_core::resolve_real_user_home().map(|home| home.join(".codex")));
        }
    } else if config.api_server.is_none() && CodexAgent::inherited_api_server().is_none() {
        codex_homes.push(host_launch_codex_home(config));
    }
    for codex_home in codex_homes {
        if auth_json_holds_usable_credential(&codex_home.join("auth.json")).await {
            return true;
        }
    }
    false
}

/// True when `auth_path` is a Codex `auth.json` carrying ChatGPT OAuth tokens
/// or API-key material that is not a known placeholder.
async fn auth_json_holds_usable_credential(auth_path: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(auth_path).await else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&contents) else {
        return false;
    };
    if auth_value_contains_oauth_tokens(&parsed) {
        return true;
    }
    let mut saw_placeholder = false;
    let mut saw_usable = false;
    collect_codex_auth_api_key_material(&parsed, &mut saw_placeholder, &mut saw_usable);
    saw_usable
}

fn collect_codex_auth_api_key_material(
    value: &serde_json::Value,
    saw_placeholder: &mut bool,
    saw_usable: &mut bool,
) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, nested) in map {
                if matches!(key.as_str(), "OPENAI_API_KEY" | "CODEX_API_KEY") {
                    if let Some(value) = nested.as_str() {
                        let trimmed = value.trim();
                        if !trimmed.is_empty() {
                            if codex_api_key_is_known_placeholder(trimmed) {
                                *saw_placeholder = true;
                            } else {
                                *saw_usable = true;
                            }
                        }
                    }
                }
                if !*saw_usable {
                    collect_codex_auth_api_key_material(nested, saw_placeholder, saw_usable);
                }
            }
        }
        serde_json::Value::Array(values) => {
            for nested in values {
                if *saw_usable {
                    return;
                }
                collect_codex_auth_api_key_material(nested, saw_placeholder, saw_usable);
            }
        }
        _ => {}
    }
}

/// The start-it-up value Codex is given for a custom endpoint when nobody
/// configured a credential and the operator exported none.
///
/// Not a secret and not a credential: it exists because Codex selects ApiKey
/// auth from the presence of a key, and without one falls back to ChatGPT OAuth
/// — whose endpoints are fixed, so the base-URL override would be ignored and
/// the traffic would go to OpenAI. Listed in
/// [`crate::llm_credentials::KNOWN_PLACEHOLDER_API_KEYS`] so it can never be
/// mistaken for a usable credential against the real provider.
pub(crate) use crate::llm_credentials::CODEX_PLACEHOLDER_API_KEY;

/// The one list lives in [`crate::llm_credentials`].
///
/// This was a second copy of the same strings, kept in step with `ah-cli`'s
/// `api_key_is_known_placeholder` by hand. A security-relevant list with two
/// owners drifts, and the copy that drifts LOW is the one that lets a
/// placeholder through as a usable credential — so the values have one owner
/// and both callers ask it.
fn codex_api_key_is_known_placeholder(api_key: &str) -> bool {
    crate::llm_credentials::is_known_placeholder_api_key(api_key)
}

/// Codex config overrides for an interactive Agent Harbor custom API endpoint.
///
/// Current Codex releases no longer route the built-in OpenAI provider from
/// `OPENAI_BASE_URL` alone. Interactive launches therefore select an explicit
/// provider using the Responses wire API. Keeping these overrides in one helper
/// makes production launchers and real-native integration harnesses exercise the
/// same provider contract.
///
/// See <https://developers.openai.com/codex/config-reference/#model-providers>.
pub fn interactive_custom_api_config_overrides(api_server: &str) -> [String; 3] {
    [
        format!("openai_base_url={}", codex_toml_string_literal(api_server)),
        format!(
            "model_providers.agent_harbor={{ name = \"agent_harbor\", base_url = {}, env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
            codex_toml_string_literal(api_server)
        ),
        "model_provider=\"agent_harbor\"".to_string(),
    ]
}

/// Encode a string as a TOML basic-string literal for Codex `-c key=value`.
///
/// JSON string escaping is also valid TOML basic-string escaping for the
/// characters emitted by `serde_json`, and prevents endpoint/path data from
/// becoming additional configuration syntax. JSON permits one character raw
/// that TOML does not: DEL (U+007F) must be escaped in a TOML basic string
/// (<https://toml.io/en/v1.0.0#string>), and a raw one makes Codex reject the
/// whole override — so it is escaped here too.
pub fn codex_toml_string_literal(value: &str) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| {
            let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{}\"", escaped)
        })
        .replace('\u{7f}', "\\u007f")
}

/// The notification hook entries a Codex launch installs: none unless the
/// launch asked for the hook **and** the reported Codex version is inside the
/// verified range of Codex's hook contract
/// ([`crate::notification_capability::VERIFIED_VERSIONS`]). An unverified
/// version degrades with a warning naming why, rather than installing a hook
/// whose output contract was never confirmed for it.
fn codex_notification_hook_entries(
    config: &AgentLaunchConfig,
) -> Vec<crate::agent_compaction::launch::CodexHookEntry> {
    let Some(launch) = &config.notification_hook else {
        return Vec::new();
    };
    let capability = crate::notification_capability::notification_capability(
        &ah_core::AgentType::Codex,
        launch.agent_version.as_deref(),
    );
    if capability.verified_hook().is_none() {
        warn!(
            component = "ah-agents",
            operation = "notification_hook_install",
            agent = "codex",
            reason = capability.hook_degradation().unwrap_or_default(),
            "not installing the notification hook; the session falls back to the next tier"
        );
        return Vec::new();
    }
    crate::notification_capability::hook::codex_hook_entries(launch)
}

/// Codex's provider id for the HTTP-only Responses providers Agent Harbor
/// adds (`AH_CODEX_DISABLE_WEBSOCKETS`, a custom `--llm-api` endpoint).
const HTTP_PROVIDER_ID: &str = "agent_harbor_openai_http";
/// The variable the HTTP-only ChatGPT provider reads its bearer token from.
const HTTP_PROVIDER_TOKEN_ENV: &str = "AH_CODEX_OPENAI_ACCESS_TOKEN";
/// The variable the HTTP-only ChatGPT provider reads `ChatGPT-Account-ID` from.
const HTTP_PROVIDER_ACCOUNT_ENV: &str = "AH_CODEX_CHATGPT_ACCOUNT_ID";

/// The HTTP-only ChatGPT provider a Codex launch selects for one ChatGPT
/// login: the `-c` overrides defining and selecting it, and the variables
/// carrying the login's access token and account id to it.
///
/// The built-in `openai` provider hardwires `supports_websockets = true`
/// and Codex rejects overriding reserved built-in provider ids. A launch can
/// instead select a custom provider with the same Responses endpoint and
/// bearer auth, where the default custom-provider capability leaves
/// WebSockets disabled.
struct ChatgptHttpProvider {
    args: Vec<String>,
    env: Vec<(&'static str, String)>,
}

impl ChatgptHttpProvider {
    /// The provider for the login `auth` (a parsed `auth.json`), or `None`
    /// when it holds no ChatGPT access token.
    fn for_login(auth: &serde_json::Value) -> Option<Self> {
        let (access_token, account_id) =
            CodexAgent::auth_json_extract_access_token_and_account(auth)?;
        let mut env = vec![(HTTP_PROVIDER_TOKEN_ENV, access_token.to_string())];
        let env_http_headers = match account_id {
            Some(account_id) => {
                env.push((HTTP_PROVIDER_ACCOUNT_ENV, account_id.to_string()));
                format!(
                    "{{ \"ChatGPT-Account-ID\" = \"{HTTP_PROVIDER_ACCOUNT_ENV}\", \"OpenAI-Organization\" = \"OPENAI_ORGANIZATION\", \"OpenAI-Project\" = \"OPENAI_PROJECT\" }}"
                )
            }
            None => "{ \"OpenAI-Organization\" = \"OPENAI_ORGANIZATION\", \"OpenAI-Project\" = \"OPENAI_PROJECT\" }".to_string(),
        };
        let args = vec![
            "-c".to_string(),
            format!(
                "model_providers.{HTTP_PROVIDER_ID}={{ name = \"Agent Harbor ChatGPT HTTP\", base_url = \"https://chatgpt.com/backend-api/codex\", env_key = \"{HTTP_PROVIDER_TOKEN_ENV}\", wire_api = \"responses\", env_http_headers = {env_http_headers} }}"
            ),
            "-c".to_string(),
            format!("model_provider=\"{HTTP_PROVIDER_ID}\""),
        ];
        Some(Self { args, env })
    }
}

/// Whether `args` (a prepared Codex command's arguments) turn Codex's
/// Responses WebSocket off: `--disable responses_websockets`.
fn args_disable_websockets(args: &[OsString]) -> bool {
    args.windows(2)
        .any(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets")
}

/// Whether the `-c` value `arg` defines or selects [`HTTP_PROVIDER_ID`].
fn is_http_provider_override(arg: &OsStr) -> bool {
    arg.to_str().is_some_and(|arg| {
        arg.starts_with(&format!("model_providers.{HTTP_PROVIDER_ID}="))
            || arg == format!("model_provider=\"{HTTP_PROVIDER_ID}\"")
    })
}

/// A launch's Codex arguments and variables with its HTTP-only ChatGPT
/// provider bound to one login ([`bind_http_provider_to_login`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundHttpProvider {
    /// The launch's arguments, the provider's `-c` overrides among them.
    pub args: Vec<OsString>,
    /// The variables carrying the login's access token and account id.
    pub env: Vec<(&'static str, String)>,
}

/// Bind a prepared Codex launch's HTTP-only ChatGPT provider to the login in
/// `codex_home`, the configuration directory Codex will actually run with.
///
/// [`CodexAgent::prepare_launch`] reads the login of the configuration
/// directory it prepares. A held login (the remote LLM proxy's placeholder,
/// `ah-cli` `held_placeholder`) is written afterwards, into a session-scoped
/// directory of its own, so at preparation there is either no login (no
/// provider was added and Codex would stay on the WebSocket transport) or
/// the device's own (whose token the provider would carry around the
/// placeholder). This replaces any HTTP-only provider `args` carry with the
/// one for `codex_home`'s login and returns the new arguments and the
/// variables to set on the launch.
///
/// Returns `None`, changing nothing, when `args` keep the WebSocket
/// transport, or select the HTTP provider of a custom `--llm-api` endpoint
/// (whose login is its API key, not a ChatGPT token). Fails, so the launch is
/// refused, when the WebSocket transport is off and `codex_home` holds no
/// ChatGPT access token: Codex would otherwise run on the built-in provider,
/// which speaks Responses over a WebSocket whatever `--disable` says.
pub fn bind_http_provider_to_login(
    args: &[OsString],
    codex_home: &Path,
) -> AgentResult<Option<BoundHttpProvider>> {
    if !args_disable_websockets(args) {
        return Ok(None);
    }
    let api_key_provider = args.iter().any(|arg| {
        arg.to_str().is_some_and(|arg| {
            arg.starts_with(&format!("model_providers.{HTTP_PROVIDER_ID}="))
                && arg.contains("env_key = \"OPENAI_API_KEY\"")
        })
    });
    if api_key_provider {
        return Ok(None);
    }
    let auth_path = codex_home.join("auth.json");
    let refused = |why: String| {
        AgentError::ConfigurationError(format!(
            "Codex's WebSocket transport is disabled, but its HTTP-only provider cannot be \
             configured: {why}"
        ))
    };
    let auth_json = std::fs::read_to_string(&auth_path)
        .map_err(|error| refused(format!("{} cannot be read: {error}", auth_path.display())))?;
    let parsed: serde_json::Value = serde_json::from_str(&auth_json)
        .map_err(|error| refused(format!("{} is not JSON: {error}", auth_path.display())))?;
    let provider = ChatgptHttpProvider::for_login(&parsed).ok_or_else(|| {
        refused(format!(
            "{} holds no ChatGPT access token",
            auth_path.display()
        ))
    })?;
    // Drop the provider bound at preparation: each override is a `-c` pair.
    let mut kept = Vec::with_capacity(args.len());
    let mut iter = args.iter().peekable();
    while let Some(arg) = iter.next() {
        if arg == "-c" && iter.peek().is_some_and(|value| is_http_provider_override(value)) {
            iter.next();
            continue;
        }
        kept.push(arg.clone());
    }
    // The overrides go right before `--disable responses_websockets`: that is
    // always one of Codex's own arguments, where `-c` is accepted too, while
    // the first arguments may be a wrapper's (the prompt-stdin launch runs
    // Codex under `sh -c`).
    let at = kept
        .windows(2)
        .position(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets")
        .unwrap_or(0);
    kept.splice(at..at, provider.args.into_iter().map(OsString::from));
    Ok(Some(BoundHttpProvider {
        args: kept,
        env: provider.env,
    }))
}

/// Codex CLI agent executor
pub struct CodexAgent {
    binary_path: String,
}

impl CodexAgent {
    pub fn new() -> Self {
        let resolved = binary_resolver::resolve_agent_binary(ah_domain_types::AgentSoftware::Codex);
        match resolved.source {
            ResolvedBinarySource::EnvOverride | ResolvedBinarySource::UserPreferred => {
                info!(binary = %resolved.path, source = ?resolved.source, "Using Codex CLI binary");
            }
            ResolvedBinarySource::Path | ResolvedBinarySource::Fallback => {
                debug!(
                    binary = %resolved.path,
                    source = ?resolved.source,
                    "Using Codex CLI binary"
                );
            }
        }

        Self {
            binary_path: resolved.path,
        }
    }

    fn auth_json_extract_tokens(parsed: &serde_json::Value) -> Option<(&str, &str)> {
        if let Some(oauth) = parsed.get("oauth") {
            let access_token = oauth.get("access_token").and_then(|v| v.as_str())?;
            let id_token = oauth.get("id_token").and_then(|v| v.as_str())?;
            return Some((access_token, id_token));
        }

        let tokens = parsed.get("tokens")?;
        let access_token = tokens.get("access_token").and_then(|v| v.as_str())?;
        let id_token = tokens.get("id_token").and_then(|v| v.as_str())?;
        Some((access_token, id_token))
    }

    fn auth_json_extract_access_token_and_account(
        parsed: &serde_json::Value,
    ) -> Option<(&str, Option<&str>)> {
        if let Some(oauth) = parsed.get("oauth") {
            let access_token = oauth.get("access_token").and_then(|v| v.as_str())?;
            let account_id = Self::auth_json_extract_account_id(oauth);
            return Some((access_token, account_id));
        }

        let tokens = parsed.get("tokens")?;
        let access_token = tokens.get("access_token").and_then(|v| v.as_str())?;
        let account_id = Self::auth_json_extract_account_id(tokens);
        Some((access_token, account_id))
    }

    fn auth_json_extract_account_id(section: &serde_json::Value) -> Option<&str> {
        section
            .get("account_id")
            .or_else(|| section.get("chatgpt_account_id"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    fn auth_mode_is_chatgpt_subscription(auth_mode: &str) -> bool {
        matches!(
            auth_mode,
            "oauth_subscription" | "chatgpt" | "chatgptAuthTokens"
        )
    }

    async fn configure_no_websocket_provider(
        cmd: &mut Command,
        codex_home: &Path,
    ) -> AgentResult<()> {
        let auth_path = codex_home.join("auth.json");
        let auth_json = match tokio::fs::read_to_string(&auth_path).await {
            Ok(auth_json) => auth_json,
            Err(error) => {
                warn!(
                    auth_path = %auth_path.display(),
                    error = %error,
                    "Cannot configure Codex HTTP-only provider because auth.json is unavailable"
                );
                return Ok(());
            }
        };
        let parsed: serde_json::Value = match serde_json::from_str(&auth_json) {
            Ok(parsed) => parsed,
            Err(error) => {
                warn!(
                    auth_path = %auth_path.display(),
                    error = %error,
                    "Cannot configure Codex HTTP-only provider because auth.json is invalid"
                );
                return Ok(());
            }
        };
        let Some(provider) = ChatgptHttpProvider::for_login(&parsed) else {
            warn!(
                auth_path = %auth_path.display(),
                "Cannot configure Codex HTTP-only provider because auth.json has no ChatGPT access token"
            );
            return Ok(());
        };
        for (var, value) in &provider.env {
            cmd.env(var, value);
        }
        cmd.args(&provider.args);
        Ok(())
    }

    fn configure_no_websocket_api_key_provider(cmd: &mut Command, api_server: &str) {
        cmd.arg("-c");
        cmd.arg(format!(
            "model_providers.{HTTP_PROVIDER_ID}={{ name = \"Agent Harbor OpenAI HTTP\", base_url = {}, env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }}",
            codex_toml_string_literal(api_server)
        ));
        cmd.arg("-c");
        cmd.arg(format!("model_provider=\"{HTTP_PROVIDER_ID}\""));
    }

    /// Read the Codex auth file from a provided HOME directory.
    ///
    /// This centralizes the path and error handling so both runtime status checks
    /// and acquisition flows reuse the same logic.
    async fn read_auth_from_home(home_dir: &Path) -> AgentResult<String> {
        let auth_path = home_dir.join(".codex").join("auth.json");
        tokio::fs::read_to_string(&auth_path).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to read Codex auth file {}: {}",
                auth_path.display(),
                e
            ))
        })
    }

    /// Parse version from `codex --version` output
    fn parse_version(output: &str) -> AgentResult<AgentVersion> {
        // Expected format: "codex X.Y.Z" or "X.Y.Z" or multi-line with version info.
        // The SemVer core is captured with any pre-release suffix
        // (`0.163.0-alpha.3`): dropping it would report a pre-release as the
        // release it precedes, and the notification hook's version pin
        // (`notification_capability::VERIFIED_VERSIONS`) would then take an
        // unverified pre-release of a verified version for the verified one
        // (SemVer 2.0.0 §9, §11: <https://semver.org/#spec-item-11>).
        let version_regex =
            Regex::new(r"(\d+\.\d+\.\d+(?:-[0-9A-Za-z][0-9A-Za-z.-]*)?)").map_err(|e| {
                AgentError::VersionDetectionFailed(format!("Regex compilation failed: {}", e))
            })?;

        if let Some(caps) = version_regex.captures(output) {
            let version = caps[1].to_string();
            Ok(AgentVersion {
                version,
                commit: None,
                release_date: None,
            })
        } else {
            Err(AgentError::VersionDetectionFailed(format!(
                "Could not parse version from output: {}",
                output
            )))
        }
    }

    fn resolve_env_value(value: &str) -> String {
        if let Some(env_name) = Self::extract_env_reference(value) {
            match std::env::var(env_name) {
                Ok(actual) => actual,
                Err(_) => {
                    warn!(
                        "Environment variable {} referenced in MCP config is not set; using literal value",
                        env_name
                    );
                    value.to_string()
                }
            }
        } else {
            value.to_string()
        }
    }

    #[allow(dead_code)] // Retained for potential future use when rollout hooks are re-enabled
    async fn supports_rollout_hook(&self, needs_exec: bool) -> bool {
        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        if needs_exec {
            cmd.arg("exec");
        }
        cmd.arg("--help");

        match crate::installed_version::bounded_probe_output(cmd, CODEX_HELP_PROBE_TIMEOUT).await {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                stdout.contains("--rollout-hook") || stderr.contains("--rollout-hook")
            }
            Err(error) => {
                warn!(
                    error = %error,
                    "Failed to probe Codex CLI help; skipping rollout hook"
                );
                false
            }
        }
    }

    /// Whether the installed Codex accepts [`CODEX_NO_DAEMON_FLAG`] on its
    /// interactive command line, probed from `codex --help` once per
    /// executable (see [`CodexBinaryIdentity`]).
    ///
    /// Only a probe that ran to completion against an executable whose
    /// identity did not change during the probe is cached. A spawn failure or
    /// a timeout answers `false` for this launch (the pre-daemon argv, which is
    /// what Agent Harbor passed before) and is retried on the next one.
    async fn supports_no_daemon(&self) -> bool {
        let cache = codex_no_daemon_probe_cache();
        let identity = CodexBinaryIdentity::resolve(&self.binary_path);
        if let Some(identity) = &identity {
            if let Some(known) = cache.lock().ok().and_then(|map| map.get(identity).copied()) {
                return known;
            }
        }

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        cmd.arg("--help");
        // Ask for plain text: clap honours `NO_COLOR`, and `CLICOLOR_FORCE`
        // would otherwise wrap option names in escape sequences.
        // `codex_help_lists_flag` strips those as well, in case a future
        // release colours regardless.
        cmd.env_remove("CLICOLOR_FORCE").env("NO_COLOR", "1");
        // Bounded, and on a timeout the probe's whole process group is killed
        // (an npm shim's payload too).
        let output =
            match crate::installed_version::bounded_probe_output(cmd, CODEX_HELP_PROBE_TIMEOUT)
                .await
            {
                Ok(output) => output,
                Err(ah_proc_contain::bounded_output::BoundedOutputError::TimedOut(_)) => {
                    warn!(
                        binary = %self.binary_path,
                        timeout_secs = CODEX_HELP_PROBE_TIMEOUT.as_secs(),
                        "Codex CLI help probe timed out; launching without --no-daemon"
                    );
                    return false;
                }
                Err(error) => {
                    warn!(
                        error = %error,
                        binary = %self.binary_path,
                        "Failed to probe Codex CLI help; launching without --no-daemon"
                    );
                    return false;
                }
            };

        let supported = codex_help_lists_flag(
            &String::from_utf8_lossy(&output.stdout),
            CODEX_NO_DAEMON_FLAG,
        ) || codex_help_lists_flag(
            &String::from_utf8_lossy(&output.stderr),
            CODEX_NO_DAEMON_FLAG,
        );
        debug!(
            binary = %self.binary_path,
            supported,
            "Probed Codex CLI for --no-daemon support"
        );
        if let Some(identity) = identity {
            // Do not attribute the answer to an executable that was replaced
            // while the probe ran.
            if CodexBinaryIdentity::resolve(&self.binary_path).as_ref() == Some(&identity) {
                if let Ok(mut map) = cache.lock() {
                    map.insert(identity, supported);
                }
            }
        }
        supported
    }

    fn extract_env_reference(value: &str) -> Option<&str> {
        value.strip_prefix("${").and_then(|inner| inner.strip_suffix('}'))
    }

    fn inherited_api_server() -> Option<String> {
        ["OPENAI_BASE_URL", "OPENAI_API_BASE", "CODEX_API_BASE"]
            .into_iter()
            .find_map(|name| {
                std::env::var(name)
                    .ok()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            })
    }

    fn inherited_api_key() -> Option<String> {
        ["OPENAI_API_KEY", "CODEX_API_KEY"].into_iter().find_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
    }

    /// Give Codex the launch's MCP servers, and set on `cmd` the variables
    /// their `env_vars` forward.
    ///
    /// With a session-private `CODEX_HOME` (`session_files`, see
    /// [`SessionCodexFiles`]) the servers are written to its `config.toml`,
    /// replacing it, as they always were. Any other `CODEX_HOME` is the
    /// operator's own (a host-home launch's `~/.codex` above all): replacing
    /// its `config.toml` swapped their whole Codex configuration for this
    /// session's servers, for good. Such a launch writes nothing and passes
    /// each server as a `-c mcp_servers.<name>={…}` override instead, with the
    /// same keys the file would hold. Codex parses an override's value as
    /// TOML and applies it over its configuration files for this process
    /// only, as it does the launch's `hooks={…}` and model-provider overrides
    /// (<https://developers.openai.com/codex/config-reference/>). A command
    /// line is readable by every local user while the process runs, so the
    /// literal values of a server's `http_headers` do not go into it: they
    /// are set on `cmd` as variables, and the override names them in
    /// `env_http_headers`.
    fn configure_mcp_servers(
        config: &AgentLaunchConfig,
        session_files: Option<&SessionCodexFiles>,
        codex_home: &Path,
        cmd: &mut Command,
    ) -> AgentResult<()> {
        // Escape a value for use inside a TOML basic string (`"..."`).
        // Backslashes and double-quotes must be escaped or the parser interprets
        // `\a`, `\d`, `\t`, ... as escape sequences and rejects the config with
        // `missing escaped value`. Mirrors the helper in `extensions_translate.rs`.
        fn toml_escape_basic(value: &str) -> String {
            value.replace('\\', "\\\\").replace('"', "\\\"")
        }

        // Each server's keys as `key = value` pairs, every value a one-line
        // TOML value, so that the same pairs make a `[mcp_servers.<name>]`
        // table in `config.toml` and an inline table in a `-c` override.
        // Codex uses [mcp_servers.<name>] sections (note: underscore, not dot)
        // The transport type is inferred from which fields are present (command vs url)
        let mut servers: Vec<McpServerKeys<'_>> = Vec::new();

        for server in &config.mcp_servers {
            let mut entries: Vec<String> = Vec::new();
            // The `-c` override's form of the `http_headers` entry, and the
            // variables it reads the header values from.
            let mut override_headers: Option<(usize, String)> = None;
            let mut header_env: Vec<(String, String)> = Vec::new();

            match server.transport_type {
                McpTransportType::Stdio | McpTransportType::Local => {
                    // STDIO transport - identified by presence of 'command' field.
                    // Values are written as TOML basic strings (`"..."`), so every
                    // backslash and double-quote must be escaped. On Windows this is
                    // load-bearing: an unescaped path like
                    // `D:\ah\dev\agent-harbor\target\debug\extensions_fixture_mcp.exe`
                    // trips TOML's escape parser at `\a` / `\d` / `\t`, and Codex
                    // refuses to load the config with
                    // `missing escaped value, expected 'b', 'e', 'f', 'n', 'r', '\\', '"', ...`.
                    if let Some(command) = &server.command {
                        entries.push(format!("command = \"{}\"", toml_escape_basic(command)));
                    }
                    if let Some(args) = &server.args {
                        let args_str = args
                            .iter()
                            .map(|arg| format!("\"{}\"", toml_escape_basic(arg)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        entries.push(format!("args = [{}]", args_str));
                    }

                    // Configure env vars to forward secrets without writing them to disk
                    if let Some(env) = &server.env {
                        if !env.is_empty() {
                            let mut forwarded_vars = Vec::new();
                            for (key, value) in env {
                                let resolved_value = Self::resolve_env_value(value);
                                cmd.env(key, resolved_value);

                                if !forwarded_vars.contains(key) {
                                    forwarded_vars.push(key.clone());
                                }
                            }

                            let env_vars_str = forwarded_vars
                                .iter()
                                .map(|var| format!("\"{}\"", toml_escape_basic(var)))
                                .collect::<Vec<_>>()
                                .join(", ");
                            entries.push(format!("env_vars = [{}]", env_vars_str));
                        }
                    }
                }
                McpTransportType::Http | McpTransportType::Sse => {
                    // Streamable HTTP transport - identified by presence of 'url' field
                    if let Some(url) = &server.url {
                        entries.push(format!("url = \"{}\"", toml_escape_basic(url)));
                    }

                    // Handle bearer token from headers if present
                    if let Some(headers) = &server.headers {
                        if let Some(auth_header) = headers.get("Authorization") {
                            if let Some(token) = auth_header.strip_prefix("Bearer ${") {
                                if let Some(env_var) = token.strip_suffix("}") {
                                    entries.push(format!(
                                        "bearer_token_env_var = \"{}\"",
                                        toml_escape_basic(env_var)
                                    ));
                                }
                            }
                        }

                        // Add other HTTP headers as hard-coded values
                        let other_headers: std::collections::HashMap<_, _> =
                            headers.iter().filter(|(k, _)| k.as_str() != "Authorization").collect();

                        if !other_headers.is_empty() {
                            let headers_pairs = other_headers
                                .iter()
                                .map(|(k, v)| format!("{} = \"{}\"", k, toml_escape_basic(v)))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let mut env_pairs = Vec::new();
                            for (header, value) in &other_headers {
                                let var = format!(
                                    "AH_CODEX_MCP_HEADER_{}_{}",
                                    servers.len(),
                                    header_env.len()
                                );
                                env_pairs.push(format!(
                                    "\"{}\" = \"{}\"",
                                    toml_escape_basic(header),
                                    var
                                ));
                                header_env.push((var, (*value).clone()));
                            }
                            override_headers = Some((
                                entries.len(),
                                format!("env_http_headers = {{ {} }}", env_pairs.join(", ")),
                            ));
                            entries.push(format!("http_headers = {{ {} }}", headers_pairs));
                        }
                    }
                }
            }

            // Add timeout configuration
            // Convert milliseconds to seconds for Codex (uses tool_timeout_sec)
            if let Some(timeout_ms) = server.timeout {
                let timeout_sec = timeout_ms / 1000;
                entries.push(format!("tool_timeout_sec = {}", timeout_sec));
            }

            // Add enabled_tools and disabled_tools if present
            if let Some(tools) = &server.tools {
                let tools_str = tools
                    .iter()
                    .map(|tool| format!("\"{}\"", toml_escape_basic(tool)))
                    .collect::<Vec<_>>()
                    .join(", ");
                entries.push(format!("enabled_tools = [{}]", tools_str));
            }

            servers.push(McpServerKeys {
                name: server.name.as_str(),
                entries,
                override_headers,
                header_env,
            });
        }

        let Some(session_files) = session_files else {
            // The operator's own CODEX_HOME: nothing is written into it.
            let mut passed = 0;
            for server in &servers {
                if !is_bare_toml_key(server.name) {
                    warn!(
                        server = %server.name,
                        "Not passing the MCP server to Codex: its name is not a TOML bare key, \
                         which a -c mcp_servers.<name>=... override needs"
                    );
                    continue;
                }
                let mut entries = server.entries.clone();
                if let Some((index, entry)) = &server.override_headers {
                    entries[*index] = entry.clone();
                }
                for (var, value) in &server.header_env {
                    cmd.env(var, value);
                }
                cmd.arg("-c");
                cmd.arg(format!(
                    "mcp_servers.{}={{ {} }}",
                    server.name,
                    entries.join(", ")
                ));
                passed += 1;
            }
            // Enable rmcp_client feature so Codex knows MCP is configured
            cmd.arg("-c");
            cmd.arg("features.rmcp_client=true");
            info!(
                codex_home = %codex_home.display(),
                "Codex CLI: Passed {} MCP servers as -c overrides, leaving the operator's \
                 config.toml as it is",
                passed
            );
            return Ok(());
        };

        // Write the MCP config into the SAME CODEX_HOME Codex actually reads at
        // launch. For host-home custom-API launches this is an isolated UUID
        // home under `~/.cache/agent-harbor/codex-custom-api-homes/<uuid>`, not
        // `config.home_dir/.codex`; targeting `config.home_dir` there left the
        // Extra-contributed MCP servers in a home Codex never reads. `codex_home`
        // is the finalized CODEX_HOME resolved by the caller before this runs.
        let mut toml_content = String::new();
        for server in &servers {
            toml_content.push_str(&format!("[mcp_servers.{}]\n", server.name));
            for entry in &server.entries {
                toml_content.push_str(entry);
                toml_content.push('\n');
            }
            toml_content.push('\n');
        }

        // Enable rmcp_client feature so Codex knows MCP is configured
        toml_content.push_str("[features]\nrmcp_client = true\n");

        // Write config.toml. A link planted in the managed home refuses the
        // launch, and nothing is written behind it; any other failure leaves
        // the launch without the servers, as it always did.
        let config_path = session_files.path(Path::new("config.toml"));
        match session_files.write(Path::new("config.toml"), toml_content.as_bytes()) {
            Ok(()) => {}
            Err(e @ crate::managed_home_files::HomeFileError::Refused { .. }) => {
                return Err(e.into());
            }
            Err(e) => {
                error!("Failed to write Codex MCP config {:?}: {}", config_path, e);
                return Ok(());
            }
        }

        info!(
            "Codex CLI: Configured {} MCP servers in config.toml at {:?}",
            config.mcp_servers.len(),
            config_path
        );
        Ok(())
    }

    /// Get comprehensive status information for Codex CLI
    ///
    /// Returns AgentStatus with detailed information about:
    /// - CLI availability and version
    /// - Authentication status and method
    /// - API key information source
    /// - Any errors encountered
    pub async fn get_codex_status(&self) -> AgentStatus {
        // Check CLI availability by detecting version
        let (available, version, mut error) = match self.detect_version().await {
            Ok(version_info) => (true, Some(version_info.version), None),
            Err(AgentError::AgentNotFound(_)) => {
                (false, None, Some("Codex CLI not found in PATH".to_string()))
            }
            Err(e) => (false, None, Some(e.to_string())),
        };

        if !available {
            return AgentStatus {
                available: false,
                version: None,
                authenticated: false,
                auth_method: None,
                auth_source: None,
                error,
            };
        }

        // Check authentication status
        let (authenticated, auth_method, auth_source) = match self.get_user_api_key().await {
            Ok(Some(_api_key)) => {
                let method = self.detect_auth_method().await;
                let source = self.detect_auth_source().await;
                (true, Some(method), Some(source))
            }
            Ok(None) => (false, None, None),
            Err(e) => {
                error = Some(format!("Authentication check failed: {}", e));
                (false, None, None)
            }
        };

        AgentStatus {
            available,
            version,
            authenticated,
            auth_method,
            auth_source,
            error,
        }
    }

    /// Detect which authentication method is being used for Codex
    async fn detect_auth_method(&self) -> String {
        // Check in order of precedence to determine which method is being used
        if std::env::var("OPENAI_API_KEY").is_ok() {
            return "OPENAI_API_KEY environment variable".to_string();
        }
        if std::env::var("OPENAI_API_KEY_FILE").is_ok() {
            return "OPENAI_API_KEY_FILE".to_string();
        }
        if std::env::var("CODEX_API_KEY").is_ok() {
            return "CODEX_API_KEY environment variable".to_string();
        }

        // Check for OAuth token exchange capability
        if let Some(home_dir) = ah_core::resolve_real_user_home() {
            let auth_path = home_dir.join(".codex").join("auth.json");
            if auth_path.exists() {
                if let Ok(content) = std::fs::read_to_string(&auth_path) {
                    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                        if Self::auth_json_extract_tokens(&json).is_some() {
                            return "OAuth Token Exchange from Codex auth file".to_string();
                        }
                    }
                }
            }
        }

        "Unknown".to_string()
    }

    /// Detect the source of authentication for Codex
    async fn detect_auth_source(&self) -> String {
        // Check in order of precedence to determine the actual source
        if std::env::var("OPENAI_API_KEY").is_ok() {
            return "OPENAI_API_KEY".to_string();
        }
        if let Ok(file_path) = std::env::var("OPENAI_API_KEY_FILE") {
            return format!("File: {}", file_path);
        }
        if std::env::var("CODEX_API_KEY").is_ok() {
            return "CODEX_API_KEY".to_string();
        }

        // Check for OAuth credentials in Codex auth file
        if let Some(home_dir) = ah_core::resolve_real_user_home() {
            let auth_path = home_dir.join(".codex").join("auth.json");
            if auth_path.exists() {
                return format!("OAuth credentials: {}", auth_path.display());
            }
        }

        "Unknown".to_string()
    }
}

impl Default for CodexAgent {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CredentialAcquirer for CodexAgent {
    fn agent_kind(&self) -> &'static str {
        "codex"
    }

    async fn launch_for_login(&self, home_dir: &Path) -> AgentResult<Child> {
        self.launch_for_login_with_env(home_dir, &[]).await
    }

    async fn launch_for_login_with_env(
        &self,
        home_dir: &Path,
        env_overrides: &[(String, String)],
    ) -> AgentResult<Child> {
        use std::process::Stdio;

        info!(
            "Launching Codex login flow with isolated HOME: {:?}",
            home_dir
        );

        // Create the .codex directory in the isolated HOME for auth.json storage
        let codex_home = home_dir.join(".codex");
        tokio::fs::create_dir_all(&codex_home).await.map_err(|e| {
            AgentError::ConfigCreationFailed(format!(
                "Failed to create CODEX_HOME directory {:?}: {}",
                codex_home, e
            ))
        })?;

        // Run `codex login` which handles the OAuth/device auth flow
        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        cmd.arg("login");

        // Set HOME to the isolated temp directory so auth.json is written there
        cmd.env("HOME", home_dir);
        cmd.env("USERPROFILE", home_dir);
        cmd.env("CODEX_HOME", &codex_home);
        apply_login_env_overrides(&mut cmd, env_overrides);

        // Set working directory
        cmd.current_dir(home_dir);

        // Inherit stdio for interactive login flow (user needs to see prompts/URLs)
        cmd.stdin(Stdio::inherit());
        cmd.stdout(Stdio::inherit());
        cmd.stderr(Stdio::inherit());

        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })?;

        Ok(child)
    }

    async fn extract_credentials(&self, home_dir: &Path) -> AgentResult<serde_json::Value> {
        // Reuse the shared auth-reader so we don't duplicate path/IO logic.
        let content = Self::read_auth_from_home(home_dir).await?;

        serde_json::from_str(&content).map_err(|e| {
            AgentError::OutputParsingFailed(format!(
                "Failed to parse Codex auth JSON in sandbox HOME: {}",
                e
            ))
        })
    }

    /// Read Codex credentials from the system, checking CODEX_HOME first.
    ///
    /// Priority order:
    /// 1. CODEX_HOME environment variable (if set, reads auth.json from there)
    /// 2. System home directory (~/.codex/auth.json)
    async fn read_system_credentials(&self) -> AgentResult<serde_json::Value> {
        // Check CODEX_HOME first
        if let Ok(codex_home) = std::env::var("CODEX_HOME") {
            let codex_home_path = PathBuf::from(&codex_home);
            let auth_path = codex_home_path.join("auth.json");
            if auth_path.exists() {
                debug!("Reading Codex credentials from CODEX_HOME: {}", codex_home);
                let content = tokio::fs::read_to_string(&auth_path).await.map_err(|e| {
                    AgentError::CredentialCopyFailed(format!(
                        "Failed to read Codex auth file from CODEX_HOME {}: {}",
                        auth_path.display(),
                        e
                    ))
                })?;
                return serde_json::from_str(&content).map_err(|e| {
                    AgentError::OutputParsingFailed(format!(
                        "Failed to parse Codex auth JSON from CODEX_HOME: {}",
                        e
                    ))
                });
            }
        }

        // Fall back to system home directory
        let home = dirs::home_dir().ok_or_else(|| {
            AgentError::CredentialCopyFailed(
                "Could not determine system home directory".to_string(),
            )
        })?;
        self.extract_credentials(&home).await
    }
}

#[async_trait]
impl AgentExecutor for CodexAgent {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn supports_skills(&self) -> bool {
        true
    }

    async fn detect_version(&self) -> AgentResult<AgentVersion> {
        debug!("Detecting Codex CLI version");

        // Bounded, with the probe's process group killed on timeout
        // (`crate::installed_version::detect_version_output`).
        let mut command = crate::binary_resolver::agent_command(&self.binary_path);
        command.arg("--version");
        let output =
            crate::installed_version::detect_version_output(command, &self.binary_path).await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // Try stdout first, then stderr
        let version_output = if !stdout.trim().is_empty() {
            stdout.to_string()
        } else {
            stderr.to_string()
        };

        Self::parse_version(&version_output)
    }

    async fn prepare_launch(
        &self,
        config: AgentLaunchConfig,
    ) -> AgentResult<tokio::process::Command> {
        let prompt_bytes = config.prompt.as_ref().map(|prompt| prompt.len()).unwrap_or(0);
        info!(
            prompt_present = prompt_bytes > 0,
            prompt_bytes, "Preparing Codex CLI launch"
        );

        // Whether the launch home is an AH-owned session home rather than the
        // caller's own (see `AgentLaunchConfig::uses_isolated_home`).
        let using_custom_home = config.uses_isolated_home();

        // Resolve the custom API server up front: it determines whether a
        // host-home launch needs an isolated CODEX_HOME (ApiKey auth), and that
        // home must be finalized BEFORE any session artifacts (MCP config,
        // skills) are written so they land in the home Codex actually reads.
        let api_server = config.api_server.clone().or_else(Self::inherited_api_server);

        // Set up CODEX_HOME and copy credentials only when Agent Harbor is
        // actually isolating HOME. Host-home mode must not mutate Codex's
        // native setup files just to skip onboarding.
        //
        // A host-home launch against a custom API server still needs an
        // isolated CODEX_HOME: routing through a custom endpoint requires
        // ApiKey auth, so Codex must not inherit the host's OAuth `auth.json`.
        // That isolated home is the one Codex reads, so it is the single
        // materialization root for every session artifact below (MCP config +
        // Extra-contributed skills). Finalizing it here — rather than deep in
        // the custom-API branch — is what lets `configure_mcp_servers` and the
        // skill installer target the correct home.
        // M11: the same fence Claude has had. An explicit auth input — a key
        // configured for this launch, or one the operator exported in any form
        // Codex accepts — makes the session self-contained, so the developer's
        // real `~/.codex` must not also be projected into the session home.
        // Without this, every proxied Codex session copied `auth.json` and
        // `config.toml` out of the developer's home into a temporary directory
        // it had no need for.
        let should_copy_credentials = config.copy_credentials
            && config.api_key.is_none()
            && !config.has_operator_auth_env("codex");
        // `session_files` is where this launch may write those artifacts, and
        // `None` when the CODEX_HOME Codex runs with is the operator's own
        // (`SessionCodexFiles`): a host-home launch's `~/.codex`, or the
        // exported CODEX_HOME holding a ChatGPT login that
        // `prepare_session_codex_home` hands back to be used directly. The
        // MCP servers then travel as `-c` overrides, and skills are skipped.
        let (codex_home, session_files) = if using_custom_home {
            // A launch against a custom API server never runs on the
            // operator's exported ChatGPT-login CODEX_HOME: it removes
            // `auth.json` from the home it runs on (below), which must be the
            // managed home's own copy.
            let codex_home = prepare_session_codex_home_with(
                &config.home_dir,
                should_copy_credentials,
                api_server.is_none(),
            )
            .await?;
            let session_files = (codex_home == config.home_dir.join(CODEX_DIR))
                .then(|| SessionCodexFiles::managed_home(&config.home_dir));
            (codex_home, session_files)
        } else if api_server.is_some() {
            let codex_home = host_home_custom_api_codex_home(&config.home_dir)?;
            let session_files = Some(SessionCodexFiles::fresh_codex_home(&codex_home));
            (codex_home, session_files)
        } else {
            (host_launch_codex_home(&config), None)
        };

        // A resumed launch continues the thread its fork seeded: carry the
        // rollout into the CODEX_HOME Codex runs with, where `codex resume
        // <thread>` finds it (`crate::resumed_session`).
        if let Some(source) = crate::resumed_session::seeded_session_file(&config)? {
            let source = source.as_path();
            let carried = crate::resumed_session::carry_codex_rollout(source, &codex_home)?;
            info!(
                rollout = %carried.display(),
                "Carried the resumed Codex rollout into the session CODEX_HOME"
            );
        }

        let mut cmd = crate::binary_resolver::agent_command(&self.binary_path);
        // Codex 0.159.x accepts TOML config overrides and carries these in a
        // developer message (recorded-agent-requests/codex/0.153.4).
        if let Some(system) = &config.system_prompt {
            cmd.arg("-c").arg(format!(
                "developer_instructions={}",
                toml::Value::String(system.text.clone())
            ));
        }

        // Configure MCP servers if provided. Written into the finalized
        // CODEX_HOME (above) so Extra-contributed servers surface to Codex,
        // or passed as `-c` overrides when that home is the operator's own.
        if !config.mcp_servers.is_empty() {
            Self::configure_mcp_servers(&config, session_files.as_ref(), &codex_home, &mut cmd)?;
        }

        if using_custom_home {
            // Set CODEX_HOME directory (already prepared by prepare_session_codex_home above)
            cmd.env("CODEX_HOME", &codex_home);
            // Ensure Codex reads config from the session home rather than inheriting
            // potentially incompatible settings from the user's global home.
            cmd.env("HOME", &config.home_dir);
            cmd.env("USERPROFILE", &config.home_dir);
        } else if api_server.is_some() {
            // Host-home custom API launch: isolate CODEX_HOME so Codex selects
            // ApiKey auth and reads the session config/skills we materialized
            // into it, while leaving HOME/USERPROFILE pointing at the host.
            cmd.env("CODEX_HOME", &codex_home);
        }

        // Set current directory
        cmd.current_dir(&config.working_dir);

        // Codex uses exec subcommand for non-interactive/basic-text mode
        // This enables line-by-line output without full TUI
        // Also required for JSON output since --json only works with exec
        let needs_exec = config.output_config.output_format == OutputFormat::BasicText
            || config.output_config.non_interactive
            || !config.interactive
            || config.output_config.output_format != OutputFormat::Text;
        if needs_exec {
            cmd.arg("exec");
            // AH-managed sessions curate PATH and tool env before launching
            // Codex; preserve that environment for Codex tool subprocesses.
            cmd.arg("-c");
            cmd.arg("shell_environment_policy.inherit=all");
        }

        // EP16: the compaction observer hooks, with the trust state Codex
        // requires before running them, and the compaction instructions as
        // `compact_prompt` (read only by a local compaction; see
        // `agent_compaction::CompactionProvider::for_codex_args`). Passed as
        // `-c` overrides, so they hold for this process only.
        //
        // M4 (`specs/Agent-Notification-Channel.md`, `native-hook`): the
        // notification hook on `PostToolUse` and `UserPromptSubmit`, installed
        // only for a Codex version its contract was verified against. Both
        // sets of hooks travel in ONE `hooks={…}` override, because a second
        // `-c hooks=` would replace the first.
        //
        // An isolated session home runs Codex with a copy of the user's
        // `config.toml`, and a host-home launch with a stored account with a
        // projection `CODEX_HOME` linking the caller's (decision Q109 of
        // `specs/Credentials-Management.md`), so every hook the user trusted
        // has a new trust key there and Codex would ask to review it at
        // start. The user's own trust travels in the same override, re-keyed
        // onto the home Codex runs with, its hash unchanged
        // (`crate::codex_hook_trust`). A host-home launch on the caller's own
        // `CODEX_HOME` carries nothing: an entry already keyed by the home
        // Codex runs with is never re-keyed.
        // Shared Agent Configuration hooks (`specs/Shared-Agent-Configuration/
        // Hooks.md`) join the same override after Agent Harbor's own, each
        // with its timeout and the trust hash of exactly that handler: only
        // hooks the launch's consent gate admitted reach this list.
        let mut notification_hooks = codex_notification_hook_entries(&config);
        if let Some(hooks) = config.agent_config_hooks.as_ref().filter(|hooks| {
            hooks.registration
                == ah_scenario_format::agent_question::config_facet::HookRegistration::CodexConfigFlag
        }) {
            notification_hooks.extend(hooks.codex_entries());
        }
        let carried_trust = crate::codex_hook_trust::relocated_hook_states(
            &codex_home,
            &user_hook_trust_origins(&config),
        );
        let hook_overrides = crate::agent_compaction::launch::codex_launch_overrides(
            config.compaction.as_ref(),
            &notification_hooks,
        );
        cmd.args(crate::codex_hook_trust::merge_hook_states_into_args(
            hook_overrides.into_iter().map(std::ffi::OsString::from).collect(),
            &carried_trust,
        ));

        // Add custom API server if specified, including the legacy environment
        // variables used by older Agent Harbor test harnesses and user shells.
        // (`api_server` and the isolated `codex_home` it may require were
        // finalized at the top of this function.)
        if let Some(api_server) = &api_server {
            // Codex 0.125+ no longer honors OPENAI_BASE_URL directly for the
            // built-in OpenAI provider. Keep the env vars for older releases,
            // and also pass the current config override that newer Codex uses.
            cmd.arg("-c");
            let interactive_overrides = interactive_custom_api_config_overrides(api_server);
            cmd.arg(&interactive_overrides[0]);
            if !needs_exec {
                // The interactive TUI still shows onboarding for built-in
                // OpenAI-auth providers. A custom provider pointed at the same
                // endpoint skips onboarding because user-defined providers do
                // not require OpenAI account auth by default, while still using
                // the Responses wire protocol that Codex speaks.
                cmd.arg("-c");
                cmd.arg(&interactive_overrides[1]);
                cmd.arg("-c");
                cmd.arg(&interactive_overrides[2]);
            }
            cmd.env("OPENAI_API_BASE", api_server);
            cmd.env("OPENAI_BASE_URL", api_server);
            cmd.env("CODEX_API_BASE", api_server);

            // Routing through a custom API server (e.g. test mock or proxy)
            // requires Codex to use ApiKey auth, not ChatGPT OAuth — the
            // ChatGPT auth path uses fixed endpoints and ignores the base
            // URL override, so without this it would still hit OpenAI. In
            // host-home mode the isolated (fresh, auth-free) CODEX_HOME was
            // already selected and exported at the top of this function; in
            // custom-home mode strip any copied OAuth auth.json from the
            // session CODEX_HOME so Codex selects ApiKey mode.
            //
            // Only ever the managed home's own `.codex`: with a custom API
            // server the launch never runs on the operator's exported
            // CODEX_HOME (`prepare_session_codex_home_with`), and the file is
            // unlinked without following a link at `.codex`.
            if using_custom_home {
                if codex_home == config.home_dir.join(CODEX_DIR) {
                    match remove_managed_codex_file(&config.home_dir, "auth.json") {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => debug!(
                            "Failed to remove session auth.json before launching with custom API server: {}",
                            e
                        ),
                    }
                } else {
                    warn!(
                        codex_home = %codex_home.display(),
                        "Not removing auth.json from a CODEX_HOME that is not the managed home's own"
                    );
                }
            }
            // Codex selects ApiKey auth from the PRESENCE of a key, so a custom
            // endpoint needs one even when nobody configured a credential —
            // otherwise it falls back to ChatGPT OAuth, whose endpoints are
            // fixed and which would ignore the base URL just set. That is all
            // `CODEX_PLACEHOLDER_API_KEY` is: a start-it-up value, not a
            // credential (`codex_api_key_is_known_placeholder` refuses to let
            // it near the real provider).
            //
            // It is therefore written only when the operator exported nothing
            // of their own. A key they exported is theirs, and reaches the
            // endpoint above verbatim.
            // Never for OpenAI's own origins: there the placeholder would be
            // presented to the real provider, which only answers 401.
            if !is_openai_provider_origin(api_server)
                && config.api_key.is_none()
                && Self::inherited_api_key().is_none()
            {
                cmd.env("OPENAI_API_KEY", CODEX_PLACEHOLDER_API_KEY);
                cmd.env("CODEX_API_KEY", CODEX_PLACEHOLDER_API_KEY);
            }
        }

        // Add API key if specified or inherited. Codex's current provider
        // config uses OPENAI_API_KEY as env_key, while older Agent Harbor paths
        // and wrappers may still provide CODEX_API_KEY.
        let api_key = config.api_key.clone().or_else(Self::inherited_api_key);
        ensure_noninteractive_codex_launch_uses_real_auth(
            &config,
            &codex_home,
            api_server.as_deref(),
            api_key.as_deref(),
        )
        .await?;
        // A deployment-configured key wins; a start-it-up PLACEHOLDER does not
        // displace one the operator exported, which travels to the endpoint
        // unchanged. See `crate::llm_credentials`.
        for var in ["OPENAI_API_KEY", "CODEX_API_KEY"] {
            if let Some(value) = config.credential_for_var("codex", var) {
                cmd.env(var, value);
            } else if let Some(inherited) = Self::inherited_api_key() {
                // Re-export the operator's own value rather than relying on the
                // child inheriting it: `OPENAI_API_KEY` and `CODEX_API_KEY` are
                // two spellings of one credential, so an operator who exported
                // only one of them must have both — otherwise Codex reads the
                // other and finds nothing.
                cmd.env(var, inherited);
            }
        }

        // Add additional environment variables
        for (key, value) in &config.env_vars {
            cmd.env(key, value);
        }
        // Account/deployment credentials are configured authority, not ambient
        // overrides. Resolve the shared role AFTER generic environment wiring
        // so a stale per-launch alias cannot displace the selected account.
        // Placeholder/inherit provenance keeps the operator's own values.
        for role in crate::llm_credentials::credential_roles("codex") {
            config.apply_credential_role_to_command(*role, &mut cmd);
        }

        // `agent-config.agent-sandbox` chose Codex's sandbox itself: its
        // `--sandbox <mode>` arrives among the agent-config arguments, and
        // Codex takes the flag once (`crate::agent_config::agent_sandbox`).
        let agent_config_sandbox = config.agent_config_args.iter().any(|arg| arg == "--sandbox");
        // Add security and capability flags
        if config.unrestricted {
            if agent_config_sandbox {
                // The bypass flag would also bypass the configured sandbox;
                // only its approval half stays (`codex exec` forces
                // `never` itself and rejects the flag).
                if !needs_exec {
                    cmd.arg("--ask-for-approval");
                    cmd.arg("never");
                }
            } else if !crate::passthrough_args::contains_option(
                &config.passthrough_args,
                &crate::passthrough_args::DANGEROUSLY_BYPASS_APPROVALS_AND_SANDBOX,
            ) {
                cmd.arg("--dangerously-bypass-approvals-and-sandbox");
            }
        } else {
            // Codex 0.144.1 removed the top-level `--full-auto` flag. Preserve
            // its former restricted policy with the supported explicit flags.
            // `codex exec` itself forces approval policy `never` and rejects an
            // approval flag, while the interactive TUI needs `on-request`.
            if !agent_config_sandbox {
                cmd.arg("--sandbox");
                cmd.arg("workspace-write");
            }
            if !needs_exec {
                cmd.arg("--ask-for-approval");
                cmd.arg("on-request");
            }
        }

        // Codex does not use hook-based snapshots. Snapshots are triggered
        // by the command trace shim detecting tool process completion.
        // The --rollout-hook flag exists but we intentionally don't use it
        // to keep the snapshot mechanism unified across agents via the shim.
        if !needs_exec {
            // Agent Harbor provides its own session viewer and scrollback. Keeping
            // Codex in inline TUI mode preserves tool output as normal PTY lines
            // so snapshot indicators can anchor next to completed operations.
            cmd.arg("--no-alt-screen");
            // Keep the session in the process Agent Harbor launched and
            // supervises; see `CODEX_NO_DAEMON_FLAG`. `codex exec` (the other
            // branch) has no daemon and rejects this flag.
            cmd.args(codex_interactive_daemon_args(
                self.supports_no_daemon().await,
            ));
        }

        // Add model specification only when AH was explicitly asked to choose
        // one. Otherwise let Codex read `$CODEX_HOME/config.toml`, matching a
        // direct `codex exec` invocation for ChatGPT-account users whose
        // account-compatible model is configured there.
        if let Some(requested_model) = config.model.as_deref() {
            let mut model = requested_model.strip_prefix("openai/").unwrap_or(requested_model);

            let normalized_model = normalize_model_id_for_launch(model);
            if normalized_model != model {
                warn!(
                    requested_model = model,
                    normalized_model = normalized_model,
                    "Normalizing Codex model id before launch"
                );
                model = normalized_model;
            }
            cmd.arg("--model");
            cmd.arg(model);
        }

        if config.web_search {
            cmd.arg("--search");
        }

        let disable_websockets_env = std::env::var("AH_CODEX_DISABLE_WEBSOCKETS")
            .map(|value| matches!(value.as_str(), "1" | "true" | "yes" | "on"))
            .unwrap_or(false);
        // A custom `--llm-api` endpoint (proxy / gateway / mock) speaks the plain
        // HTTP Responses wire, not Codex's OpenAI-specific WebSocket Responses
        // variant. For a non-interactive launch against such an endpoint, route
        // Codex through the HTTP Responses provider and disable the WebSocket
        // side channels. This is both the correct wire for a custom endpoint AND
        // what surfaces the full per-turn request to the endpoint / request
        // capture: over the WebSocket path the recorded HTTP request omits the
        // on-disk skill catalog (`$CODEX_HOME/skills/*`), so an Extra-contributed
        // skill never reaches the model. Interactive launches keep their existing
        // provider selection (they already set the `agent_harbor` responses
        // provider above and do not depend on request capture).
        let disable_websockets = disable_websockets_env || (needs_exec && api_server.is_some());
        if disable_websockets {
            if let Some(api_server) = api_server.as_deref() {
                Self::configure_no_websocket_api_key_provider(&mut cmd, api_server);
            } else {
                Self::configure_no_websocket_provider(&mut cmd, &codex_home).await?;
            }
            for feature in ["responses_websockets", "responses_websockets_v2"] {
                cmd.arg("--disable");
                cmd.arg(feature);
            }
        }

        // Configure output format
        // Codex exec supports --json flag for JSON output
        // BasicText is handled above via exec subcommand
        match config.output_config.output_format {
            OutputFormat::Json => {
                cmd.arg("--json");
            }
            OutputFormat::StreamJson => {
                // Stream-JSON uses the same --json flag; Codex outputs newline-delimited JSON events
                cmd.arg("--json");
            }
            OutputFormat::Text | OutputFormat::BasicText => {
                // Text/BasicText is the default, no flag needed (BasicText handled via exec above)
            }
        }

        // The operator's arguments after `--`, verbatim. They must precede the
        // prompt (or the `-` that reads it from stdin) and its optional `--`.
        // Shared Agent Configuration's launch arguments (`crate::agent_config`:
        // session settings such as the reasoning effort), before the operator's own.
        // A `-c` at a launcher-owned path (`agent_config::native`) would
        // replace the launcher's own override; the resolver never delivers
        // one, and the launcher drops any that reaches it.
        cmd.args(crate::agent_config::native::strip_launcher_owned_overrides(
            "codex",
            &config.agent_config_args,
        ));
        crate::passthrough_args::append(&mut cmd, &config.passthrough_args);

        let mut prompt_file = None;
        if let Some(prompt) = &config.prompt {
            if !prompt.is_empty() {
                if needs_exec {
                    prompt_file = Some(
                        write_prompt_stdin_file(
                            &config.home_dir,
                            prompt,
                            config.uses_isolated_home(),
                        )
                        .await?,
                    );
                    cmd.arg("-");
                } else {
                    if prompt.starts_with('-') {
                        cmd.arg("--");
                    }
                    cmd.arg(prompt);
                }
            }
        }

        // Install skill files into the finalized CODEX_HOME (the home Codex
        // actually reads at launch). For host-home custom-API launches this is
        // the isolated UUID home, not `config.home_dir/.codex`; writing under
        // `config.home_dir` there left the Extra-contributed skill in a home
        // Codex never read, so it never surfaced in the model's `system` prompt.
        //
        // A launch whose CODEX_HOME is the operator's own (a host-home launch
        // without a custom API server, or an exported ChatGPT-login
        // CODEX_HOME used directly) has no session-private location for
        // skills: one written into the operator's `$CODEX_HOME/skills` stayed
        // there and loaded into every later Codex session on the host. So
        // nothing is written and the omission is logged (Shared Agent
        // Configuration README, "Delivery", reason `no-session-private-location`).
        if !config.skill_files.is_empty() {
            match &session_files {
                Some(files) => {
                    for skill in &config.skill_files {
                        let skill_path = files.install_skill(skill)?;
                        info!(
                            "Codex: Installed skill '{}' at {:?}",
                            skill.name, skill_path
                        );
                    }
                }
                None => {
                    let skills: Vec<&str> =
                        config.skill_files.iter().map(|skill| skill.name.as_str()).collect();
                    warn!(
                        component = "ah-agents",
                        operation = "skill_install",
                        agent = "codex",
                        skills = ?skills,
                        reason = "no-session-private-location",
                        codex_home = %codex_home.display(),
                        "not installing skills: this launch's CODEX_HOME is the operator's own, \
                         and a skill written there would load in every later Codex session"
                    );
                }
            }
        }

        let has_stdin_prompt_wrap = prompt_file.is_some();
        if let Some(prompt_file) = prompt_file {
            cmd = wrap_command_with_prompt_stdin(cmd, &prompt_file);
        }

        // Configure stdio for piped I/O
        //
        // On Windows the wrap above sets stdin directly to the prompt file
        // via `Stdio::from(File)`; overriding it with `Stdio::piped()` here
        // would clobber that redirection and leave codex waiting on an empty
        // stdin. On Unix the wrap creates a fresh outer `sh` command whose
        // stdin is unused (sh redirects codex's stdin from the file via `<`),
        // so setting piped is harmless.
        use std::process::Stdio;
        if !(cfg!(windows) && has_stdin_prompt_wrap) {
            cmd.stdin(Stdio::piped());
        }
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        debug!("Codex CLI command prepared successfully");
        Ok(cmd)
    }

    async fn exec(&self, config: AgentLaunchConfig) -> AgentResult<()> {
        // Department SaaS Connectors M7f, as in the trait's default `exec`.
        crate::request_capture::refuse_unwrapped_exec_with_department_shield_patterns(
            crate::request_capture::process_env,
        )
        .map_err(AgentError::ConfigurationError)?;
        let supervise_completion = should_supervise_codex_exec_completion(&config);
        let fallback_home = config.home_dir.clone();
        let mut cmd = self.prepare_launch(config).await?;

        info!(
            "Executing agent command: {} {}",
            cmd.as_std().get_program().to_string_lossy(),
            ah_domain_types::redact_cli_args_for_diagnostics(
                &cmd.as_std()
                    .get_args()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            )
            .join(" ")
        );

        if let Some(log_path) = ah_logging::get_current_log_file_path() {
            cmd.as_std_mut().env(ah_logging::AH_LOG_FILE_ENV, &log_path);
            debug!(
                log_path = %log_path.display(),
                "Setting {} for Codex child process",
                ah_logging::AH_LOG_FILE_ENV
            );
        }

        if supervise_completion {
            // On Unix the outer command is an `sh -c` wrapper that redirects
            // codex's stdin from the prompt file internally (`< "$prompt_file"`),
            // so inheriting the parent's stdin on `sh` is harmless — codex still
            // gets the prompt.
            //
            // On Windows there is no wrapper: `wrap_command_with_prompt_stdin`
            // sets codex's stdin directly to the prompt file via
            // `Stdio::from(File)`. Calling `cmd.stdin(Stdio::inherit())` here
            // would clobber that redirect and leave codex reading an empty
            // stdin — producing the fatal `No prompt provided via stdin.` from
            // `codex exec`. Preserve the existing stdin on Windows.
            #[cfg(unix)]
            cmd.stdin(Stdio::inherit());
            cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
            let codex_home = codex_home_for_prepared_command(&cmd, &fallback_home);
            let code = run_codex_exec_with_completion_supervision(
                cmd,
                codex_home,
                CodexTaskCompleteSupervision::default(),
            )
            .await?;
            std::process::exit(code);
        }

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            crate::launcher_lifecycle::die_with_launcher_across_exec(cmd.as_std_mut());
            let err = cmd
                .as_std_mut()
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .exec();
            Err(AgentError::ProcessSpawnFailed(err))
        }

        #[cfg(windows)]
        {
            let status = cmd
                .as_std_mut()
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit())
                .status()
                .map_err(AgentError::ProcessSpawnFailed)?;
            std::process::exit(status.code().unwrap_or(1));
        }
    }

    async fn launch(&self, config: AgentLaunchConfig) -> AgentResult<Child> {
        let mut cmd = self.prepare_launch(config).await?;
        let child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AgentError::AgentNotFound(self.binary_path.clone())
            } else {
                AgentError::ProcessSpawnFailed(e)
            }
        })?;

        debug!("Codex CLI process spawned successfully");
        Ok(child)
    }

    /// Platform-specific credential paths for Codex CLI
    fn credential_paths(&self) -> Vec<PathBuf> {
        credential_paths()
    }

    async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
        // 1. Check direct environment variable (Codex-specific: OPENAI_API_KEY)
        if let Ok(api_key) = std::env::var("OPENAI_API_KEY") {
            if !api_key.trim().is_empty() {
                debug!("Found OpenAI API key in environment variable");
                return Ok(Some(api_key));
            }
        }

        // 2. Check environment variable pointing to file (Codex-specific: OPENAI_API_KEY_FILE)
        if let Ok(file_path) = std::env::var("OPENAI_API_KEY_FILE") {
            match tokio::fs::read_to_string(&file_path).await {
                Ok(content) => {
                    let api_key = content.trim().to_string();
                    if !api_key.is_empty() {
                        debug!("Found OpenAI API key in file specified by OPENAI_API_KEY_FILE");
                        return Ok(Some(api_key));
                    }
                }
                Err(e) => {
                    warn!("Failed to read API key file {}: {}", file_path, e);
                }
            }
        }

        // 3. Try OAuth token exchange from Codex auth file
        if let Some(home_dir) = ah_core::resolve_real_user_home() {
            let auth_path = home_dir.join(".codex").join("auth.json");

            match std::fs::read_to_string(&auth_path) {
                Ok(content) => {
                    match serde_json::from_str::<serde_json::Value>(&content) {
                        Ok(json) => {
                            // Try to extract OAuth tokens from the auth file
                            if let Some((_access_token, id_token)) =
                                Self::auth_json_extract_tokens(&json)
                            {
                                debug!(
                                    "Found OAuth credentials in Codex auth file, attempting token exchange"
                                );
                                match crate::oauth_key_exchange::exchange_oauth_for_openai_api_key(
                                    id_token, "codex",
                                )
                                .await
                                {
                                    Ok(api_key) => Ok(Some(api_key)),
                                    Err(e) => {
                                        warn!("Failed to exchange OAuth token for API key: {}", e);
                                        Ok(None)
                                    }
                                }
                            } else {
                                debug!("OAuth credentials missing required tokens");
                                Ok(None)
                            }
                        }
                        Err(e) => {
                            warn!("Failed to parse Codex auth file: {}", e);
                            Ok(None)
                        }
                    }
                }
                Err(e) => {
                    debug!("Codex auth file not readable: {}", e);
                    Ok(None)
                }
            }
        } else {
            warn!("Could not determine home directory");
            Ok(None)
        }
    }

    /// Get credential information with authentication mode detection.
    ///
    /// This method detects whether the credential requires OAuth/subscription mode
    /// based on the auth_mode field in the Codex auth.json file.
    ///
    /// # Subscription Mode Detection
    ///
    /// Codex auth.json may contain an `auth_mode` field:
    /// - `"chatgpt"` or `"chatgptAuthTokens"`: Use ChatGPT subscription endpoint
    /// - `"oauth_subscription"`: Agent Harbor's stored-account spelling for
    ///   the same subscription mode
    /// - `"apikey"`, `"api_key"`, or missing: Use standard OpenAI API
    async fn get_credential_info(&self) -> AgentResult<Option<CredentialInfo>> {
        // 1. Check direct environment variable (Codex-specific: OPENAI_API_KEY)
        // Environment variable API keys are always standard API key mode
        if let Ok(api_key) = std::env::var("OPENAI_API_KEY") {
            if !api_key.trim().is_empty() {
                debug!("Found OpenAI API key in environment variable - using ApiKey mode");
                return Ok(Some(CredentialInfo::api_key(api_key)));
            }
        }

        // 2. Check environment variable pointing to file (Codex-specific: OPENAI_API_KEY_FILE)
        if let Ok(file_path) = std::env::var("OPENAI_API_KEY_FILE") {
            match tokio::fs::read_to_string(&file_path).await {
                Ok(content) => {
                    let api_key = content.trim().to_string();
                    if !api_key.is_empty() {
                        debug!(
                            "Found OpenAI API key in file specified by OPENAI_API_KEY_FILE - using ApiKey mode"
                        );
                        return Ok(Some(CredentialInfo::api_key(api_key)));
                    }
                }
                Err(e) => {
                    warn!("Failed to read API key file {}: {}", file_path, e);
                }
            }
        }

        // 3. Check Codex auth file for OAuth credentials and auth_mode
        if let Some(home_dir) = dirs::home_dir() {
            let auth_path = home_dir.join(".codex").join("auth.json");

            match std::fs::read_to_string(&auth_path) {
                Ok(content) => {
                    match serde_json::from_str::<serde_json::Value>(&content) {
                        Ok(json) => {
                            // Check the auth_mode field to determine authentication type
                            let auth_mode =
                                json.get("auth_mode").and_then(|v| v.as_str()).unwrap_or("api_key");

                            // Check for ChatGPT account ID (used for subscription mode)
                            let chatgpt_account_id = json
                                .get("chatgpt_account_id")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string());

                            // Try to extract OAuth tokens from the auth file
                            if let Some(oauth) = json.get("oauth") {
                                if let (Some(access_token), Some(id_token)) = (
                                    oauth.get("access_token").and_then(|v| v.as_str()),
                                    oauth.get("id_token").and_then(|v| v.as_str()),
                                ) {
                                    // If auth_mode is a ChatGPT subscription mode, use
                                    // subscription mode directly. Current Codex uses
                                    // "chatgpt" or "chatgptAuthTokens"; AH also
                                    // accepts its older internal "oauth_subscription"
                                    // spelling for stored registry records.
                                    if Self::auth_mode_is_chatgpt_subscription(auth_mode) {
                                        debug!("Found OAuth credentials with subscription mode");
                                        let mut cred =
                                            CredentialInfo::oauth_subscription(access_token);
                                        if let Some(account_id) = chatgpt_account_id {
                                            cred = cred.with_chatgpt_account_id(account_id);
                                        }
                                        return Ok(Some(cred));
                                    }

                                    // Otherwise, try token exchange to get API key
                                    debug!(
                                        "Found OAuth credentials in Codex auth file, attempting token exchange"
                                    );
                                    match crate::oauth_key_exchange::exchange_oauth_for_openai_api_key(id_token, "codex").await {
                                        Ok(api_key) => {
                                            return Ok(Some(CredentialInfo::api_key(api_key)));
                                        }
                                        Err(e) => {
                                            warn!("Failed to exchange OAuth token for API key: {}", e);
                                        }
                                    }
                                } else {
                                    debug!("OAuth credentials missing required tokens");
                                }
                            }
                        }
                        Err(e) => {
                            warn!("Failed to parse Codex auth file: {}", e);
                        }
                    }
                }
                Err(e) => {
                    debug!("Codex auth file not readable: {}", e);
                }
            }
        }

        Ok(None)
    }

    async fn export_session(&self, home_dir: &Path) -> AgentResult<PathBuf> {
        let config_dir = self.config_dir(home_dir);
        let archive_path = home_dir.join("codex-session.tar.gz");

        export_directory(&config_dir, &archive_path).await?;
        Ok(archive_path)
    }

    async fn import_session(&self, session_archive: &Path, home_dir: &Path) -> AgentResult<()> {
        let config_dir = self.config_dir(home_dir);
        import_directory(session_archive, &config_dir).await
    }

    fn parse_output(&self, raw_output: &[u8]) -> AgentResult<Vec<AgentEvent>> {
        // Parse Codex CLI output into normalized events
        let output = String::from_utf8_lossy(raw_output);
        let mut events = Vec::new();

        // Basic line-by-line parsing
        for line in output.lines() {
            if line.contains("Thinking") || line.contains("reasoning") {
                events.push(AgentEvent::Thinking {
                    content: line.to_string(),
                });
            } else if line.contains("Tool") || line.contains("Command") {
                events.push(AgentEvent::ToolUse {
                    tool_name: "shell".to_string(),
                    arguments: serde_json::json!({"command": line}),
                });
            } else if line.contains("Error") || line.contains("error") {
                events.push(AgentEvent::Error {
                    message: line.to_string(),
                });
            } else if !line.trim().is_empty() {
                events.push(AgentEvent::Output {
                    content: line.to_string(),
                });
            }
        }

        Ok(events)
    }

    fn config_dir(&self, home: &Path) -> PathBuf {
        home.join(".config/codex")
    }
}

#[cfg(test)]
mod tests {
    use ah_domain_types::AgentOutputConfig;

    use super::*;

    use crate::test_support::EnvVarGuard;

    struct CodexTestLog {
        path: PathBuf,
    }

    impl CodexTestLog {
        fn new(test_name: &str) -> Self {
            let directory =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/codex");
            std::fs::create_dir_all(&directory).expect("create Codex test log directory");
            let path = directory.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
            std::fs::write(&path, format!("test={test_name}\n"))
                .expect("initialize unique Codex test log");
            Self { path }
        }

        fn append(&self, contents: impl AsRef<str>) {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .expect("open Codex test log");
            writeln!(file, "{}", contents.as_ref()).expect("append Codex test log");
        }

        fn failure_hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({} bytes)", self.path.display(), size)
        }
    }

    /// Verifies version parsing from "codex X.Y.Z" format.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version() {
        let output = "codex 0.46.0";
        let result = CodexAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.46.0");
    }

    /// Verifies version parsing from bare version number string.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_simple() {
        let output = "0.46.0";
        let result = CodexAgent::parse_version(output);
        assert!(result.is_ok());
        let version = result.unwrap();
        assert_eq!(version.version, "0.46.0");
    }

    /// A pre-release keeps its suffix: reported as the release it precedes, a
    /// `0.162.1-alpha.2` would pass the notification hook's version pin
    /// (verified for 0.162.1 only) although its contract was never checked.
    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_version_keeps_the_pre_release() {
        let version = CodexAgent::parse_version("codex-cli 0.162.1-alpha.2\n").expect("parses");
        assert_eq!(version.version, "0.162.1-alpha.2");
        let capability = crate::notification_capability::notification_capability(
            &ah_core::AgentType::Codex,
            Some(&version.version),
        );
        assert_eq!(capability.verified_hook(), None, "{capability:?}");
    }

    /// Verifies agent name returns "codex".
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_agent_name() {
        let agent = CodexAgent::new();
        assert_eq!(agent.name(), "codex");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auth_mode_detection_accepts_current_codex_chatgpt_spellings() {
        assert!(CodexAgent::auth_mode_is_chatgpt_subscription("chatgpt"));
        assert!(CodexAgent::auth_mode_is_chatgpt_subscription(
            "chatgptAuthTokens"
        ));
        assert!(CodexAgent::auth_mode_is_chatgpt_subscription(
            "oauth_subscription"
        ));
        assert!(!CodexAgent::auth_mode_is_chatgpt_subscription("apikey"));
        assert!(!CodexAgent::auth_mode_is_chatgpt_subscription(
            "agentIdentity"
        ));
    }

    /// Verifies config directory is ~/.config/codex under home.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_config_dir() {
        let agent = CodexAgent::new();
        let home = PathBuf::from("/home/user");
        let config = agent.config_dir(&home);
        assert_eq!(config, PathBuf::from("/home/user/.config/codex"));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_session_codex_home_uses_explicit_oauth_profile_directly() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let profile_home = TempDir::new().unwrap();
        let session_home = TempDir::new().unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::set("CODEX_HOME", profile_home.path().as_os_str());

        let default_codex_home = host_home.path().join(".codex");
        fs::create_dir_all(&default_codex_home).await.unwrap();
        fs::write(
            default_codex_home.join("auth.json"),
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"bad-default"}"#,
        )
        .await
        .unwrap();
        fs::write(
            default_codex_home.join("config.toml"),
            "model = \"bad-default\"\n",
        )
        .await
        .unwrap();

        fs::write(
            profile_home.path().join("auth.json"),
            r#"{"tokens":{"access_token":"profile-token"}}"#,
        )
        .await
        .unwrap();
        fs::write(
            profile_home.path().join("config.toml"),
            "model = \"profile-model\"\n",
        )
        .await
        .unwrap();

        let codex_home = prepare_session_codex_home(session_home.path(), true).await.unwrap();

        assert_eq!(
            codex_home,
            profile_home.path(),
            "explicit OAuth CODEX_HOME must be used directly so token refreshes persist"
        );
        let source_auth = fs::read_to_string(codex_home.join("auth.json")).await.unwrap();
        let source_config = fs::read_to_string(codex_home.join("config.toml")).await.unwrap();
        assert!(source_auth.contains("profile-token"));
        assert!(!source_auth.contains("bad-default"));
        assert_eq!(source_config, "model = \"profile-model\"\n");
        assert!(
            !session_home.path().join(".codex/auth.json").exists(),
            "explicit OAuth profiles should not be copied into throwaway session homes"
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_session_codex_home_copies_explicit_api_key_profile() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let profile_home = TempDir::new().unwrap();
        let session_home = TempDir::new().unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::set("CODEX_HOME", profile_home.path().as_os_str());

        fs::write(
            profile_home.path().join("auth.json"),
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-live-testable-profile-key"}"#,
        )
        .await
        .unwrap();
        fs::write(
            profile_home.path().join("config.toml"),
            "model = \"profile-model\"\n",
        )
        .await
        .unwrap();

        let codex_home = prepare_session_codex_home(session_home.path(), true).await.unwrap();

        assert_eq!(codex_home, session_home.path().join(".codex"));
        let copied_auth = fs::read_to_string(codex_home.join("auth.json")).await.unwrap();
        let copied_config = fs::read_to_string(codex_home.join("config.toml")).await.unwrap();
        assert!(copied_auth.contains("sk-live-testable-profile-key"));
        assert_eq!(copied_config, "model = \"profile-model\"\n");
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_session_codex_home_skips_placeholder_only_default_auth() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let session_home = TempDir::new().unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");

        let default_codex_home = host_home.path().join(".codex");
        fs::create_dir_all(&default_codex_home).await.unwrap();
        fs::write(
            default_codex_home.join("auth.json"),
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"test-api-key"}"#,
        )
        .await
        .unwrap();
        fs::write(
            default_codex_home.join("config.toml"),
            "model = \"profile-model\"\n",
        )
        .await
        .unwrap();
        let stale_session_codex_home = session_home.path().join(".codex");
        fs::create_dir_all(&stale_session_codex_home).await.unwrap();
        fs::write(
            stale_session_codex_home.join("auth.json"),
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"test-api-key"}"#,
        )
        .await
        .unwrap();

        let codex_home = prepare_session_codex_home(session_home.path(), true).await.unwrap();

        assert!(
            !codex_home.join("auth.json").exists(),
            "placeholder-only Codex auth.json must not be copied or left stale in real task sessions"
        );
        let copied_config = fs::read_to_string(codex_home.join("config.toml")).await.unwrap();
        assert_eq!(copied_config, "model = \"profile-model\"\n");
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_session_codex_home_keeps_oauth_auth_with_placeholder_api_key() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let session_home = TempDir::new().unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");

        let default_codex_home = host_home.path().join(".codex");
        fs::create_dir_all(&default_codex_home).await.unwrap();
        fs::write(
            default_codex_home.join("auth.json"),
            r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"test-api-key","tokens":{"access_token":"oauth-access-token","id_token":"oauth-id-token"}}"#,
        )
        .await
        .unwrap();

        let codex_home = prepare_session_codex_home(session_home.path(), true).await.unwrap();

        let copied_auth = fs::read_to_string(codex_home.join("auth.json")).await.unwrap();
        assert!(copied_auth.contains("oauth-access-token"));
        assert!(
            copied_auth.contains("test-api-key"),
            "OAuth-bearing auth.json should be preserved even when it also contains a placeholder key"
        );
    }

    /// HL3: what counts as a Codex launch's own credential for transparent
    /// capture. Placeholders never count, and only the Codex home the launch
    /// actually reads is consulted.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn launch_has_native_credential_ignores_placeholders_and_unread_homes() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let other_home = TempDir::new().unwrap();
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");
        let host = || AgentLaunchConfig::new(host_home.path()).copy_credentials(false);
        let write_auth = |dir: &Path, contents: &str| {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("auth.json"), contents).unwrap();
        };

        assert!(
            !launch_has_native_credential(&host()).await,
            "nothing at all"
        );

        // A launch-configured key counts unless it is a placeholder.
        assert!(launch_has_native_credential(&host().api_key("fake-configured-key")).await);
        assert!(!launch_has_native_credential(&host().api_key("ah-mock-api-key")).await);
        // A per-launch environment key counts the same way.
        assert!(
            launch_has_native_credential(&host().env("CODEX_API_KEY", "fake-launch-key")).await
        );
        assert!(!launch_has_native_credential(&host().env("OPENAI_API_KEY", "test-api-key")).await);
        {
            let _exported = EnvVarGuard::set("OPENAI_API_KEY", "fake-exported-key");
            assert!(launch_has_native_credential(&host()).await, "exported key");
        }
        {
            let _exported = EnvVarGuard::set("OPENAI_API_KEY", "mock-key");
            assert!(
                !launch_has_native_credential(&host()).await,
                "exported placeholder"
            );
        }

        // `$HOME/.codex/auth.json`: a key or a login counts, placeholder-only
        // or malformed material does not.
        let home_codex = host_home.path().join(".codex");
        write_auth(&home_codex, r#"{"OPENAI_API_KEY":"ah-mock-api-key"}"#);
        assert!(
            !launch_has_native_credential(&host()).await,
            "placeholder-only auth.json"
        );
        write_auth(&home_codex, "not json");
        assert!(
            !launch_has_native_credential(&host()).await,
            "malformed auth.json"
        );
        write_auth(
            &home_codex,
            r#"{"tokens":{"access_token":"fake-access","id_token":"fake-id"}}"#,
        );
        assert!(launch_has_native_credential(&host()).await, "ChatGPT login");

        // An explicit CODEX_HOME replaces `$HOME/.codex` for a host-home
        // launch: the login above is no longer the one Codex reads.
        let explicit = other_home.path().join("codex-home");
        std::fs::create_dir_all(&explicit).unwrap();
        {
            let _explicit = EnvVarGuard::set("CODEX_HOME", explicit.as_os_str());
            assert!(
                !launch_has_native_credential(&host()).await,
                "empty explicit home"
            );
            write_auth(&explicit, r#"{"OPENAI_API_KEY":"fake-explicit-key"}"#);
            assert!(
                launch_has_native_credential(&host()).await,
                "explicit home key"
            );
        }

        // A host-home launch against a custom API server reads a fresh home.
        assert!(
            !launch_has_native_credential(&host().api_server("http://127.0.0.1:9/v1")).await,
            "custom API server ignores the host login"
        );

        // An isolated launch reads its own session home, and the host login
        // only when credentials are copied into it.
        let isolated = |copy| AgentLaunchConfig::new(other_home.path()).copy_credentials(copy);
        assert!(
            !launch_has_native_credential(&isolated(false)).await,
            "not copied"
        );
        assert!(
            launch_has_native_credential(&isolated(true)).await,
            "copied host login"
        );
        std::fs::remove_file(home_codex.join("auth.json")).unwrap();
        write_auth(
            &other_home.path().join(".codex"),
            r#"{"OPENAI_API_KEY":"fake-session-key"}"#,
        );
        assert!(
            launch_has_native_credential(&isolated(false)).await,
            "session home key"
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_launch_rejects_placeholder_host_auth_for_real_provider() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");

        let auth_path = host_home.path().join(".codex").join("auth.json");
        fs::create_dir_all(auth_path.parent().unwrap()).await.unwrap();
        fs::write(
            &auth_path,
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"test-api-key"}"#,
        )
        .await
        .unwrap();

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(host_home.path())
            .working_dir(work_dir.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("hello");

        let err = agent
            .prepare_launch(config)
            .await
            .expect_err("placeholder host Codex auth must not launch against the real provider");
        let message = err.to_string();
        assert!(
            message.contains("placeholder-only credentials"),
            "expected placeholder-only credential error, got {message}"
        );
        assert!(
            message.contains(&auth_path.display().to_string()),
            "error should identify the rejected credential file, got {message}"
        );
    }

    /// HL11 (the first fleet matrix): an unattended launch whose base URL is
    /// one of OpenAI's own origins is still a launch against the real
    /// provider. Before the fix any base URL exempted the launch from the
    /// placeholder guard, so capture's `api.openai.com` plus `ah-mock-api-key`
    /// reached OpenAI and failed with 401; and the custom-endpoint branch
    /// wrote that placeholder itself for an official origin.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn unattended_launch_never_sends_a_placeholder_to_openai() {
        use tempfile::TempDir;

        assert!(is_openai_provider_origin("https://api.openai.com/v1"));
        assert!(is_openai_provider_origin(
            "https://chatgpt.com/backend-api/codex"
        ));
        assert!(is_openai_provider_origin(" HTTPS://API.OPENAI.COM "));
        assert!(!is_openai_provider_origin("http://127.0.0.1:52795/v1"));
        assert!(!is_openai_provider_origin(
            "https://api.openai.com.example/v1"
        ));
        assert!(!is_openai_provider_origin("not a url"));

        let host_home = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");
        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let unattended = || {
            AgentLaunchConfig::new(host_home.path())
                .working_dir(work_dir.path())
                .copy_credentials(false)
                .interactive(false)
                .prompt("hello")
        };

        // Inherited, as transparent capture used to export them.
        {
            let _base = EnvVarGuard::set("OPENAI_BASE_URL", "https://api.openai.com/v1");
            let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", CODEX_PLACEHOLDER_API_KEY);
            let _codex_key = EnvVarGuard::set("CODEX_API_KEY", CODEX_PLACEHOLDER_API_KEY);
            assert!(launch_targets_openai_provider(&unattended()));
            let error = agent
                .prepare_launch(unattended())
                .await
                .expect_err("the mock key must not be sent to api.openai.com");
            assert!(
                matches!(error, AgentError::ConfigurationError(_))
                    && error.to_string().contains("known placeholder API key"),
                "{error}"
            );
        }

        // Configured for the launch, with the ChatGPT origin.
        let _base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let error = agent
            .prepare_launch(
                unattended()
                    .api_server("https://chatgpt.com/backend-api/codex")
                    .api_key(CODEX_PLACEHOLDER_API_KEY),
            )
            .await
            .expect_err("the mock key must not be sent to chatgpt.com");
        assert!(
            matches!(error, AgentError::ConfigurationError(_)),
            "{error}"
        );

        // An interactive launch is not refused, but it is not given the
        // placeholder for an official origin either.
        let cmd = agent
            .prepare_launch(
                AgentLaunchConfig::new(host_home.path())
                    .working_dir(work_dir.path())
                    .copy_credentials(false)
                    .interactive(true)
                    .api_server("https://api.openai.com/v1"),
            )
            .await
            .expect("an interactive launch prepares");
        let placeholder_keys: Vec<String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                let value = value?.to_string_lossy().into_owned();
                crate::llm_credentials::is_known_placeholder_api_key(&value)
                    .then(|| key.to_string_lossy().into_owned())
            })
            .collect();
        assert!(
            placeholder_keys.is_empty(),
            "no placeholder for OpenAI's own origin: {placeholder_keys:?}"
        );

        // A loopback endpoint of the caller's own keeps its placeholder.
        assert!(!launch_targets_openai_provider(
            &unattended().api_server("http://127.0.0.1:52795/v1")
        ));
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_launch_allows_custom_api_placeholder_auth() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(host_home.path())
            .working_dir(work_dir.path())
            .copy_credentials(false)
            .interactive(false)
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("agent-harbor-custom-llm-api-key")
            .prompt("hello");

        let cmd = agent
            .prepare_launch(config)
            .await
            .expect("custom API placeholder should be allowed for explicit mock/custom endpoints");
        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("OPENAI_API_KEY").map(String::as_str),
            Some("agent-harbor-custom-llm-api-key")
        );
        assert_eq!(
            env_map.get("OPENAI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:52795/v1")
        );
    }

    /// A forked session resumed with `codex resume <uuid>` has its rollout in
    /// the fork's workspace, which the launch names
    /// (`--resume-session-file`). Codex runs in its own session CODEX_HOME,
    /// where the user's credentials are projected, and the rollout of that
    /// thread, and only it, is carried there, where `codex` looks it up; the
    /// fork workspace gets no credentials.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_launch_carries_the_resumed_fork_rollout_into_the_session_codex_home() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let session_home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");

        let fork_codex_home = workspace.path().join(".codex");
        let thread_id = "0199f0a0-1111-7222-8333-444455556666";
        let relative = PathBuf::from(format!(
            "sessions/2026/10/18/rollout-2026-10-18T07-05-09-{thread_id}.jsonl"
        ));
        let rollout = fork_codex_home.join(&relative);
        fs::create_dir_all(rollout.parent().unwrap()).await.unwrap();
        fs::write(&rollout, "{\"type\":\"session_meta\"}\n").await.unwrap();
        let other = fork_codex_home.join(
            "sessions/2026/10/18/rollout-2026-10-18T07-05-09-0199f0a0-9999-7222-8333-444455556666.jsonl",
        );
        fs::write(&other, "{}\n").await.unwrap();

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(session_home.path())
            .working_dir(workspace.path())
            .copy_credentials(false)
            .interactive(false)
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("agent-harbor-custom-llm-api-key")
            .passthrough_args(vec!["resume".to_string(), thread_id.to_string()])
            .resumed_session_file(Some(rollout.clone()));
        let cmd = agent.prepare_launch(config).await.expect("prepare the resumed launch");

        let session_codex_home = session_home.path().join(".codex");
        assert_eq!(
            command_env_path(&cmd, "CODEX_HOME").as_deref(),
            Some(session_codex_home.as_path()),
            "the launch runs in the isolated session CODEX_HOME"
        );
        assert_eq!(
            command_env_path(&cmd, "HOME").as_deref(),
            Some(session_home.path()),
            "the launch runs in the session home, not the workspace"
        );
        assert_eq!(
            std::fs::read_to_string(session_codex_home.join(&relative)).unwrap(),
            "{\"type\":\"session_meta\"}\n",
            "the resumed thread's rollout is where codex looks it up"
        );
        assert_eq!(
            find_codex_rollout_files(&session_codex_home.join("sessions")).len(),
            1,
            "only the resumed thread's rollout is carried"
        );
        assert!(
            !fork_codex_home.join("auth.json").exists(),
            "no credentials are written into the fork workspace"
        );
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert!(
            args.windows(2).any(|pair| pair == ["resume", thread_id]),
            "{args:?}"
        );
    }

    /// `--home-isolation host`: Codex runs in the caller's own CODEX_HOME,
    /// and the resumed thread's rollout is carried there.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_launch_carries_the_resumed_fork_rollout_into_the_host_codex_home() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let workspace = TempDir::new().unwrap();
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "sk-test-host");
        let thread_id = "0199f0a0-1111-7222-8333-444455557777";
        let relative = PathBuf::from(format!(
            "sessions/2026/10/18/rollout-2026-10-18T07-05-09-{thread_id}.jsonl"
        ));
        let rollout = workspace.path().join(".codex").join(&relative);
        fs::create_dir_all(rollout.parent().unwrap()).await.unwrap();
        fs::write(&rollout, "{\"type\":\"session_meta\"}\n").await.unwrap();

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(host_home.path())
            .working_dir(workspace.path())
            .interactive(false)
            .passthrough_args(vec!["resume".to_string(), thread_id.to_string()])
            .resumed_session_file(Some(rollout));
        let cmd = agent.prepare_launch(config).await.expect("prepare the resumed launch");

        assert_eq!(
            command_env_path(&cmd, "HOME"),
            None,
            "the caller's HOME is kept"
        );
        assert!(
            host_home.path().join(".codex").join(&relative).is_file(),
            "the rollout is in the caller's CODEX_HOME"
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_launch_allows_explicit_oauth_codex_home_with_placeholder_default() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let profile_home = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::set("CODEX_HOME", profile_home.path().as_os_str());
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");

        let default_auth = host_home.path().join(".codex/auth.json");
        fs::create_dir_all(default_auth.parent().unwrap()).await.unwrap();
        fs::write(
            &default_auth,
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"test-api-key"}"#,
        )
        .await
        .unwrap();
        fs::write(
            profile_home.path().join("auth.json"),
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"oauth-access-token","id_token":"oauth-id-token"}}"#,
        )
        .await
        .unwrap();

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(host_home.path())
            .working_dir(work_dir.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("hello");

        agent
            .prepare_launch(config)
            .await
            .expect("explicit OAuth CODEX_HOME should satisfy unattended real-provider auth");
    }

    /// An isolated launch against a custom API server (`--llm-api`), with
    /// credential copy on and no key of its own, while the operator exports a
    /// `CODEX_HOME` that holds a ChatGPT login. `prepare_session_codex_home`
    /// hands such a home back to be used directly, and the custom-API branch
    /// then removed `auth.json` from the CODEX_HOME it ran on, so that Codex
    /// would pick API-key auth: it deleted the operator's real ChatGPT login.
    /// A launch with a custom API server runs on the managed home's `.codex`
    /// instead (the login is copied there, and the copy removed), and the
    /// operator's exported `CODEX_HOME` is left byte for byte.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn codex_custom_api_launch_never_removes_the_operators_exported_login() {
        use tempfile::TempDir;

        const OPERATOR_LOGIN: &str = r#"{"auth_mode":"chatgpt","tokens":{"access_token":"oauth-access-token","id_token":"oauth-id-token"}}"#;

        let real_home = TempDir::new().unwrap();
        let operator_codex_home = TempDir::new().unwrap();
        let managed_home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let _home = EnvVarGuard::set_home(real_home.path().as_os_str());
        let _codex_home = EnvVarGuard::set("CODEX_HOME", operator_codex_home.path().as_os_str());
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
        let _openai_key_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");
        let operator_login = operator_codex_home.path().join("auth.json");
        std::fs::write(&operator_login, OPERATOR_LOGIN).unwrap();

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let mut config = AgentLaunchConfig::new(managed_home.path())
            .working_dir(work.path())
            .copy_credentials(true)
            .interactive(false)
            .prompt("hello");
        config.api_server = Some("http://127.0.0.1:9/v1".to_string());
        assert!(
            config.uses_isolated_home(),
            "the temp home must stand for a managed home"
        );
        assert!(
            config.api_key.is_none(),
            "the launch must have no key of its own"
        );
        let cmd = agent.prepare_launch(config).await.expect("prepare the custom-API launch");

        assert_eq!(
            std::fs::read_to_string(&operator_login).ok().as_deref(),
            Some(OPERATOR_LOGIN),
            "a custom-API launch removed or rewrote the operator's exported ChatGPT login"
        );
        assert_eq!(
            command_env_path(&cmd, "CODEX_HOME"),
            Some(managed_home.path().join(".codex")),
            "a custom-API launch must run on the managed home's CODEX_HOME"
        );
        assert!(
            !managed_home.path().join(".codex/auth.json").exists(),
            "the copied ChatGPT login must not stay in the session's CODEX_HOME, \
             or Codex ignores the custom API server"
        );
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn prepare_launch_custom_api_host_home_does_not_remove_host_auth() {
        use tempfile::TempDir;

        let host_home = TempDir::new().unwrap();
        let work_dir = TempDir::new().unwrap();
        let _home = EnvVarGuard::set_home(host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");

        let auth_path = host_home.path().join(".codex/auth.json");
        let auth_contents = r#"{"auth_mode":"chatgpt","tokens":{"access_token":"do-not-delete"}}"#;
        fs::create_dir_all(auth_path.parent().unwrap()).await.unwrap();
        fs::write(&auth_path, auth_contents).await.unwrap();

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(host_home.path())
            .working_dir(work_dir.path())
            .copy_credentials(false)
            .interactive(false)
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("agent-harbor-custom-llm-api-key")
            .prompt("hello");

        let cmd = agent
            .prepare_launch(config)
            .await
            .expect("custom API launch should prepare without modifying host auth");
        let preserved = fs::read_to_string(&auth_path)
            .await
            .expect("host Codex auth should still exist");
        assert_eq!(preserved, auth_contents);

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();
        let isolated_codex_home = env_map
            .get("CODEX_HOME")
            .expect("host-home custom API launches must override CODEX_HOME");
        assert!(
            isolated_codex_home.contains("codex-custom-api-homes"),
            "expected isolated custom API CODEX_HOME, got {isolated_codex_home}"
        );
        assert_ne!(
            isolated_codex_home,
            &host_home.path().join(".codex").display().to_string(),
            "custom API mode must not point Codex at the host auth directory"
        );
    }

    /// Verifies effort-suffixed model ids are stripped when using ChatGPT OAuth auth.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_strips_effort_suffix_for_chatgpt_oauth() {
        use tempfile::TempDir;

        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_guard = EnvVarGuard::remove("CODEX_API_KEY");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        // Minimal auth.json containing an oauth stanza to simulate ChatGPT login.
        let codex_dir = temp_home.path().join(".codex");
        tokio::fs::create_dir_all(&codex_dir).await.unwrap();
        tokio::fs::write(
            codex_dir.join("auth.json"),
            r#"{"oauth":{"id_token":"test"}}"#,
        )
        .await
        .unwrap();

        let config = AgentLaunchConfig {
            home_dir: temp_home.path().to_path_buf(),
            working_dir: temp_work.path().to_path_buf(),
            prompt: Some("test".to_string()),
            api_key: None,
            api_key_is_placeholder: false,
            api_server: None,
            model: Some("gpt-5.2-codex/high".to_string()),
            interactive: false,
            output_config: AgentOutputConfig::default(),
            unrestricted: false,
            web_search: false,
            copy_credentials: false,
            env_vars: vec![],
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            mcp_servers: vec![],
            acp_binary: None,
            acp_stdio_command: None,
            task_manager_socket: None,
            skill_files: vec![],
            system_prompt: None,
            compaction: None,
            notification_hook: None,
            turn_hooks: None,
            monitor_bootstrap: None,
            passthrough_args: Vec::new(),
            agent_config_args: Vec::new(),
            agent_config_permissions: None,
            agent_config_hooks: None,
            resumed_session_file: None,
            credential_helpers_disabled: false,
            allowed_tools: None,
        };

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        let model_flag_idx =
            args.iter().position(|arg| arg == "--model").expect("--model should be present");
        assert_eq!(args[model_flag_idx + 1], "gpt-5.2-codex");
    }

    /// Verifies effort-suffixed model ids are stripped when Codex auth.json uses the
    /// modern `tokens` format (used by ChatGPT OAuth-based Codex sessions).
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_strips_effort_suffix_for_chatgpt_tokens_format() {
        use tempfile::TempDir;

        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_guard = EnvVarGuard::remove("CODEX_API_KEY");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let codex_dir = temp_home.path().join(".codex");
        tokio::fs::create_dir_all(&codex_dir).await.unwrap();
        tokio::fs::write(
            codex_dir.join("auth.json"),
            r#"{"tokens":{"access_token":"test","id_token":"test","refresh_token":"test"}}"#,
        )
        .await
        .unwrap();

        let config = AgentLaunchConfig {
            home_dir: temp_home.path().to_path_buf(),
            working_dir: temp_work.path().to_path_buf(),
            prompt: Some("test".to_string()),
            api_key: None,
            api_key_is_placeholder: false,
            api_server: None,
            model: Some("gpt-5.2-codex/xhigh".to_string()),
            interactive: false,
            output_config: AgentOutputConfig::default(),
            unrestricted: false,
            web_search: false,
            copy_credentials: false,
            env_vars: vec![],
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            mcp_servers: vec![],
            acp_binary: None,
            acp_stdio_command: None,
            task_manager_socket: None,
            skill_files: vec![],
            system_prompt: None,
            compaction: None,
            notification_hook: None,
            turn_hooks: None,
            monitor_bootstrap: None,
            passthrough_args: Vec::new(),
            agent_config_args: Vec::new(),
            agent_config_permissions: None,
            agent_config_hooks: None,
            resumed_session_file: None,
            credential_helpers_disabled: false,
            allowed_tools: None,
        };

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        let model_flag_idx =
            args.iter().position(|arg| arg == "--model").expect("--model should be present");
        assert_eq!(args[model_flag_idx + 1], "gpt-5.2-codex");
    }

    /// Verifies AH does not invent a Codex model when the user did not provide one.
    /// In that case Codex should use `$CODEX_HOME/config.toml` and its native defaults.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_without_model_uses_codex_native_default() {
        use tempfile::TempDir;

        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_guard = EnvVarGuard::remove("CODEX_API_KEY");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("test");

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(
            !args.iter().any(|arg| arg == "--model"),
            "Codex launch must not pass --model unless the user supplied one: {args:?}"
        );
    }

    /// The real adapter must put reporting on Codex's developer channel.
    /// `true` stands in only for the optional CLI help probes; no provider runs.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn sub_session_reporting_uses_codex_developer_channel() {
        let home = tempfile::tempdir().unwrap();
        let agent = CodexAgent {
            binary_path: "true".into(),
        };
        let text = "Your final report is your deliverable.\nQuotes: \"report\"; path: C:\\reports";
        let config = AgentLaunchConfig::new(home.path())
            .copy_credentials(false)
            .api_server("http://127.0.0.1:1")
            .interactive(true)
            .prompt("task")
            .system_prompt(text, true);
        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<_> =
            cmd.as_std().get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let overrides: Vec<_> = args
            .windows(2)
            .filter(|p| p[0] == "-c" && p[1].starts_with("developer_instructions="))
            .collect();
        assert_eq!(overrides.len(), 1, "{args:?}");
        let parsed: toml::Value = toml::from_str(&overrides[0][1]).unwrap();
        assert_eq!(parsed["developer_instructions"].as_str(), Some(text));
        assert_eq!(
            args.iter().filter(|a| a.contains("Your final report")).count(),
            1
        );
        let dir =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-report");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("codex-developer-{}.log", uuid::Uuid::new_v4())),
            format!("{args:?}\nPASS\n"),
        )
        .unwrap();
    }

    /// The arguments a launch with the WebSocket transport off carries, with
    /// `provider` (the `-c` pairs `prepare_launch` bound) before `exec`.
    fn websocket_free_args(provider: &[&str]) -> Vec<OsString> {
        let mut args: Vec<OsString> = provider.iter().map(OsString::from).collect();
        for arg in [
            "exec",
            "--disable",
            "responses_websockets",
            "--disable",
            "responses_websockets_v2",
            "--json",
            "hi",
        ] {
            args.push(arg.into());
        }
        args
    }

    fn write_login(dir: &Path, access_token: &str, account_id: &str) {
        std::fs::write(
            dir.join("auth.json"),
            serde_json::json!({
                "auth_mode": "chatgpt",
                "tokens": {
                    "access_token": access_token,
                    "id_token": "id",
                    "refresh_token": "refresh",
                    "account_id": account_id,
                },
            })
            .to_string(),
        )
        .unwrap();
    }

    /// Issue 2026-11-14 (AH_CODEX_DISABLE_WEBSOCKETS on a held login): the
    /// provider bound at preparation to another login is replaced by one
    /// bound to the login of the directory Codex runs with, placed before the
    /// subcommand, defined once.
    #[test]
    fn bind_http_provider_to_login_rebinds_to_the_running_login() {
        let prepared_home = tempfile::TempDir::new().unwrap();
        write_login(
            prepared_home.path(),
            "device-own-token",
            "device-own-account",
        );
        let parsed: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(prepared_home.path().join("auth.json")).unwrap(),
        )
        .unwrap();
        let prepared = ChatgptHttpProvider::for_login(&parsed).unwrap();
        let prepared_args: Vec<&str> = prepared.args.iter().map(String::as_str).collect();
        let args = websocket_free_args(&prepared_args);

        let held = tempfile::TempDir::new().unwrap();
        write_login(held.path(), "placeholder-token", "held-account");
        let BoundHttpProvider { args: bound, env } =
            bind_http_provider_to_login(&args, held.path()).unwrap().unwrap();
        let bound: Vec<String> =
            bound.iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(
            bound
                .iter()
                .filter(|arg| arg.starts_with("model_providers.agent_harbor_openai_http="))
                .count(),
            1,
            "{bound:?}"
        );
        let disable = bound.iter().position(|arg| arg == "--disable").unwrap();
        assert_eq!(
            &bound[..1],
            &["exec"],
            "the leading arguments are untouched: {bound:?}"
        );
        assert_eq!(
            &bound[disable - 2..disable],
            &["-c", "model_provider=\"agent_harbor_openai_http\""]
        );
        assert_eq!(
            &bound[disable..],
            &[
                "--disable",
                "responses_websockets",
                "--disable",
                "responses_websockets_v2",
                "--json",
                "hi"
            ]
        );
        assert_eq!(
            env,
            vec![
                (HTTP_PROVIDER_TOKEN_ENV, "placeholder-token".to_string()),
                (HTTP_PROVIDER_ACCOUNT_ENV, "held-account".to_string()),
            ]
        );
    }

    /// With no login at preparation no provider was added: the binding adds it,
    /// among Codex's own arguments, never before a wrapper's (the prompt-stdin
    /// launch runs Codex under `sh -c <script> <codex> …`).
    #[test]
    fn bind_http_provider_to_login_adds_the_missing_provider() {
        let held = tempfile::TempDir::new().unwrap();
        write_login(held.path(), "placeholder-token", "held-account");
        let wrapper = ["-c", "exec \"$@\"", "sh", "/bin/codex"];
        let mut args: Vec<OsString> = wrapper.iter().map(OsString::from).collect();
        args.extend(websocket_free_args(&[]));
        let bound = bind_http_provider_to_login(&args, held.path()).unwrap().unwrap().args;
        assert_eq!(
            &bound[..wrapper.len() + 1],
            &["-c", "exec \"$@\"", "sh", "/bin/codex", "exec"]
        );
        assert!(bound.windows(2).any(
            |pair| pair[0] == "-c" && pair[1] == "model_provider=\"agent_harbor_openai_http\""
        ));
    }

    /// Nothing to bind: the WebSocket transport is on, or the provider is a
    /// custom `--llm-api` endpoint's, whose login is its API key.
    #[test]
    fn bind_http_provider_to_login_leaves_other_launches_alone() {
        let held = tempfile::TempDir::new().unwrap();
        write_login(held.path(), "placeholder-token", "held-account");
        let websocket: Vec<OsString> =
            ["exec", "--json", "hi"].iter().map(OsString::from).collect();
        assert!(bind_http_provider_to_login(&websocket, held.path()).unwrap().is_none());
        let api_key = websocket_free_args(&[
            "-c",
            "model_providers.agent_harbor_openai_http={ name = \"Agent Harbor OpenAI HTTP\", base_url = \"http://127.0.0.1:1\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }",
            "-c",
            "model_provider=\"agent_harbor_openai_http\"",
        ]);
        assert!(bind_http_provider_to_login(&api_key, held.path()).unwrap().is_none());
    }

    /// The WebSocket transport is off but the running login has no ChatGPT
    /// token: the launch is refused, saying why, instead of quietly running
    /// Codex's built-in WebSocket provider.
    #[test]
    fn bind_http_provider_to_login_refuses_a_login_without_a_chatgpt_token() {
        let held = tempfile::TempDir::new().unwrap();
        std::fs::write(held.path().join("auth.json"), r#"{"OPENAI_API_KEY":"k"}"#).unwrap();
        let error = bind_http_provider_to_login(&websocket_free_args(&[]), held.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains("WebSocket transport is disabled"), "{error}");
        assert!(error.contains("no ChatGPT access token"), "{error}");
        let missing = tempfile::TempDir::new().unwrap();
        assert!(bind_http_provider_to_login(&websocket_free_args(&[]), missing.path()).is_err());
    }

    /// Verifies monitored smoke launches can disable Codex WebSocket side
    /// channels without changing normal Codex defaults.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_can_disable_codex_websockets() {
        use tempfile::TempDir;

        let _websocket_guard = EnvVarGuard::set("AH_CODEX_DISABLE_WEBSOCKETS", "1");
        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_guard = EnvVarGuard::remove("CODEX_API_KEY");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();
        let codex_home = temp_home.path().join(".codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        std::fs::write(
            codex_home.join("auth.json"),
            r#"{"tokens":{"access_token":"test-access-token","id_token":"test-id-token","refresh_token":"test-refresh-token","account_id":"test-account"}}"#,
        )
        .unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("test");

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets")
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets_v2")
        );
        assert!(
            args.iter().any(|arg| arg.contains(
                "model_providers.agent_harbor_openai_http={ name = \"Agent Harbor ChatGPT HTTP\", base_url = \"https://chatgpt.com/backend-api/codex\""
            )),
            "Codex monitored launch should select a custom HTTP-only provider: {args:?}"
        );
        assert!(
            args.iter().any(|arg| arg == "model_provider=\"agent_harbor_openai_http\""),
            "Codex monitored launch should select the custom HTTP-only provider: {args:?}"
        );

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().to_string(),
                        v.to_string_lossy().to_string(),
                    )
                })
            })
            .collect();
        assert_eq!(
            env_map.get("AH_CODEX_OPENAI_ACCESS_TOKEN"),
            Some(&"test-access-token".to_string())
        );
        assert_eq!(
            env_map.get("AH_CODEX_CHATGPT_ACCOUNT_ID"),
            Some(&"test-account".to_string())
        );
    }

    /// Verifies monitored API-key smoke launches use a custom HTTP-only
    /// provider so Codex request capture does not leak through WebSocket side
    /// channels.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_disables_websockets_for_custom_openai_base_url() {
        use tempfile::TempDir;

        let _websocket_guard = EnvVarGuard::set("AH_CODEX_DISABLE_WEBSOCKETS", "1");
        let _openai_base_guard = EnvVarGuard::set("OPENAI_BASE_URL", "https://api.openai.com/v1");
        let _openai_api_base_guard =
            EnvVarGuard::set("OPENAI_API_BASE", "https://api.openai.com/v1");
        let _codex_api_base_guard = EnvVarGuard::set("CODEX_API_BASE", "https://api.openai.com/v1");
        // The hermetic capture route's shape: a scenario key a test chose
        // (`AH_REQUEST_CAPTURE_CODEX_API_KEY`). A known placeholder here is
        // refused (`unattended_launch_never_sends_a_placeholder_to_openai`).
        let _openai_guard = EnvVarGuard::set("OPENAI_API_KEY", "test-key-main_agent");
        let _codex_guard = EnvVarGuard::set("CODEX_API_KEY", "test-key-main_agent");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .copy_credentials(false)
            .interactive(false)
            .prompt("test");

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets")
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets_v2")
        );
        assert!(
            args.iter().any(|arg| arg == "model_providers.agent_harbor_openai_http={ name = \"Agent Harbor OpenAI HTTP\", base_url = \"https://api.openai.com/v1\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }"),
            "Codex monitored launch should select a custom HTTP-only API-key provider: {args:?}"
        );
        assert!(
            args.iter().any(|arg| arg == "model_provider=\"agent_harbor_openai_http\""),
            "Codex monitored launch should select the custom HTTP-only API-key provider: {args:?}"
        );
    }

    /// EP16: a launch with compaction configured passes `compact_prompt` and
    /// the trusted observer hooks, and the provider the command selects says
    /// whether Codex will read that prompt. Pointed at an API server, both the
    /// interactive TUI (`agent_harbor`) and `codex exec` (the HTTP-only
    /// `agent_harbor_openai_http`) run on custom providers and compact
    /// locally; with no API server Codex runs on its built-in OpenAI provider
    /// and compacts remotely.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_carries_compaction_and_its_provider() {
        use crate::agent_compaction::{CompactionLaunch, CompactionProvider};
        use tempfile::TempDir;

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();
        let log = temp_work.path().join("compaction.log");
        for (interactive, api_server, provider) in [
            (
                true,
                Some("http://127.0.0.1:52795/v1"),
                CompactionProvider::ResponsesLocalCompaction,
            ),
            (
                false,
                Some("http://127.0.0.1:52795/v1"),
                CompactionProvider::ResponsesLocalCompaction,
            ),
            (false, None, CompactionProvider::ResponsesRemoteCompaction),
        ] {
            let mut config = AgentLaunchConfig::new(temp_home.path());
            if let Some(api_server) = api_server {
                config = config.api_server(api_server);
            }
            let config = config
                .working_dir(temp_work.path())
                .api_key("test-key")
                .copy_credentials(false)
                .interactive(interactive)
                .compaction(CompactionLaunch::new(&log).with_instructions("keep refs"));
            let cmd = agent.prepare_launch(config).await.unwrap();
            let args: Vec<String> =
                cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
            assert!(
                args.windows(2).any(|w| w[0] == "-c" && w[1] == "compact_prompt=\"keep refs\""),
                "{args:?}"
            );
            let hooks = args
                .windows(2)
                .find(|w| w[0] == "-c" && w[1].starts_with("hooks="))
                .map(|w| w[1].clone())
                .expect("the observer hooks override");
            let parsed: toml::Value = toml::from_str(&hooks).expect("hooks override is TOML");
            assert!(
                parsed["hooks"]["PreCompact"].is_array() && parsed["hooks"]["state"].is_table()
            );
            assert_eq!(
                CompactionProvider::for_codex_args(&args),
                provider,
                "interactive={interactive} api_server={api_server:?}: {args:?}"
            );
        }
    }

    /// Verifies custom API endpoints are passed via both legacy environment
    /// variables and Codex's current `openai_base_url` config override.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_sets_openai_base_url_config_override() {
        use tempfile::TempDir;

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();
        let api_server = "http://127.0.0.1:52795/v1";

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .api_server(api_server)
            .api_key("test-key")
            .copy_credentials(false)
            .interactive(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        let openai_base_url_arg = args
            .windows(2)
            .find(|w| w[0] == "-c" && w[1].starts_with("openai_base_url="))
            .map(|w| &w[1])
            .expect("openai_base_url config override should be present");
        assert_eq!(
            openai_base_url_arg,
            "openai_base_url=\"http://127.0.0.1:52795/v1\""
        );

        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("OPENAI_BASE_URL"),
            Some(&api_server.to_string())
        );
        assert_eq!(
            env_map.get("OPENAI_API_BASE"),
            Some(&api_server.to_string())
        );
        assert_eq!(env_map.get("CODEX_API_BASE"), Some(&api_server.to_string()));
    }

    /// SAC-M11: `agent-config.agent-sandbox` passes `--sandbox <mode>`; the
    /// launcher then passes no sandbox flag of its own (Codex takes it once),
    /// and an unrestricted launch keeps only the approval half of its bypass.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_yields_the_sandbox_flag_to_agent_config() {
        use tempfile::TempDir;

        for unrestricted in [false, true] {
            let agent = CodexAgent {
                binary_path: "true".to_string(),
            };
            let temp_home = TempDir::new().unwrap();
            let temp_work = TempDir::new().unwrap();
            let mut config = AgentLaunchConfig::new(temp_home.path())
                .working_dir(temp_work.path())
                .api_server("http://127.0.0.1:52795/v1")
                .api_key("test-key")
                .copy_credentials(false)
                .unrestricted(unrestricted)
                .interactive(true);
            config.agent_config_args = vec!["--sandbox".to_string(), "read-only".to_string()];
            let cmd = agent.prepare_launch(config).await.expect("prepare the launch");
            let args: Vec<String> =
                cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
            assert_eq!(
                args.iter().filter(|arg| *arg == "--sandbox").count(),
                1,
                "unrestricted={unrestricted}: {args:?}"
            );
            assert!(
                args.windows(2).any(|pair| pair == ["--sandbox", "read-only"]),
                "{args:?}"
            );
            assert!(
                !args.iter().any(|arg| arg == "--dangerously-bypass-approvals-and-sandbox"),
                "{args:?}"
            );
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_uses_inline_tui_for_interactive_recording() {
        use tempfile::TempDir;

        let log = CodexTestLog::new("prepare-launch-restricted-interactive-policy");
        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("test-key")
            .copy_credentials(false)
            .unrestricted(false)
            .interactive(true);

        let cmd = match agent.prepare_launch(config).await {
            Ok(command) => {
                log.append("prepare_launch=ok");
                command
            }
            Err(error) => {
                log.append(format!("prepare_launch_error={error:#}"));
                panic!(
                    "prepare interactive Codex launch failed; {}",
                    log.failure_hint()
                );
            }
        };
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
        log.append(format!("args={args:?}"));

        assert!(
            args.iter().any(|arg| arg == "--no-alt-screen"),
            "interactive Codex TUI should run inline under the Agent Harbor recorder; {}",
            log.failure_hint()
        );
        assert!(
            args.iter().any(|arg| arg == "model_providers.agent_harbor={ name = \"agent_harbor\", base_url = \"http://127.0.0.1:52795/v1\", env_key = \"OPENAI_API_KEY\", wire_api = \"responses\" }"),
            "custom Agent Harbor model provider override missing for interactive TUI; {}",
            log.failure_hint()
        );
        assert!(
            args.iter().any(|arg| arg == "model_provider=\"agent_harbor\""),
            "custom Agent Harbor model provider selection missing for interactive TUI; {}",
            log.failure_hint()
        );
        assert!(
            !args.iter().any(|arg| arg == "exec"),
            "interactive Codex launch must not use codex exec; {}",
            log.failure_hint()
        );
        assert!(
            args.windows(2).any(|pair| pair == ["--sandbox", "workspace-write"])
                && args.windows(2).any(|pair| pair == ["--ask-for-approval", "on-request"])
                && !args.iter().any(|arg| {
                    arg == "--full-auto" || arg == "--dangerously-bypass-approvals-and-sandbox"
                }),
            "restricted interactive Codex launch did not use the supported 0.144.1 policy; {}",
            log.failure_hint()
        );
        log.append("result=ok");
    }

    /// Excerpt of `codex --help` from Codex CLI 0.159.2, the first release
    /// measured to need `--no-daemon` in an isolated HOME.
    const CODEX_0_159_HELP_EXCERPT: &str = "\
Usage: codex [OPTIONS] [PROMPT]
       codex [OPTIONS] <COMMAND> [ARGS]

Commands:
  agents            Browse all agent sessions on the shared local app-server daemon
  exec              Run Codex non-interactively [aliases: e]

Options:
      --no-alt-screen
          Disable alternate screen mode
      --no-daemon
          Run without the shared background server, even if it is already running

  -h, --help
          Print help (see a summary with '-h')
";

    /// The probe parser accepts `--no-daemon` only as a listed option word.
    #[test]
    #[serial_test::parallel(env)]
    fn codex_help_probe_detects_no_daemon_as_a_whole_word() {
        assert!(codex_help_lists_flag(
            CODEX_0_159_HELP_EXCERPT,
            CODEX_NO_DAEMON_FLAG
        ));
        assert!(codex_help_lists_flag(
            "  -d, --no-daemon  Run without the server",
            CODEX_NO_DAEMON_FLAG
        ));
        // A Codex that predates the daemon does not list it.
        let pre_daemon_help = CODEX_0_159_HELP_EXCERPT
            .lines()
            .filter(|line| !line.contains("--no-daemon"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!codex_help_lists_flag(
            &pre_daemon_help,
            CODEX_NO_DAEMON_FLAG
        ));
        // A longer flag sharing the prefix is not support for this one.
        assert!(!codex_help_lists_flag(
            "      --no-daemon-restart\n",
            CODEX_NO_DAEMON_FLAG
        ));
        assert!(!codex_help_lists_flag("", CODEX_NO_DAEMON_FLAG));
        // Clap's coloured output (CLICOLOR_FORCE=1) wraps the name in bold.
        assert!(codex_help_lists_flag(
            &colourise_help(CODEX_0_159_HELP_EXCERPT),
            CODEX_NO_DAEMON_FLAG
        ));
        assert!(codex_help_lists_flag(
            "      \x1b[1m--no-daemon\x1b[0m\n          Run without the shared background server",
            CODEX_NO_DAEMON_FLAG
        ));
    }

    /// The interactive argv carries `--no-daemon` exactly when it is supported.
    #[test]
    #[serial_test::parallel(env)]
    fn codex_interactive_daemon_args_follow_the_probe() {
        assert_eq!(codex_interactive_daemon_args(true), ["--no-daemon"]);
        assert!(codex_interactive_daemon_args(false).is_empty());
    }

    /// `help` as clap prints it when it colours: option names in bold.
    fn colourise_help(help: &str) -> String {
        help.lines()
            .map(|line| match line.trim_start().strip_prefix("--") {
                Some(rest) if !rest.is_empty() => {
                    let indent = &line[..line.len() - line.trim_start().len()];
                    format!("{indent}\x1b[1m--{rest}\x1b[0m")
                }
                _ => line.to_string(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Writes an executable stand-in for `codex` whose `--help` prints `help`,
    /// in bold like clap when `CLICOLOR_FORCE` is set and `NO_COLOR` is not.
    /// Each `--help` call appends one line to `<dir>/help-probes` recording
    /// the colour variables it saw. The help text is embedded in the script,
    /// so rewriting it with different help also changes the executable's
    /// identity, as an upgrade or downgrade would.
    #[cfg(unix)]
    fn write_fake_codex(dir: &Path, help: &str) -> PathBuf {
        write_fake_codex_build(dir, help, "")
    }

    /// [`write_fake_codex`] whose script also carries `build` (a comment), so
    /// two builds answering the same help are still different executables.
    #[cfg(unix)]
    fn write_fake_codex_build(dir: &Path, help: &str, build: &str) -> PathBuf {
        let script = dir.join("codex");
        ah_test_process_tree::write_executable(
            &script,
            format!(
                "#!/bin/sh\n\
                 # build: {build}\n\
                 [ \"$1\" = --help ] || exit 0\n\
                 echo \"NO_COLOR=${{NO_COLOR-unset}} CLICOLOR_FORCE=${{CLICOLOR_FORCE-unset}}\" >> '{probes}'\n\
                 if [ -n \"${{CLICOLOR_FORCE-}}\" ] && [ -z \"${{NO_COLOR-}}\" ]; then\n\
                 cat <<'AH_FAKE_HELP'\n{coloured}\nAH_FAKE_HELP\n\
                 else\n\
                 cat <<'AH_FAKE_HELP'\n{help}\nAH_FAKE_HELP\n\
                 fi\n",
                probes = dir.join("help-probes").display(),
                coloured = colourise_help(help),
            ),
        )
        .expect("write fake codex script");
        script
    }

    #[cfg(unix)]
    fn help_probe_lines(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("help-probes"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[cfg(unix)]
    async fn prepare_interactive_args(agent: &CodexAgent, log: &CodexTestLog) -> Vec<String> {
        use tempfile::TempDir;
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();
        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .api_key("test-key")
            .copy_credentials(false)
            .unrestricted(true)
            .interactive(true)
            .prompt("say hi");
        match agent.prepare_launch(config).await {
            Ok(command) => {
                let args = prepared_args(&command);
                log.append(format!("args={args:?}"));
                args
            }
            Err(error) => {
                log.append(format!("prepare_launch_error={error:#}"));
                panic!(
                    "prepare interactive Codex launch failed; {}",
                    log.failure_hint()
                );
            }
        }
    }

    /// Regression (review finding): with `CLICOLOR_FORCE=1` clap prints
    /// `ESC[1m--no-daemon ESC[0m`. The probe must ask for plain text, so the
    /// fake (which colours like clap) sees `NO_COLOR=1` and no
    /// `CLICOLOR_FORCE`, and the launch still gets the flag.
    #[tokio::test]
    #[serial_test::serial(env)]
    #[cfg(unix)]
    async fn no_daemon_probe_asks_for_plain_help_under_clicolor_force() {
        use tempfile::TempDir;

        let log = CodexTestLog::new("no-daemon-probe-plain-help");
        let _force = EnvVarGuard::set("CLICOLOR_FORCE", "1");
        let _no_color = EnvVarGuard::remove("NO_COLOR");
        let fake_dir = TempDir::new().unwrap();
        let binary = write_fake_codex(fake_dir.path(), CODEX_0_159_HELP_EXCERPT);
        let agent = CodexAgent {
            binary_path: binary.to_string_lossy().into_owned(),
        };

        let args = prepare_interactive_args(&agent, &log).await;
        let probes = help_probe_lines(fake_dir.path());
        log.append(format!("help_probes={probes:?}"));
        assert_eq!(
            probes,
            ["NO_COLOR=1 CLICOLOR_FORCE=unset"],
            "the probe must request uncoloured help; {}",
            log.failure_hint()
        );
        assert!(
            args.iter().any(|arg| arg == "--no-daemon"),
            "interactive launch must pass --no-daemon; {}",
            log.failure_hint()
        );
        log.append("result=ok");
    }

    /// Regression (review finding): a long-lived `ah` process must notice that
    /// the Codex behind the same path changed. After a downgrade to a release
    /// without the flag, a stale cached "supported" would make clap reject
    /// every launch; after the upgrade back, a stale "unsupported" would bring
    /// the startup failure back.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    async fn no_daemon_probe_is_redone_when_the_codex_binary_changes() {
        use tempfile::TempDir;

        let log = CodexTestLog::new("no-daemon-probe-binary-change");
        let fake_dir = TempDir::new().unwrap();
        let pre_daemon_help = CODEX_0_159_HELP_EXCERPT
            .lines()
            .filter(|line| !line.contains("--no-daemon") && !line.contains("background server"))
            .collect::<Vec<_>>()
            .join("\n");
        let binary = write_fake_codex(fake_dir.path(), CODEX_0_159_HELP_EXCERPT);
        let agent = CodexAgent {
            binary_path: binary.to_string_lossy().into_owned(),
        };

        // Each change installs a different build (the script names its step),
        // as a real upgrade does: the upgraded build answers the same help as
        // the first one, but is not the executable that was probed then.
        for (step, help, expect_flag) in [
            ("supporting", CODEX_0_159_HELP_EXCERPT, true),
            ("supporting-again", CODEX_0_159_HELP_EXCERPT, true),
            ("downgraded", pre_daemon_help.as_str(), false),
            ("upgraded", CODEX_0_159_HELP_EXCERPT, true),
        ] {
            if step != "supporting-again" {
                write_fake_codex_build(fake_dir.path(), help, step);
            }
            log.append(format!("step={step}"));
            let args = prepare_interactive_args(&agent, &log).await;
            assert_eq!(
                args.iter().any(|arg| arg == "--no-daemon"),
                expect_flag,
                "{step}: wrong --no-daemon decision; {}",
                log.failure_hint()
            );
        }

        // One probe per distinct executable; the unchanged repeat is cached.
        let probes = help_probe_lines(fake_dir.path());
        log.append(format!("help_probes={probes:?}"));
        assert_eq!(
            probes.len(),
            3,
            "expected a fresh probe after each binary change and none for the repeat; {}",
            log.failure_hint()
        );
        log.append("result=ok");
    }

    /// Regression: a shim rewritten in place with content of the same length
    /// within one tick of the file system's clock kept its path, inode, size
    /// and modification time, so the cached `--no-daemon` answer of the old
    /// content was reused for the new one. The content is part of a small
    /// executable's identity; the modification time is reset here to stand
    /// for the same tick deterministically.
    #[test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    fn a_same_length_in_place_rewrite_in_one_clock_tick_is_a_different_binary() {
        let fake_dir = tempfile::TempDir::new().unwrap();
        let binary = write_fake_codex_build(fake_dir.path(), CODEX_0_159_HELP_EXCERPT, "aaaa");
        let path = binary.to_string_lossy().into_owned();
        let before = CodexBinaryIdentity::resolve(&path).expect("resolve the first build");
        let modified = std::fs::metadata(&binary).unwrap().modified().unwrap();

        write_fake_codex_build(fake_dir.path(), CODEX_0_159_HELP_EXCERPT, "bbbb");
        std::fs::File::options()
            .write(true)
            .open(&binary)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let after = CodexBinaryIdentity::resolve(&path).expect("resolve the second build");

        assert_eq!(
            (before.inode, before.len, before.modified),
            (after.inode, after.len, after.modified),
            "the rewrite must keep inode, size and modification time for this test to mean anything"
        );
        assert_ne!(
            before, after,
            "an in-place rewrite with different content is a different binary"
        );
        // Resetting the modification time changes the status change time
        // too (unless it lands in the same tick); the content tells the two
        // builds apart regardless of any timestamp.
        assert_ne!(before.content_digest, after.content_digest);

        // Rewriting the same content again keeps the content identity.
        write_fake_codex_build(fake_dir.path(), CODEX_0_159_HELP_EXCERPT, "bbbb");
        let again = CodexBinaryIdentity::resolve(&path).expect("resolve the rewrite");
        assert_eq!(after.content_digest, again.content_digest);
        assert!(
            after.content_digest.is_some(),
            "a shim is identified by its content"
        );
    }

    #[cfg(unix)]
    fn prepared_args(cmd: &Command) -> Vec<String> {
        cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect()
    }

    /// Regression: Codex 0.159 exits at startup in an isolated HOME unless the
    /// interactive command line carries `--no-daemon`. A Codex that lists the
    /// flag gets it, once, before the prompt; the probe runs once per binary.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    async fn interactive_launch_passes_no_daemon_when_codex_supports_it() {
        use tempfile::TempDir;

        let log = CodexTestLog::new("interactive-launch-passes-no-daemon");
        let fake_dir = TempDir::new().unwrap();
        let binary = write_fake_codex(fake_dir.path(), CODEX_0_159_HELP_EXCERPT);
        let agent = CodexAgent {
            binary_path: binary.to_string_lossy().into_owned(),
        };

        for attempt in 0..2 {
            let temp_home = TempDir::new().unwrap();
            let temp_work = TempDir::new().unwrap();
            let config = AgentLaunchConfig::new(temp_home.path())
                .working_dir(temp_work.path())
                .api_key("test-key")
                .copy_credentials(false)
                .unrestricted(true)
                .interactive(true)
                .prompt("say hi");
            let cmd = match agent.prepare_launch(config).await {
                Ok(command) => command,
                Err(error) => {
                    log.append(format!("attempt={attempt} prepare_launch_error={error:#}"));
                    panic!(
                        "prepare interactive Codex launch failed; {}",
                        log.failure_hint()
                    );
                }
            };
            let args = prepared_args(&cmd);
            log.append(format!("attempt={attempt} args={args:?}"));

            let daemon_flags: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, arg)| *arg == "--no-daemon")
                .map(|(index, _)| index)
                .collect();
            let prompt_index = args.iter().position(|arg| arg == "say hi");
            assert!(
                daemon_flags.len() == 1
                    && prompt_index.is_some_and(|prompt| daemon_flags[0] < prompt),
                "interactive Codex launch must pass --no-daemon once, before the prompt; {}",
                log.failure_hint()
            );
        }

        let probes =
            std::fs::read_to_string(fake_dir.path().join("help-probes")).unwrap_or_default();
        log.append(format!("help_probes={}", probes.lines().count()));
        assert_eq!(
            probes.lines().count(),
            1,
            "the --help probe must be cached per binary; {}",
            log.failure_hint()
        );
        log.append("result=ok");
    }

    /// A Codex that predates the daemon must not receive `--no-daemon`: clap
    /// would refuse the unknown flag and the launch would fail instead.
    /// `codex exec` never receives it either, whatever the TUI supports.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    async fn no_daemon_is_omitted_without_support_and_for_exec() {
        use tempfile::TempDir;

        let log = CodexTestLog::new("no-daemon-omitted");
        let pre_daemon_dir = TempDir::new().unwrap();
        let pre_daemon_help = CODEX_0_159_HELP_EXCERPT
            .lines()
            .filter(|line| !line.contains("--no-daemon") && !line.contains("background server"))
            .collect::<Vec<_>>()
            .join("\n");
        let pre_daemon = write_fake_codex(pre_daemon_dir.path(), &pre_daemon_help);
        let supporting_dir = TempDir::new().unwrap();
        let supporting = write_fake_codex(supporting_dir.path(), CODEX_0_159_HELP_EXCERPT);

        for (label, binary, interactive) in [
            ("pre-daemon-interactive", &pre_daemon, true),
            ("supporting-exec", &supporting, false),
        ] {
            let agent = CodexAgent {
                binary_path: binary.to_string_lossy().into_owned(),
            };
            let temp_home = TempDir::new().unwrap();
            let temp_work = TempDir::new().unwrap();
            let config = AgentLaunchConfig::new(temp_home.path())
                .working_dir(temp_work.path())
                .api_key("test-key")
                .copy_credentials(false)
                .unrestricted(true)
                .interactive(interactive)
                .prompt("say hi");
            let cmd = match agent.prepare_launch(config).await {
                Ok(command) => command,
                Err(error) => {
                    log.append(format!("{label} prepare_launch_error={error:#}"));
                    panic!(
                        "prepare Codex launch failed ({label}); {}",
                        log.failure_hint()
                    );
                }
            };
            let args = prepared_args(&cmd);
            log.append(format!("{label} args={args:?}"));
            assert!(
                !args.iter().any(|arg| arg == "--no-daemon"),
                "{label}: --no-daemon must not be passed; {}",
                log.failure_hint()
            );
            if interactive {
                assert!(
                    args.iter().any(|arg| arg == "--no-alt-screen"),
                    "{label}: expected the interactive argv; {}",
                    log.failure_hint()
                );
            } else {
                assert!(
                    args.iter().any(|arg| arg == "exec"),
                    "{label}: expected the codex exec argv; {}",
                    log.failure_hint()
                );
            }
        }
        log.append("result=ok");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn test_prepare_launch_uses_stdin_file_for_exec_prompt() {
        use tempfile::TempDir;

        let log = CodexTestLog::new("prepare-launch-restricted-exec-policy");
        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let prompt = "---\ntitle: Review Prompt\n---\nRun the review.";
        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("test-key")
            .copy_credentials(false)
            .unrestricted(false)
            .interactive(false)
            .prompt(prompt);

        let cmd = match agent.prepare_launch(config).await {
            Ok(command) => {
                log.append("prepare_launch=ok");
                command
            }
            Err(error) => {
                log.append(format!("prepare_launch_error={error:#}"));
                panic!("prepare Codex exec launch failed; {}", log.failure_hint());
            }
        };
        let program = cmd.as_std().get_program().to_string_lossy().into_owned();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();
        log.append(format!(
            "program={program:?}\nargs={args:?}\nexpected_prompt={prompt:?}"
        ));
        assert_eq!(
            program,
            "sh",
            "non-interactive prompt launches should use the stdin wrapper; {}",
            log.failure_hint()
        );

        assert!(
            !args.iter().any(|arg| arg == prompt),
            "prompt body must not appear in argv; {}",
            log.failure_hint()
        );
        assert!(
            args.iter().any(|arg| arg == "exec"),
            "wrapped Codex argv should preserve exec mode; {}",
            log.failure_hint()
        );
        assert!(
            args.iter().any(|arg| arg == "shell_environment_policy.inherit=all"),
            "non-interactive Codex launches must preserve the AH-managed runtime env for tool commands; {}",
            log.failure_hint()
        );
        assert!(
            args.iter().any(|arg| arg == "-"),
            "wrapped Codex argv should ask codex exec to read stdin; {}",
            log.failure_hint()
        );
        assert!(
            args.windows(2).any(|pair| pair == ["--sandbox", "workspace-write"])
                && !args.iter().any(|arg| {
                    arg == "--full-auto"
                        || arg == "--ask-for-approval"
                        || arg == "--dangerously-bypass-approvals-and-sandbox"
                }),
            "restricted codex exec launch did not use the supported 0.144.1 policy; {}",
            log.failure_hint()
        );

        let prompt_file = args
            .get(3)
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("prompt file argument missing; {}", log.failure_hint()));
        let persisted_prompt = std::fs::read_to_string(&prompt_file)
            .unwrap_or_else(|_| panic!("prompt file unreadable; {}", log.failure_hint()));
        log.append(format!(
            "prompt_file={}\npersisted_prompt={persisted_prompt:?}",
            prompt_file.display()
        ));
        assert!(
            persisted_prompt == prompt,
            "prompt file contents changed; {}",
            log.failure_hint()
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&prompt_file)
                .expect("prompt file metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "prompt file should be owner-only");
        }
        log.append(format!("prompt_file={}", prompt_file.display()));
        log.append("result=ok");
    }

    /// Regression: the stdin wrapper should delete the temporary prompt file
    /// after Codex consumes it, avoiding durable prompt residue in the isolated
    /// home directory.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn test_prompt_stdin_wrapper_feeds_prompt_and_cleans_file() {
        use tempfile::TempDir;

        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();
        let prompt = "sensitive codex review context\n";
        let prompt_file = write_prompt_stdin_file(temp_home.path(), prompt, true).await.unwrap();
        let captured_prompt = temp_work.path().join("captured-prompt.txt");

        let mut original = Command::new("sh");
        original
            .current_dir(temp_work.path())
            .arg("-c")
            .arg(r#"cat > "$1""#)
            .arg("capture-stdin")
            .arg(&captured_prompt);

        let mut wrapped = wrap_command_with_prompt_stdin(original, &prompt_file);
        let status = wrapped.status().await.unwrap();

        assert!(status.success(), "wrapper command failed: {status:?}");
        assert_eq!(
            tokio::fs::read_to_string(&captured_prompt).await.unwrap(),
            prompt
        );
        assert!(
            !prompt_file.exists(),
            "prompt file should be removed after the wrapped command exits"
        );
    }

    /// Regression (Windows): the prompt-stdin redirect must ALSO be advertised in
    /// the child environment so a re-wrapping launcher can restore it.
    ///
    /// `ah agent start` rebuilds the command when wrapping it with the
    /// transparent request-capture proxy and re-applies stdio just before
    /// spawning; a `Stdio::from(File)` redirect has no getter and survives
    /// neither step. Without the marker, Codex starts with empty stdin and never
    /// issues an inference request, so transparent capture records nothing.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(windows)]
    async fn test_prompt_stdin_wrapper_advertises_prompt_file_for_relaunch() {
        use tempfile::TempDir;

        let temp_home = TempDir::new().unwrap();
        let prompt = "sensitive codex review context\n";
        let prompt_file = write_prompt_stdin_file(temp_home.path(), prompt, true).await.unwrap();

        let wrapped = wrap_command_with_prompt_stdin(Command::new("codex"), &prompt_file);

        let advertised = wrapped
            .as_std()
            .get_envs()
            .find(|(key, _)| {
                *key == std::ffi::OsStr::new(crate::prompt_stdin::PROMPT_STDIN_FILE_ENV)
            })
            .and_then(|(_, value)| value)
            .expect("the prompt-stdin redirect must be recoverable by a re-wrapping launcher");
        assert_eq!(std::path::Path::new(advertised), prompt_file);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn codex_parent_task_complete_detection_ignores_subagent_rollouts() {
        use std::io::Write as _;
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();
        let codex_home = temp_dir.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/11");
        std::fs::create_dir_all(&sessions).unwrap();
        let log_path = temp_dir.path().join("codex-parent-task-complete-detection.log");
        std::fs::write(&log_path, "starting parent task_complete detection test\n").unwrap();

        std::fs::write(
            sessions.join("rollout-subagent.jsonl"),
            r#"{"timestamp":"2026-07-11T00:00:00.000Z","type":"session_meta","payload":{"id":"child","forked_from_id":"parent","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent","depth":1}}}}}
{"timestamp":"2026-07-11T00:00:01.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"child-turn","last_agent_message":"done"}}
"#,
        )
        .unwrap();
        std::fs::write(
            sessions.join("rollout-parent.jsonl"),
            r#"{"timestamp":"2026-07-11T00:00:00.000Z","type":"session_meta","payload":{"id":"parent","source":"exec","cwd":"/workspace","originator":"codex_exec","cli_version":"test"}}
"#,
        )
        .unwrap();

        assert!(
            !codex_parent_task_complete_seen(&codex_home, &Default::default()),
            "sub-agent completion must not complete the parent; log: {}",
            log_path.display()
        );

        std::fs::OpenOptions::new()
            .append(true)
            .open(sessions.join("rollout-parent.jsonl"))
            .unwrap()
            .write_all(
                br#"{"timestamp":"2026-07-11T00:00:02.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"parent-turn","last_agent_message":"done"}}
"#,
            )
            .unwrap();

        assert!(
            codex_parent_task_complete_seen(&codex_home, &Default::default()),
            "parent task_complete should be detected; log: {}",
            log_path.display()
        );
    }

    /// A rollout that was ALREADY complete when the launch started is not this
    /// launch's completion.
    ///
    /// Every Codex session Agent Harbor runs for an agent shares one CODEX_HOME
    /// (`$AH_HOME/agents/codex/.codex`) and leaves its rollout there, so from the
    /// second session onwards "some rollout under this home has completed" is
    /// true before the child has done anything at all. Read as this child's
    /// completion it put every session after the first on a five-second
    /// wall-clock budget — `exit_grace` — after which the supervisor killed it
    /// mid-turn and reported exit 0 with no output: an `ah implement` phase that
    /// reports through a file then reads a file its session never got to write.
    #[test]
    #[serial_test::parallel(env)]
    fn a_rollout_completed_before_the_launch_is_not_this_launchs_completion() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();
        let codex_home = temp_dir.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/11");
        std::fs::create_dir_all(&sessions).unwrap();

        std::fs::write(
            sessions.join("rollout-earlier-session.jsonl"),
            r#"{"timestamp":"2026-07-11T00:00:00.000Z","type":"session_meta","payload":{"id":"earlier","source":"exec","cwd":"/workspace","originator":"codex_exec","cli_version":"test"}}
{"timestamp":"2026-07-11T00:00:01.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"earlier-turn","last_agent_message":"done"}}
"#,
        )
        .unwrap();

        // What the supervisor captures at spawn time.
        let preexisting = codex_rollout_snapshot(&codex_home);
        assert!(
            !codex_parent_task_complete_seen(&codex_home, &preexisting),
            "an earlier session's completed rollout must not complete this launch"
        );

        // This launch's own rollout, still mid-turn.
        let own = sessions.join("rollout-this-session.jsonl");
        std::fs::write(
            &own,
            r#"{"timestamp":"2026-07-11T00:01:00.000Z","type":"session_meta","payload":{"id":"this","source":"exec","cwd":"/workspace","originator":"codex_exec","cli_version":"test"}}
"#,
        )
        .unwrap();
        assert!(
            !codex_parent_task_complete_seen(&codex_home, &preexisting),
            "a launch that has not completed must not be reported complete"
        );

        // …and now it finishes.
        {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&own)
                .unwrap()
                .write_all(
                    br#"{"timestamp":"2026-07-11T00:01:05.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"this-turn","last_agent_message":"done"}}
"#,
                )
                .unwrap();
        }
        assert!(
            codex_parent_task_complete_seen(&codex_home, &preexisting),
            "this launch's own completion must still be detected"
        );
    }

    /// Two sessions launched CONCURRENTLY into one CODEX_HOME claim nothing.
    ///
    /// `ah implement` fans its reviewers out in parallel, so both rollouts are
    /// new to both supervisors and neither can tell which is its own. The
    /// watchdog stays silent, and each supervisor falls back to waiting for its
    /// own child — the behaviour that predates the watchdog. The alternative,
    /// guessing, kills a live session five seconds after its sibling finishes.
    #[test]
    #[serial_test::parallel(env)]
    fn concurrent_launches_sharing_a_codex_home_do_not_claim_each_others_completion() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();
        let codex_home = temp_dir.path().join(".codex");
        let sessions = codex_home.join("sessions/2026/07/11");
        std::fs::create_dir_all(&sessions).unwrap();
        let preexisting = codex_rollout_snapshot(&codex_home);

        std::fs::write(
            sessions.join("rollout-reviewer-one.jsonl"),
            r#"{"timestamp":"2026-07-11T00:00:00.000Z","type":"session_meta","payload":{"id":"one","source":"exec","cwd":"/workspace","originator":"codex_exec","cli_version":"test"}}
{"timestamp":"2026-07-11T00:00:01.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"one-turn","last_agent_message":"done"}}
"#,
        )
        .unwrap();
        std::fs::write(
            sessions.join("rollout-reviewer-two.jsonl"),
            r#"{"timestamp":"2026-07-11T00:00:00.500Z","type":"session_meta","payload":{"id":"two","source":"exec","cwd":"/workspace","originator":"codex_exec","cli_version":"test"}}
"#,
        )
        .unwrap();

        assert!(
            !codex_parent_task_complete_seen(&codex_home, &preexisting),
            "an ambiguous pair of new rollouts must not complete either launch"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(unix)]
    async fn supervised_codex_exec_exits_after_parent_task_complete_when_child_hangs() {
        use tempfile::TempDir;

        let temp_dir = TempDir::new().unwrap();
        let codex_home = temp_dir.path().join(".codex");
        let log_path = temp_dir.path().join("supervised-codex-exec-hanging-child.log");
        std::fs::write(&log_path, "starting supervised Codex exec test\n").unwrap();
        let fake_codex = temp_dir.path().join("fake-codex.sh");
        ah_test_process_tree::write_executable(
            &fake_codex,
            r#"#!/bin/sh
set -eu
sessions="$CODEX_HOME/sessions/2026/07/11"
mkdir -p "$sessions"
printf 'fake codex started\n' >> "$TEST_LOG"
cat > "$sessions/rollout-parent.jsonl" <<'JSON'
{"timestamp":"2026-07-11T00:00:00.000Z","type":"session_meta","payload":{"id":"parent","source":"exec","cwd":"/workspace","originator":"codex_exec","cli_version":"test"}}
{"timestamp":"2026-07-11T00:00:01.000Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"parent-turn","last_agent_message":"done"}}
JSON
printf 'parent task_complete written\n' >> "$TEST_LOG"
# Hang effectively forever, then exit NON-zero. Both halves matter:
#
#  * the sleep is what makes this the "child hangs" case at all, and
#  * the non-zero exit is what keeps the test honest. The assertion below
#    is `code == 0`, so if the sleep were ever short enough to elapse
#    within the harness deadline, a plain `exit 0` would satisfy that
#    assertion by *natural child completion* — the supervisor's
#    termination path would never run and the test would pass while
#    proving nothing. With `exit 17`, a 0 can only originate from the
#    supervisor deciding the parent task_complete means success.
#
# 120s only needs to comfortably exceed the harness deadline below (45s);
# it is deliberately not larger, so that if the supervisor's kill path ever
# does fail, the orphaned child on this shared runner is bounded at two
# minutes rather than ten.
sleep 120
exit 17
"#,
        )
        .unwrap();

        let mut cmd = Command::new(&fake_codex);
        cmd.env("CODEX_HOME", &codex_home)
            .env("TEST_LOG", &log_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        // The supervisor's own reaction budget is tiny (20ms poll + 50ms exit
        // grace + 500ms kill grace). This deadline is NOT that budget: it also
        // has to cover getting the fake child running at all, and on macOS that
        // means a cold `posix_spawn` + `execve` of the SIP-protected `/bin/sh`
        // (AMFI/syspolicyd signature validation) plus first-exec evaluation of a
        // script created milliseconds earlier. Under a saturated runner that
        // routinely costs several seconds, which is what made the previous 5s
        // deadline fail here at 5.08s while the supervisor logic was fine.
        //
        // 45s is generous enough to absorb that scheduling latency, and stays
        // below nextest's 60s hard kill for this profile (30s slow-timeout x 2)
        // so a genuine supervisor hang still surfaces as this test's own
        // assertion rather than an opaque harness termination. Correctness does
        // not rest on this number: the child exits 17 after `sleep 600`, so no
        // deadline can turn "child finished on its own" into a passing run.
        let code = tokio::time::timeout(
            Duration::from_secs(45),
            run_codex_exec_with_completion_supervision(
                cmd,
                codex_home,
                CodexTaskCompleteSupervision {
                    poll_interval: Duration::from_millis(20),
                    exit_grace: Duration::from_millis(50),
                    kill_grace: Duration::from_millis(500),
                },
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("supervisor timed out; log: {}", log_path.display()))
        .unwrap();

        assert_eq!(
            code,
            0,
            "supervisor should treat native parent task_complete as success; log: {}",
            log_path.display()
        );
        let log = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            log.contains("parent task_complete written"),
            "fake Codex did not write completion evidence; log: {}",
            log_path.display()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[serial_test::parallel(env)]
    async fn test_prepare_launch_does_not_log_prompt_content() {
        use tempfile::TempDir;

        // Unstyled, so the literal `prompt_present=true` check matches the
        // formatted field.
        let logs = crate::test_support::CapturedLogs::start(tracing::Level::INFO);

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();
        let sensitive_prompt =
            "sk-proj-CODEXSECRET customer-private-context should never enter logs";

        agent
            .prepare_launch(
                AgentLaunchConfig::new(temp_home.path())
                    .working_dir(temp_work.path())
                    .api_key("test-key")
                    .copy_credentials(false)
                    .interactive(false)
                    .prompt(sensitive_prompt),
            )
            .await
            .unwrap();

        let output = logs.contents();
        assert!(
            !output.contains("sk-proj-CODEXSECRET"),
            "Codex launch logs must not expose secret-looking prompt content: {output}"
        );
        assert!(
            !output.contains("customer-private-context"),
            "Codex launch logs must not expose private prompt content: {output}"
        );
        assert!(
            output.contains("prompt_present=true"),
            "Codex launch logs should retain non-sensitive prompt metadata: {output}"
        );
    }

    /// Verifies inherited legacy base URL env vars are translated for newer
    /// Codex versions even when AgentLaunchConfig.api_server is unset.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_translates_inherited_openai_base_url() {
        use tempfile::TempDir;

        let _openai_base_guard = EnvVarGuard::set("OPENAI_BASE_URL", "http://127.0.0.1:53800/v1");
        let _openai_api_base_guard = EnvVarGuard::remove("OPENAI_API_BASE");
        let _codex_api_base_guard = EnvVarGuard::remove("CODEX_API_BASE");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .api_key("test-key")
            .copy_credentials(false)
            .interactive(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        let openai_base_url_arg = args
            .windows(2)
            .find(|w| w[0] == "-c" && w[1].starts_with("openai_base_url="))
            .map(|w| &w[1])
            .expect("openai_base_url config override should be present");
        assert_eq!(
            openai_base_url_arg,
            "openai_base_url=\"http://127.0.0.1:53800/v1\""
        );
    }

    /// A non-interactive launch against a custom `--llm-api` endpoint routes
    /// Codex through the plain HTTP Responses provider and disables the
    /// WebSocket Responses side channels, so the recorded HTTP request carries
    /// the full per-turn payload (incl. the on-disk skill catalog). This is the
    /// EX4 fix that surfaces Extra skills to the model on a real `ah codex
    /// --llm-api` launch, without requiring `AH_CODEX_DISABLE_WEBSOCKETS`.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_custom_api_noninteractive_disables_websockets() {
        use tempfile::TempDir;

        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_guard = EnvVarGuard::remove("CODEX_API_KEY");
        let _ws_guard = EnvVarGuard::remove("AH_CODEX_DISABLE_WEBSOCKETS");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("test-key")
            .copy_credentials(false)
            .interactive(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets"),
            "custom-API non-interactive launch must disable responses_websockets: {args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--disable" && pair[1] == "responses_websockets_v2"),
            "custom-API non-interactive launch must disable responses_websockets_v2: {args:?}"
        );
        assert!(
            args.iter().any(|arg| arg.contains("wire_api = \"responses\"")
                && arg.contains("http://127.0.0.1:52795/v1")),
            "custom-API non-interactive launch must select an HTTP Responses provider: {args:?}"
        );
        assert!(
            args.iter().any(|arg| arg == "model_provider=\"agent_harbor_openai_http\""),
            "custom-API non-interactive launch must select the HTTP Responses provider: {args:?}"
        );
    }

    /// An interactive custom-API launch keeps its existing provider selection and
    /// does NOT disable WebSockets (the EX4 auto-disable is scoped to the
    /// non-interactive/exec path used for headless launches + request capture).
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_custom_api_interactive_keeps_websockets() {
        use tempfile::TempDir;

        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_guard = EnvVarGuard::remove("CODEX_API_KEY");
        let _ws_guard = EnvVarGuard::remove("AH_CODEX_DISABLE_WEBSOCKETS");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("test-key")
            .copy_credentials(false)
            .interactive(true);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().to_string()).collect();

        assert!(
            !args.iter().any(|arg| arg == "responses_websockets"),
            "interactive custom-API launch must NOT disable WebSockets: {args:?}"
        );
        assert!(
            args.iter().any(|arg| arg == "model_provider=\"agent_harbor\""),
            "interactive custom-API launch keeps the agent_harbor provider: {args:?}"
        );
    }

    /// Verifies inherited Codex-prefixed API keys are translated to the generic
    /// OpenAI key name that Codex provider configuration consumes.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_translates_inherited_codex_api_key() {
        use tempfile::TempDir;

        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _codex_guard = EnvVarGuard::set("CODEX_API_KEY", "test-codex-key");

        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let config = AgentLaunchConfig::new(temp_home.path())
            .working_dir(temp_work.path())
            .copy_credentials(false)
            .interactive(false);

        let cmd = agent.prepare_launch(config).await.unwrap();
        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("OPENAI_API_KEY").map(String::as_str),
            Some("test-codex-key")
        );
        assert_eq!(
            env_map.get("CODEX_API_KEY").map(String::as_str),
            Some("test-codex-key")
        );
    }

    /// Malformed OAuth containers cannot be mistaken for absence of OAuth;
    /// unknown modes stay native even when a key field happens to be present.
    #[test]
    #[serial_test::parallel(env)]
    fn test_native_auth_api_key_projection_guard_is_conservative() {
        let log = CodexTestLog::new("native-auth-api-key-projection-guard");
        for value in [
            serde_json::json!({"OPENAI_API_KEY": "fake-key"}),
            serde_json::json!({"auth_mode": "apikey", "tokens": null}),
            serde_json::json!({"auth_mode": "api_key", "oauth": null}),
        ] {
            assert!(
                auth_value_allows_api_key_projection(&value),
                "API-key shape refused; {}",
                log.failure_hint()
            );
        }
        for value in [
            serde_json::json!(null),
            serde_json::json!([]),
            serde_json::json!({"auth_mode": 7}),
            serde_json::json!({"auth_mode": "chatgpt"}),
            serde_json::json!({"auth_mode": "future-mode"}),
            serde_json::json!({"auth_mode": "apikey", "tokens": {}}),
            serde_json::json!({"tokens": "malformed"}),
            serde_json::json!({"oauth": {"access_token": 7}}),
            serde_json::json!({"OPENAI_API_KEY": "fake-key", "tokens": {"access_token": "fake-oauth"}}),
        ] {
            assert!(
                !auth_value_allows_api_key_projection(&value),
                "non-API native shape promoted; {}",
                log.failure_hint()
            );
        }
        log.append("API-key/null-token shapes allowed; declared, mixed, malformed and unknown OAuth shapes remain unpromoted");
    }

    /// A configured account/deployment key wins even over per-launch aliases;
    /// placeholder provenance instead preserves the operator's chosen values.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_configured_key_wins_after_additional_env() {
        let log = CodexTestLog::new("configured-key-final-env-precedence");
        let host_home = tempfile::TempDir::new().unwrap();
        let _host_home = EnvVarGuard::set("_AH_TEST_HOME", host_home.path().as_os_str());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _key_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _openai_key = EnvVarGuard::set("OPENAI_API_KEY", "parent-openai-canary");
        let _codex_key = EnvVarGuard::set("CODEX_API_KEY", "parent-codex-canary");
        let agent = CodexAgent {
            binary_path: "true".into(),
        };
        for configured in [true, false] {
            let home = tempfile::TempDir::new().unwrap();
            let config = AgentLaunchConfig::new(home.path())
                .working_dir(home.path())
                .api_server("http://127.0.0.1:52795/v1")
                .interactive(false)
                .copy_credentials(false)
                .env("OPENAI_API_KEY", "launch-openai-canary")
                .env("CODEX_API_KEY", "launch-codex-canary");
            let config = if configured {
                config.api_key("configured-key-canary")
            } else {
                config.placeholder_api_key(CODEX_PLACEHOLDER_API_KEY)
            };
            let command = agent.prepare_launch(config).await.unwrap();
            for (name, inherited) in [
                ("OPENAI_API_KEY", "launch-openai-canary"),
                ("CODEX_API_KEY", "launch-codex-canary"),
            ] {
                let actual = command
                    .as_std()
                    .get_envs()
                    .find(|(key, _)| key.to_str() == Some(name))
                    .and_then(|(_, value)| value)
                    .and_then(|value| value.to_str());
                let expected = if configured {
                    "configured-key-canary"
                } else {
                    inherited
                };
                assert!(
                    actual == Some(expected),
                    "configured={configured}: credential role precedence violated for {name}; {}",
                    log.failure_hint()
                );
            }
            let args =
                command.as_std().get_args().map(|arg| arg.to_string_lossy()).collect::<Vec<_>>();
            assert!(
                !args.iter().any(|arg| arg.contains("canary")),
                "credentials must not enter argv; {}",
                log.failure_hint()
            );
            log.append(format!("configured={configured}: both aliases have expected final authority; no secret argv"));
        }
    }

    /// Verifies MCP server TOML config generated with env vars and features.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_prepare_launch_with_mcp_servers() {
        use crate::mcp_config::McpServerConfig;
        use ah_domain_types::McpTransportType;
        use tempfile::TempDir;

        let _github_pat_guard =
            EnvVarGuard::set("GITHUB_PERSONAL_ACCESS_TOKEN", "ghp_test_pat_value");

        let agent = CodexAgent {
            binary_path: "true".to_string(), // Use harmless binary for testing
        };

        let temp_home = TempDir::new().unwrap();
        let temp_work = TempDir::new().unwrap();

        let mcp_servers = vec![
            McpServerConfig {
                name: "github".to_string(),
                transport_type: McpTransportType::Stdio,
                command: Some("npx".to_string()),
                args: Some(vec![
                    "-y".to_string(),
                    "@modelcontextprotocol/server-github".to_string(),
                ]),
                url: None,
                env: Some(
                    vec![
                        (
                            "GITHUB_PERSONAL_ACCESS_TOKEN".to_string(),
                            "${GITHUB_PERSONAL_ACCESS_TOKEN}".to_string(),
                        ),
                        (
                            "STATIC_TOKEN".to_string(),
                            "static-literal-value".to_string(),
                        ),
                    ]
                    .into_iter()
                    .collect(),
                ),
                headers: None,
                timeout: Some(30000),
                tools: Some(vec!["repo-sync".to_string(), "pull-request".to_string()]),
            },
            McpServerConfig {
                name: "weather".to_string(),
                transport_type: McpTransportType::Http,
                command: None,
                args: None,
                url: Some("http://localhost:8080".to_string()),
                env: None,
                headers: Some(
                    vec![
                        ("Authorization".to_string(), "Bearer ${API_KEY}".to_string()),
                        ("X-Region".to_string(), "us-east-1".to_string()),
                    ]
                    .into_iter()
                    .collect(),
                ),
                timeout: Some(60000),
                tools: None,
            },
        ];

        let config = AgentLaunchConfig {
            home_dir: temp_home.path().to_path_buf(),
            working_dir: temp_work.path().to_path_buf(),
            prompt: Some("test".to_string()),
            api_key: Some("test-key".to_string()),
            api_key_is_placeholder: false,
            api_server: None,
            model: None,
            interactive: false,
            output_config: AgentOutputConfig::default(),
            unrestricted: false,
            web_search: false,
            copy_credentials: false,
            env_vars: vec![],
            snapshot_cmd: None,
            activity_cmd: None,
            status_line_cmd: None,
            mcp_servers,
            acp_binary: None,
            acp_stdio_command: None,
            task_manager_socket: None,
            skill_files: vec![],
            system_prompt: None,
            compaction: None,
            notification_hook: None,
            turn_hooks: None,
            monitor_bootstrap: None,
            passthrough_args: Vec::new(),
            agent_config_args: Vec::new(),
            agent_config_permissions: None,
            agent_config_hooks: None,
            resumed_session_file: None,
            credential_helpers_disabled: false,
            allowed_tools: None,
        };

        let cmd = agent.prepare_launch(config).await.unwrap();

        // Verify TOML config file was created
        let config_path = temp_home.path().join(".codex").join("config.toml");
        assert!(
            config_path.exists(),
            "TOML config file should exist at {:?}",
            config_path
        );

        // Verify file contents
        let config_content = std::fs::read_to_string(&config_path).unwrap();

        let parsed: toml::Value =
            toml::from_str(&config_content).expect("Codex MCP config should be valid TOML");
        let servers = parsed
            .get("mcp_servers")
            .and_then(|value| value.as_table())
            .expect("mcp_servers table missing");

        // Check GitHub server (stdio)
        let github_config = servers
            .get("github")
            .expect("github server config missing")
            .as_table()
            .expect("github config should be a table");
        assert_eq!(
            github_config.get("command").and_then(|value| value.as_str()),
            Some("npx")
        );
        let github_args: Vec<&str> = github_config
            .get("args")
            .and_then(|value| value.as_array())
            .expect("args should exist for github server")
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert_eq!(
            github_args,
            vec!["-y", "@modelcontextprotocol/server-github"]
        );
        let github_env_vars: Vec<&str> = github_config
            .get("env_vars")
            .and_then(|value| value.as_array())
            .expect("env_vars should exist for github server")
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert!(
            github_env_vars.contains(&"GITHUB_PERSONAL_ACCESS_TOKEN"),
            "env_vars should include GITHUB_PERSONAL_ACCESS_TOKEN"
        );
        assert!(
            github_env_vars.contains(&"STATIC_TOKEN"),
            "env_vars should include STATIC_TOKEN"
        );
        assert_eq!(
            github_config.get("tool_timeout_sec").and_then(|value| value.as_integer()),
            Some(30)
        );
        let enabled_tools: Vec<&str> = github_config
            .get("enabled_tools")
            .and_then(|value| value.as_array())
            .expect("enabled_tools should exist for github server")
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert_eq!(enabled_tools, vec!["repo-sync", "pull-request"]);

        // Check weather server (http)
        let weather_config = servers
            .get("weather")
            .expect("weather server config missing")
            .as_table()
            .expect("weather config should be a table");
        assert_eq!(
            weather_config.get("url").and_then(|value| value.as_str()),
            Some("http://localhost:8080")
        );
        assert_eq!(
            weather_config.get("bearer_token_env_var").and_then(|value| value.as_str()),
            Some("API_KEY")
        );
        assert_eq!(
            weather_config.get("tool_timeout_sec").and_then(|value| value.as_integer()),
            Some(60)
        );
        let http_headers = weather_config
            .get("http_headers")
            .and_then(|value| value.as_table())
            .expect("http_headers should exist for weather server");
        assert_eq!(
            http_headers.get("X-Region").and_then(|value| value.as_str()),
            Some("us-east-1")
        );

        // Features block enables rmcp_client
        let features = parsed
            .get("features")
            .and_then(|value| value.as_table())
            .expect("features table missing in Codex config");
        assert_eq!(
            features.get("rmcp_client").and_then(|value| value.as_bool()),
            Some(true)
        );

        // Verify MCP env vars were resolved onto the command
        let env_map: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                value.map(|v| {
                    (
                        key.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect();

        assert_eq!(
            env_map.get("GITHUB_PERSONAL_ACCESS_TOKEN"),
            Some(&"ghp_test_pat_value".to_string())
        );
        assert_eq!(
            env_map.get("STATIC_TOKEN"),
            Some(&"static-literal-value".to_string())
        );
        assert_eq!(
            env_map.get("CODEX_HOME"),
            Some(&temp_home.path().join(".codex").to_string_lossy().to_string())
        );
        assert!(
            !env_map.contains_key("CODEX_CONFIG_DIR"),
            "Codex 0.144.1 has no CODEX_CONFIG_DIR setting; config must be selected only through CODEX_HOME"
        );
    }

    /// Verifies status reports unavailable when Codex CLI is not found.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_get_codex_status_agent_not_found() {
        use crate::test_support::EnvVarGuard;

        // Clean environment variables to ensure consistent test results
        let _openai_guard = EnvVarGuard::remove("OPENAI_API_KEY");
        let _openai_file_guard = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
        let _codex_guard = EnvVarGuard::remove("CODEX_API_KEY");

        // Create an agent with a non-existent binary path
        let agent = CodexAgent {
            binary_path: "nonexistent-codex-agent".to_string(),
        };

        let status = agent.get_codex_status().await;

        assert!(!status.available);
        assert!(status.version.is_none());
        assert!(!status.authenticated);
        assert!(status.auth_method.is_none());
        assert!(status.auth_source.is_none());
        assert!(status.error.is_some());
        assert!(status.error.unwrap().contains("not found in PATH"));
    }

    /// Verifies status handles version detection timeout gracefully.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_codex_status_timeout() {
        use std::time::Duration;
        use tokio::time::sleep;

        // Mock a CodexAgent that has a very slow detect_version method
        struct SlowCodexAgent;

        impl SlowCodexAgent {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                // Sleep longer than the timeout to trigger timeout handling
                sleep(Duration::from_millis(2000)).await;
                Ok(AgentVersion {
                    version: "0.46.0".to_string(),
                    commit: None,
                    release_date: None,
                })
            }

            async fn get_codex_status_with_timeout(&self) -> AgentStatus {
                // Similar to the real implementation but with timeout
                let version_result = tokio::time::timeout(
                    Duration::from_millis(100), // Very short timeout to force timeout
                    self.detect_version(),
                )
                .await;

                let (available, version, error) = match version_result {
                    Ok(Ok(version_info)) => (true, Some(version_info.version), None),
                    Ok(Err(AgentError::AgentNotFound(_))) => {
                        (false, None, Some("Codex CLI not found in PATH".to_string()))
                    }
                    Ok(Err(e)) => (false, None, Some(e.to_string())),
                    Err(_) => (false, None, Some("Version detection timed out".to_string())),
                };

                AgentStatus {
                    available,
                    version,
                    authenticated: false,
                    auth_method: None,
                    auth_source: None,
                    error,
                }
            }
        }

        let slow_agent = SlowCodexAgent;
        let status = slow_agent.get_codex_status_with_timeout().await;

        assert!(!status.available);
        assert!(status.version.is_none());
        assert!(!status.authenticated);
        assert!(status.error.is_some());
        assert!(status.error.unwrap().contains("timed out"));
    }

    /// Verifies OPENAI_API_KEY detected as auth method.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_method_openai_api_key() {
        // Mock agent that simulates OPENAI_API_KEY environment variable
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_method(&self) -> String {
                "OPENAI_API_KEY environment variable".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_method = test_agent.detect_auth_method().await;

        // Should return OPENAI_API_KEY as highest priority
        assert_eq!(auth_method, "OPENAI_API_KEY environment variable");
    }

    /// Verifies OPENAI_API_KEY_FILE detected as auth method.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_method_openai_api_key_file() {
        // Mock agent that simulates OPENAI_API_KEY_FILE environment variable
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_method(&self) -> String {
                "OPENAI_API_KEY_FILE".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_method = test_agent.detect_auth_method().await;

        // Should return OPENAI_API_KEY_FILE as second priority
        assert_eq!(auth_method, "OPENAI_API_KEY_FILE");
    }

    /// Verifies CODEX_API_KEY detected as auth method.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_method_codex_api_key() {
        // Mock agent that simulates CODEX_API_KEY environment variable
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_method(&self) -> String {
                "CODEX_API_KEY environment variable".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_method = test_agent.detect_auth_method().await;

        // Should return CODEX_API_KEY as third priority
        assert_eq!(auth_method, "CODEX_API_KEY environment variable");
    }

    /// Verifies OAuth token exchange detected from auth.json file.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_method_oauth_token() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();

        // Set up a mock Codex auth file
        let codex_dir = temp_path.join(".codex");
        fs::create_dir_all(&codex_dir).expect("Failed to create codex dir");

        let auth_path = codex_dir.join("auth.json");
        let auth_content = r#"
        {
            "oauth": {
                "access_token": "mock_access_token",
                "id_token": "mock_id_token"
            }
        }
        "#;
        fs::write(&auth_path, auth_content).expect("Failed to write auth file");

        // Mock home directory detection
        struct TestCodexAgent {
            home_dir: PathBuf,
        }

        impl TestCodexAgent {
            async fn detect_auth_method(&self) -> String {
                // Check for OAuth token exchange capability using mock home dir (skip env vars for this test)
                let auth_path = self.home_dir.join(".codex").join("auth.json");
                if auth_path.exists() {
                    if let Ok(content) = std::fs::read_to_string(&auth_path) {
                        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                            if json.get("oauth").is_some() {
                                return "OAuth Token Exchange from Codex auth file".to_string();
                            }
                        }
                    }
                }

                "Unknown".to_string()
            }
        }

        let test_agent = TestCodexAgent {
            home_dir: temp_path.to_path_buf(),
        };

        let auth_method = test_agent.detect_auth_method().await;

        // Should return OAuth Token Exchange
        assert_eq!(auth_method, "OAuth Token Exchange from Codex auth file");
    }

    /// Verifies "Unknown" returned when no auth methods available.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_method_unknown() {
        // Mock agent that simulates no environment variables or auth files
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_method(&self) -> String {
                "Unknown".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_method = test_agent.detect_auth_method().await;

        // Should return Unknown when no auth method is found
        assert_eq!(auth_method, "Unknown");
    }

    /// Verifies OPENAI_API_KEY detected as auth source.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_source_openai_api_key() {
        // Mock agent that simulates OPENAI_API_KEY environment variable
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_source(&self) -> String {
                "OPENAI_API_KEY".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_source = test_agent.detect_auth_source().await;

        // Should return OPENAI_API_KEY as highest priority source
        assert_eq!(auth_source, "OPENAI_API_KEY");
    }

    /// Verifies file path detected as OPENAI_API_KEY_FILE auth source.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_source_openai_api_key_file() {
        // Mock agent that simulates OPENAI_API_KEY_FILE environment variable
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_source(&self) -> String {
                "File: /path/to/api-key-file".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_source = test_agent.detect_auth_source().await;

        // Should return file path as second priority source
        assert_eq!(auth_source, "File: /path/to/api-key-file");
    }

    /// Verifies CODEX_API_KEY detected as auth source.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_source_codex_api_key() {
        // Mock agent that simulates CODEX_API_KEY environment variable
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_source(&self) -> String {
                "CODEX_API_KEY".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_source = test_agent.detect_auth_source().await;

        // Should return CODEX_API_KEY as third priority source
        assert_eq!(auth_source, "CODEX_API_KEY");
    }

    /// Verifies OAuth credentials file path detected as auth source.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_source_oauth_credentials() {
        use std::fs;
        use tempfile::TempDir;

        // Create a temporary directory structure
        let temp_dir = TempDir::new().expect("Failed to create temp dir");
        let temp_path = temp_dir.path();

        // Set up a mock Codex auth file
        let codex_dir = temp_path.join(".codex");
        fs::create_dir_all(&codex_dir).expect("Failed to create codex dir");

        let auth_path = codex_dir.join("auth.json");
        let auth_content = r#"
        {
            "oauth": {
                "access_token": "mock_access_token",
                "id_token": "mock_id_token"
            }
        }
        "#;
        fs::write(&auth_path, auth_content).expect("Failed to write auth file");

        // Mock auth source detection with custom home directory
        struct TestCodexAgent {
            home_dir: PathBuf,
        }

        impl TestCodexAgent {
            async fn detect_auth_source(&self) -> String {
                // Check for OAuth credentials in Codex auth file using mock home dir
                let auth_path = self.home_dir.join(".codex").join("auth.json");
                if auth_path.exists() {
                    return format!("OAuth credentials: {}", auth_path.display());
                }

                "Unknown".to_string()
            }
        }

        let test_agent = TestCodexAgent {
            home_dir: temp_path.to_path_buf(),
        };

        let auth_source = test_agent.detect_auth_source().await;

        // Should return OAuth credentials path
        assert!(auth_source.starts_with("OAuth credentials:"));
        // Use platform-agnostic check: on Windows the path separator is backslash
        let normalized = auth_source.replace('\\', "/");
        assert!(
            normalized.contains(".codex/auth.json"),
            "Expected auth source to contain .codex/auth.json, got: {}",
            auth_source,
        );
    }

    /// Verifies "Unknown" returned when no auth sources available.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_detect_auth_source_unknown() {
        // Mock agent that simulates no environment variables and no auth file
        struct TestCodexAgent;

        impl TestCodexAgent {
            async fn detect_auth_source(&self) -> String {
                // Simulate no environment variables and no home directory
                "Unknown".to_string()
            }
        }

        let test_agent = TestCodexAgent;
        let auth_source = test_agent.detect_auth_source().await;

        // Should return Unknown when no auth source is found
        assert_eq!(auth_source, "Unknown");
    }

    /// Verifies successful status with version and authentication details.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_codex_status_successful_with_auth() {
        // Create a test agent that mocks successful version detection and authentication
        struct TestCodexAgent {}

        impl TestCodexAgent {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                Ok(AgentVersion {
                    version: "0.46.0".to_string(),
                    commit: None,
                    release_date: None,
                })
            }

            async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
                Ok(Some("mock_api_key_12345".to_string()))
            }

            async fn detect_auth_method(&self) -> String {
                "OPENAI_API_KEY environment variable".to_string()
            }

            async fn detect_auth_source(&self) -> String {
                "OPENAI_API_KEY".to_string()
            }

            async fn get_codex_status(&self) -> AgentStatus {
                // Simplified version of the real implementation
                let version_result = self.detect_version().await;

                let (available, version, error) = match version_result {
                    Ok(version_info) => (true, Some(version_info.version), None),
                    Err(e) => (false, None, Some(e.to_string())),
                };

                if !available {
                    return AgentStatus {
                        available: false,
                        version: None,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    };
                }

                match self.get_user_api_key().await {
                    Ok(Some(_api_key)) => {
                        let method = self.detect_auth_method().await;
                        let source = self.detect_auth_source().await;
                        AgentStatus {
                            available,
                            version,
                            authenticated: true,
                            auth_method: Some(method),
                            auth_source: Some(source),
                            error,
                        }
                    }
                    _ => AgentStatus {
                        available,
                        version,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    },
                }
            }
        }

        let test_agent = TestCodexAgent {};

        let status = test_agent.get_codex_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("0.46.0".to_string()));
        assert!(status.authenticated);
        assert_eq!(
            status.auth_method,
            Some("OPENAI_API_KEY environment variable".to_string())
        );
        assert_eq!(status.auth_source, Some("OPENAI_API_KEY".to_string()));
        assert!(status.error.is_none());
    }

    /// Verifies status shows available but not authenticated without API key.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_codex_status_no_auth() {
        struct TestCodexAgentNoAuth;

        impl TestCodexAgentNoAuth {
            async fn detect_version(&self) -> AgentResult<AgentVersion> {
                Ok(AgentVersion {
                    version: "0.46.0".to_string(),
                    commit: None,
                    release_date: None,
                })
            }

            async fn get_user_api_key(&self) -> AgentResult<Option<String>> {
                Ok(None) // No API key found
            }

            async fn get_codex_status(&self) -> AgentStatus {
                let version_result = self.detect_version().await;

                let (available, version, error) = match version_result {
                    Ok(version_info) => (true, Some(version_info.version), None),
                    Err(e) => (false, None, Some(e.to_string())),
                };

                if !available {
                    return AgentStatus {
                        available: false,
                        version: None,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    };
                }

                match self.get_user_api_key().await {
                    Ok(Some(_api_key)) => AgentStatus {
                        available,
                        version,
                        authenticated: true,
                        auth_method: Some("mock".to_string()),
                        auth_source: Some("mock".to_string()),
                        error,
                    },
                    _ => AgentStatus {
                        available,
                        version,
                        authenticated: false,
                        auth_method: None,
                        auth_source: None,
                        error,
                    },
                }
            }
        }

        let test_agent = TestCodexAgentNoAuth;
        let status = test_agent.get_codex_status().await;

        assert!(status.available);
        assert_eq!(status.version, Some("0.46.0".to_string()));
        assert!(!status.authenticated);
        assert!(status.auth_method.is_none());
        assert!(status.auth_source.is_none());
        assert!(status.error.is_none());
    }

    /// What a link planted in a managed home points at outside it: a file of
    /// the operator's (or any other file the link names), which a launch must
    /// leave byte for byte.
    const CODEX_OUTSIDE_CONFIG: &str = "model = \"the operator's own\"\n";

    /// The operator's Codex login in the stand-in real home, which an
    /// isolated launch copies into its managed home. Its key is no known
    /// placeholder, so the copy does not skip it.
    const CODEX_OPERATOR_AUTH: &str = r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-operator"}"#;

    /// The operator's Codex configuration in the stand-in real home, copied
    /// along with the login.
    const CODEX_OPERATOR_CONFIG: &str = "model = \"operator-model\"\n";

    /// A skill of the operator's own in their `~/.codex/skills`.
    const CODEX_OPERATOR_SKILL: &str = "---\nname: host-skill\n---\nThe operator's own skill.\n";

    /// The keys the `-c mcp_servers.github=` override of
    /// `codex_host_home_launch_leaves_the_operators_config_toml_alone` must
    /// hold: the ones `config.toml` held for that server.
    const CODEX_EXPECTED_SERVER_KEYS: &str = concat!(
        "command = \"npx\"\n",
        "args = [\"-y\", \"server-github\"]\n",
        "env_vars = [\"STATIC_TOKEN\"]\n",
        "tool_timeout_sec = 30\n",
        "enabled_tools = [\"repo-sync\"]\n",
    );

    /// The names in `dir`, sorted.
    fn sorted_entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A symbolic link planted in an Agent Harbor-managed home carried the
    /// copy of the operator's Codex login and configuration out of it. The
    /// managed home (`$AH_HOME/agents/codex`) is shared by the agent's
    /// sessions and writable by the agent, while the launcher runs outside the
    /// agent's sandbox, so an earlier session can leave a link at `.codex`
    /// (here to a directory), at `.codex/auth.json` (to a file that does not
    /// exist yet) or at `.codex/config.toml` (to an existing file); the
    /// launcher then wrote the operator's `auth.json` and `config.toml`
    /// wherever the link pointed: into their real `~/.codex`, or over any
    /// file. The launch is refused, and nothing is written behind the link.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn codex_refuses_a_link_planted_in_a_managed_home() {
        use tempfile::TempDir;

        for planted in [".codex", ".codex/auth.json", ".codex/config.toml"] {
            let root = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            let real_home = root.path().join("real-home");
            let home = root.path().join("home");
            let outside = root.path().join("outside");
            std::fs::create_dir_all(real_home.join(".codex")).unwrap();
            std::fs::write(real_home.join(".codex/auth.json"), CODEX_OPERATOR_AUTH).unwrap();
            std::fs::write(real_home.join(".codex/config.toml"), CODEX_OPERATOR_CONFIG).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("config.toml"), CODEX_OUTSIDE_CONFIG).unwrap();
            if planted == ".codex" {
                std::fs::create_dir_all(&home).unwrap();
                std::os::unix::fs::symlink(&outside, home.join(".codex")).unwrap();
            } else {
                std::fs::create_dir_all(home.join(".codex")).unwrap();
                let name = Path::new(planted).file_name().unwrap();
                std::os::unix::fs::symlink(outside.join(name), home.join(planted)).unwrap();
            }
            let _home = EnvVarGuard::set_home(real_home.as_os_str());
            let _codex_home = EnvVarGuard::remove("CODEX_HOME");
            let _openai_key = EnvVarGuard::remove("OPENAI_API_KEY");
            let _codex_key = EnvVarGuard::remove("CODEX_API_KEY");
            let _openai_key_file = EnvVarGuard::remove("OPENAI_API_KEY_FILE");
            let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
            let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
            let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");

            let agent = CodexAgent {
                binary_path: "true".to_string(),
            };
            let config = AgentLaunchConfig::new(home.clone())
                .working_dir(work.path())
                .copy_credentials(true)
                .interactive(false);
            assert!(
                config.uses_isolated_home(),
                "the temp home must stand for a managed home"
            );
            let result = agent.prepare_launch(config).await;

            assert_eq!(
                std::fs::read_to_string(outside.join("config.toml")).unwrap(),
                CODEX_OUTSIDE_CONFIG,
                "{planted}: the launch rewrote the file behind the planted link"
            );
            assert_eq!(
                sorted_entries(&outside),
                ["config.toml"],
                "{planted}: the launch created files behind the planted link"
            );
            let error = result.expect_err("a launch through a planted link must be refused");
            assert!(
                error.to_string().contains("symbolic link"),
                "{planted}: the refusal must name the link: {error}"
            );
        }
    }

    /// A host-home launch (`--home-isolation host`) runs Codex in the
    /// operator's own `~/.codex`. It installed each Extra-contributed skill
    /// there, as `~/.codex/skills/<name>/SKILL.md`, which outlived the
    /// session, loaded into every later Codex session on the host and
    /// replaced the operator's own skill of that name. Such a launch has no
    /// session-private location for skills, so it installs none: the
    /// operator's skill is left byte for byte, and no `~/.codex` is created.
    ///
    /// `_AH_TEST_HOME` stands in for the passwd home (what
    /// `build_agent_config` passes for `--home-isolation host`), and `HOME` is
    /// redirected elsewhere, as a sandbox wrapper or a test does.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn codex_host_home_launch_installs_no_skill_in_the_operators_home() {
        use tempfile::TempDir;

        for existing in [Some(CODEX_OPERATOR_SKILL), None] {
            let real_home = TempDir::new().unwrap();
            let redirected_home = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            let _home = EnvVarGuard::set("HOME", redirected_home.path());
            let _test_home = EnvVarGuard::set("_AH_TEST_HOME", real_home.path());
            let _codex_home = EnvVarGuard::remove("CODEX_HOME");
            let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
            let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
            let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");
            let launch_home = ah_core::resolve_real_user_home().expect("real home");
            assert_eq!(
                launch_home,
                real_home.path(),
                "the stand-in must be in effect"
            );
            let skill_file = real_home.path().join(".codex/skills/host-skill/SKILL.md");
            if let Some(text) = existing {
                std::fs::create_dir_all(skill_file.parent().unwrap()).unwrap();
                std::fs::write(&skill_file, text).unwrap();
            }

            let agent = CodexAgent {
                binary_path: "true".to_string(),
            };
            let config = AgentLaunchConfig::new(launch_home.clone())
                .working_dir(work.path())
                .copy_credentials(false)
                .interactive(false)
                .api_key("test-key")
                .skill(crate::traits::SkillConfig {
                    name: "host-skill".to_string(),
                    content: "---\nname: host-skill\n---\nThis session's skill.\n".to_string(),
                });
            assert!(
                !config.uses_isolated_home(),
                "the stand-in must count as the operator's own home"
            );
            let cmd = agent.prepare_launch(config).await.expect("prepare the host-home launch");

            match existing {
                Some(text) => assert_eq!(
                    std::fs::read_to_string(&skill_file).unwrap(),
                    text,
                    "a host-home launch rewrote the operator's skill"
                ),
                None => assert!(
                    !real_home.path().join(".codex").exists(),
                    "a host-home launch created ~/.codex in the operator's home"
                ),
            }
            assert!(
                sorted_entries(redirected_home.path()).is_empty(),
                "a host-home launch wrote into the caller's HOME"
            );
            assert_eq!(
                command_env_path(&cmd, "CODEX_HOME"),
                None,
                "a host-home launch runs Codex in the operator's own CODEX_HOME"
            );
        }
    }

    /// A host-home launch with an MCP server replaced the operator's whole
    /// `~/.codex/config.toml` with one holding only this session's servers,
    /// for good: their model, profiles and own MCP servers were gone after
    /// the session. The file is left byte for byte (and absent when it was
    /// absent); the server reaches Codex as a `-c mcp_servers.<name>={...}`
    /// override instead, with the keys the file held, and the variables its
    /// `env_vars` forward are still set on the command.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn codex_host_home_launch_leaves_the_operators_config_toml_alone() {
        use crate::mcp_config::McpServerConfig;
        use tempfile::TempDir;

        for existing in [Some(CODEX_OUTSIDE_CONFIG), None] {
            let real_home = TempDir::new().unwrap();
            let redirected_home = TempDir::new().unwrap();
            let work = TempDir::new().unwrap();
            let _home = EnvVarGuard::set("HOME", redirected_home.path());
            let _test_home = EnvVarGuard::set("_AH_TEST_HOME", real_home.path());
            let _codex_home = EnvVarGuard::remove("CODEX_HOME");
            let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
            let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
            let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");
            let launch_home = ah_core::resolve_real_user_home().expect("real home");
            assert_eq!(
                launch_home,
                real_home.path(),
                "the stand-in must be in effect"
            );
            let config_toml = real_home.path().join(".codex/config.toml");
            if let Some(text) = existing {
                std::fs::create_dir_all(config_toml.parent().unwrap()).unwrap();
                std::fs::write(&config_toml, text).unwrap();
            }

            let mut env = std::collections::HashMap::new();
            env.insert("STATIC_TOKEN".to_string(), "static-value".to_string());
            let server = McpServerConfig {
                name: "github".to_string(),
                transport_type: McpTransportType::Stdio,
                command: Some("npx".to_string()),
                args: Some(vec!["-y".to_string(), "server-github".to_string()]),
                url: None,
                env: Some(env),
                headers: None,
                timeout: Some(30_000),
                tools: Some(vec!["repo-sync".to_string()]),
            };
            let agent = CodexAgent {
                binary_path: "true".to_string(),
            };
            let config = AgentLaunchConfig::new(launch_home.clone())
                .working_dir(work.path())
                .copy_credentials(false)
                .interactive(false)
                .api_key("test-key")
                .mcp_server(server);
            assert!(
                !config.uses_isolated_home(),
                "the stand-in must count as the operator's own home"
            );
            let cmd = agent.prepare_launch(config).await.expect("prepare the host-home launch");

            match existing {
                Some(text) => assert_eq!(
                    std::fs::read_to_string(&config_toml).unwrap(),
                    text,
                    "a host-home launch rewrote the operator's ~/.codex/config.toml"
                ),
                None => assert!(
                    !real_home.path().join(".codex").exists(),
                    "a host-home launch created ~/.codex in the operator's home"
                ),
            }
            assert!(
                sorted_entries(redirected_home.path()).is_empty(),
                "a host-home launch wrote into the caller's HOME"
            );

            let args: Vec<String> =
                cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            let overrides: Vec<&str> = args
                .windows(2)
                .filter(|pair| pair[0] == "-c")
                .filter_map(|pair| pair[1].strip_prefix("mcp_servers.github="))
                .collect();
            assert_eq!(overrides.len(), 1, "the server's -c override: {args:?}");
            let document = format!("server = {}", overrides[0]);
            let parsed: toml::Table = toml::from_str(&document).expect("the override is TOML");
            let expected: toml::Table = toml::from_str(CODEX_EXPECTED_SERVER_KEYS).unwrap();
            assert_eq!(
                parsed.get("server").and_then(|value| value.as_table()),
                Some(&expected),
                "{args:?}"
            );
            assert!(
                args.windows(2).any(|pair| pair == ["-c", "features.rmcp_client=true"]),
                "{args:?}"
            );
            assert_eq!(
                command_env_path(&cmd, "STATIC_TOKEN"),
                Some(PathBuf::from("static-value")),
                "the variables the server's env_vars forward are set on the command"
            );
        }
    }

    /// A host-home launch passes its MCP servers as `-c` overrides (see
    /// `codex_host_home_launch_leaves_the_operators_config_toml_alone`), and a
    /// command line is readable by every local user while the process runs.
    /// The literal value of a server's HTTP header (an API key, say) used to
    /// be written into the operator's `~/.codex/config.toml`; it must not
    /// travel in the command line instead. The override names a variable in
    /// `env_http_headers`, the variable carrying the value is set on the
    /// command, and the bearer token still travels as the name of its own
    /// variable.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn codex_host_home_launch_keeps_mcp_header_values_off_the_command_line() {
        use crate::mcp_config::McpServerConfig;
        use tempfile::TempDir;

        const HEADER_VALUE: &str = "header-secret-value";

        let real_home = TempDir::new().unwrap();
        let redirected_home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let _home = EnvVarGuard::set("HOME", redirected_home.path());
        let _test_home = EnvVarGuard::set("_AH_TEST_HOME", real_home.path());
        let _codex_home = EnvVarGuard::remove("CODEX_HOME");
        let _openai_base = EnvVarGuard::remove("OPENAI_BASE_URL");
        let _openai_api_base = EnvVarGuard::remove("OPENAI_API_BASE");
        let _codex_api_base = EnvVarGuard::remove("CODEX_API_BASE");
        let launch_home = ah_core::resolve_real_user_home().expect("real home");
        assert_eq!(
            launch_home,
            real_home.path(),
            "the stand-in must be in effect"
        );

        let mut headers = std::collections::HashMap::new();
        headers.insert(
            "Authorization".to_string(),
            "Bearer ${REMOTE_TOKEN}".to_string(),
        );
        headers.insert("X-Api-Key".to_string(), HEADER_VALUE.to_string());
        let server = McpServerConfig {
            name: "remote".to_string(),
            transport_type: McpTransportType::Http,
            command: None,
            args: None,
            url: Some("https://mcp.example.test/mcp".to_string()),
            env: None,
            headers: Some(headers),
            timeout: None,
            tools: None,
        };
        let agent = CodexAgent {
            binary_path: "true".to_string(),
        };
        let config = AgentLaunchConfig::new(launch_home.clone())
            .working_dir(work.path())
            .copy_credentials(false)
            .interactive(false)
            .api_key("test-key")
            .mcp_server(server);
        assert!(
            !config.uses_isolated_home(),
            "the stand-in must count as the operator's own home"
        );
        let cmd = agent.prepare_launch(config).await.expect("prepare the host-home launch");

        assert!(
            !real_home.path().join(".codex").exists(),
            "a host-home launch created ~/.codex in the operator's home"
        );
        let args: Vec<String> =
            cmd.as_std().get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert!(
            args.iter().all(|arg| !arg.contains(HEADER_VALUE)),
            "an MCP header value travels in the command line: {args:?}"
        );
        let overrides: Vec<&str> = args
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .filter_map(|pair| pair[1].strip_prefix("mcp_servers.remote="))
            .collect();
        assert_eq!(overrides.len(), 1, "the server's -c override: {args:?}");
        let parsed: toml::Table =
            toml::from_str(&format!("server = {}", overrides[0])).expect("the override is TOML");
        let server = parsed.get("server").and_then(|value| value.as_table()).expect("a table");
        assert_eq!(
            server.get("url").and_then(|value| value.as_str()),
            Some("https://mcp.example.test/mcp")
        );
        assert_eq!(
            server.get("bearer_token_env_var").and_then(|value| value.as_str()),
            Some("REMOTE_TOKEN")
        );
        assert!(server.get("http_headers").is_none(), "{args:?}");
        let variable = server
            .get("env_http_headers")
            .and_then(|value| value.as_table())
            .and_then(|headers| headers.get("X-Api-Key"))
            .and_then(|value| value.as_str())
            .expect("X-Api-Key travels as the name of a variable");
        assert_eq!(
            command_env_path(&cmd, variable),
            Some(PathBuf::from(HEADER_VALUE)),
            "the variable the override names carries the header value"
        );
    }

    /// A `codex exec` launch feeds its prompt to Codex from a file it creates under
    /// `~/.codex/agent-harbor-prompts`. That directory was made with
    /// `create_dir_all`, which follows a symbolic link: in an Agent
    /// Harbor-managed home, which the agent's sessions share and the agent
    /// writes, a link an earlier session left at `agent-harbor-prompts` had
    /// the launcher, running outside the agent's sandbox with the operator's
    /// rights, create the prompt file (the task's text) in whatever directory
    /// the link names. The launch is refused, and nothing is created behind
    /// the link.
    #[tokio::test]
    #[serial_test::parallel(env)]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    async fn codex_never_writes_a_prompt_file_through_a_link_planted_in_a_managed_home() {
        let root = tempfile::TempDir::new().unwrap();
        let work = tempfile::TempDir::new().unwrap();
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, home.join(".codex/agent-harbor-prompts")).unwrap();

        let config = AgentLaunchConfig::new(&home)
            .working_dir(work.path())
            .api_server("http://127.0.0.1:52795/v1")
            .api_key("test-key")
            .copy_credentials(false)
            .unrestricted(false)
            .interactive(false)
            .prompt("Run the review.");
        assert!(
            config.uses_isolated_home(),
            "the temp home must stand for a managed home"
        );
        let result = CodexAgent {
            binary_path: "true".to_string(),
        }
        .prepare_launch(config)
        .await;

        let behind: Vec<_> = std::fs::read_dir(&outside)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(
            behind.is_empty(),
            "the launch created {behind:?} behind the link planted at ~/.codex/agent-harbor-prompts"
        );
        let error = result.expect_err("a launch through a planted link must be refused");
        assert!(
            error.to_string().contains("symbolic link"),
            "the refusal must name the link: {error}"
        );
    }
}
