// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent binary representation and utilities

use ah_domain_types::AgentSoftware;
use std::path::{Path, PathBuf};
use which::which;

/// Represents an agent binary that exists on the system PATH
#[derive(Clone, Debug)]
pub struct AgentBinary {
    /// Path to the agent binary
    pub path: std::path::PathBuf,
    /// Type of the agent
    pub agent_type: AgentSoftware,
    /// Version string of the agent
    pub version: String,
}

impl AgentBinary {
    /// Locate the agent's binary without starting it: its version is
    /// `unknown`, and a script whose interpreter is missing is still found.
    /// Returns `None` when no executable of that name is installed.
    ///
    /// A list of installed agents is built from this
    /// ([`crate::agent_catalog::LocalAgentCatalog`]): showing what is
    /// installed runs none of it.
    pub fn locate(agent_type: &AgentSoftware) -> Option<Self> {
        let (binary_name, override_env_var) = match agent_type {
            AgentSoftware::Codex => ("codex", Some("AH_CODEX_BINARY")),
            AgentSoftware::Claude => ("claude", Some("AH_CLAUDE_BINARY")),
            AgentSoftware::Copilot => ("copilot", None),
            AgentSoftware::Gemini => ("gemini", None),
            AgentSoftware::Opencode => ("opencode", None),
            AgentSoftware::Qwen => ("qwen", None),
            AgentSoftware::CursorCli => ("cursor", None),
            AgentSoftware::Goose => ("goose", None),
            AgentSoftware::Grok => ("grok", None),
            AgentSoftware::Amp => ("amp", None),
            AgentSoftware::Muse => ("muse", Some("AH_MUSE_BINARY")),
            AgentSoftware::Zcode => ("zcode", Some("AH_ZCODE_BINARY")),
            AgentSoftware::MinimaxCode => ("mcode", Some("AH_MCODE_BINARY")),
            AgentSoftware::AntiGravity => ("agy", Some("AH_AGY_BINARY")),
            AgentSoftware::Acp => ("acp-agent", None),
            AgentSoftware::CloudCodex
            | AgentSoftware::CloudCopilot
            | AgentSoftware::CloudCursor
            | AgentSoftware::Antigravity
            | AgentSoftware::Cursor => return None,
        };

        Some(AgentBinary {
            path: resolve_agent_binary_path(binary_name, override_env_var)?,
            agent_type: *agent_type,
            version: "unknown".to_string(),
        })
    }

    /// Attempts to locate and create an AgentBinary for the given agent type
    /// Returns None if the binary is not found in PATH or version detection fails
    ///
    /// Runs `claude --version` for Claude; [`Self::locate`] starts nothing.
    pub fn from_agent_type(agent_type: &AgentSoftware) -> Option<Self> {
        let located = Self::locate(agent_type)?;

        // Get version (agent-specific logic)
        //
        // For agents that are shell/Node.js scripts (e.g. `claude` is a Node.js CLI
        // installed by npm), the file may be present and have the executable bit set but
        // the script interpreter (e.g. `node`) may be absent from PATH when running
        // outside the nix dev shell.  In that case the OS returns exit code 127
        // ("Interpreter not found" / "No such file or directory for the shebang").
        //
        // We treat exit 127 or a spawn error as "binary not actually runnable" and
        // return `None` so the agent does not count as available.  Any other
        // non-zero exit (e.g. the binary ran but printed an error) is tolerated because
        // the binary is at least executable.
        let version = match agent_type {
            AgentSoftware::Claude => {
                probe_runnable_version(&located.path, AGENT_VERSION_PROBE_TIMEOUT)?
            }
            _ => located.version, // Other agents don't have version detection yet
        };

        Some(AgentBinary {
            path: located.path,
            agent_type: *agent_type,
            version,
        })
    }

    /// Returns the tools profile name used by the mock server
    pub fn tools_profile(&self) -> &str {
        match self.agent_type {
            AgentSoftware::Claude => "claude",
            AgentSoftware::Codex => "codex",
            AgentSoftware::Gemini => "gemini",
            AgentSoftware::Opencode => "opencode",
            AgentSoftware::Qwen => "qwen",
            AgentSoftware::CursorCli => "cursor-cli",
            AgentSoftware::Copilot => "copilot",
            AgentSoftware::Goose => "goose",
            AgentSoftware::Grok => "grok",
            AgentSoftware::Amp => "amp",
            AgentSoftware::Muse => "muse",
            AgentSoftware::Zcode => "zcode",
            AgentSoftware::MinimaxCode => "minimax-code",
            AgentSoftware::AntiGravity => "agy",
            AgentSoftware::Antigravity => "antigravity",
            AgentSoftware::Acp => "acp",
            AgentSoftware::CloudCodex => "cloud-codex",
            AgentSoftware::CloudCopilot => "cloud-copilot",
            AgentSoftware::CloudCursor => "cloud-cursor",
            AgentSoftware::Cursor => "cursor",
        }
    }
}

/// How long `<agent> --version` may take when an agent is resolved. A native
/// binary answers in milliseconds and a Node-based CLI in a second or two on a
/// cold cache.
const AGENT_VERSION_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The version `binary --version` reports, or `None` when the binary cannot
/// actually run here (see [`AgentBinary::from_agent_type`]).
///
/// The probe is bounded by `timeout`: one that does not answer is killed, with
/// its process group, and reaped
/// ([`ah_proc_contain::bounded_output::output_within`]), and the binary — which
/// does start — is reported with version `unknown` and a warning naming it,
/// instead of hanging the caller.
fn probe_runnable_version(binary: &Path, timeout: std::time::Duration) -> Option<String> {
    use ah_proc_contain::bounded_output::{BoundedOutputError, output_within};

    let mut command = std::process::Command::new(binary);
    // Run while a server chooses an agent, the probe is the server's child: it
    // gets none of the server's secrets (`crate::server_secrets`).
    crate::server_secrets::scrub_std(&mut command);
    command.arg("--version");
    match output_within(command, timeout) {
        Err(BoundedOutputError::TimedOut(limit)) => {
            tracing::warn!(
                binary = %binary.display(),
                timeout_secs = limit.as_secs_f64(),
                "`{} --version` did not answer within {}s and was killed; its version is unknown",
                binary.display(),
                limit.as_secs_f64()
            );
            Some("unknown".to_string())
        }
        Err(_) => {
            // Could not even spawn the process (missing executable, bad ELF, etc.)
            None
        }
        Ok(output) if output.status.code() == Some(127) => {
            // Exit 127 means the script interpreter (node, python, etc.) was not
            // found on PATH.  The file exists but cannot actually run here.
            None
        }
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let version_output = if !stdout.trim().is_empty() {
                stdout.to_string()
            } else {
                stderr.to_string()
            };
            // Extract version using regex (similar to ClaudeAgent::parse_version)
            Some(
                regex::Regex::new(r"(\d+\.\d+\.\d+)")
                    .unwrap()
                    .captures(&version_output)
                    .and_then(|caps| caps.get(1))
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_else(|| "unknown".to_string()),
            )
        }
    }
}

fn resolve_agent_binary_path(binary_name: &str, override_env_var: Option<&str>) -> Option<PathBuf> {
    if let Some(env_var) = override_env_var {
        if let Some(path) = resolve_override(env_var) {
            return Some(path);
        }
    }

    if let Some(home) = home_dir() {
        for candidate_dir in preferred_user_bin_dirs(&home) {
            let candidate = candidate_dir.join(binary_name);
            if is_executable_candidate(&candidate) {
                return Some(candidate);
            }

            #[cfg(windows)]
            {
                let candidate_exe = candidate.with_extension("exe");
                if is_executable_candidate(&candidate_exe) {
                    return Some(candidate_exe);
                }
            }
        }
    }

    which(binary_name).ok()
}

fn resolve_override(env_var: &str) -> Option<PathBuf> {
    let value = std::env::var_os(env_var)?;
    let value = value.to_string_lossy();
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let expanded = expand_tilde(trimmed);

    // If the override looks like a path, accept it only if it exists. Otherwise, treat it as
    // a binary name and resolve via PATH.
    if looks_like_path(trimmed) {
        return is_executable_candidate(&expanded).then_some(expanded);
    }

    which(expanded).ok()
}

fn looks_like_path(value: &str) -> bool {
    value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with('~')
        || value.contains(std::path::MAIN_SEPARATOR)
}

fn preferred_user_bin_dirs(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".local").join("bin"),
        home.join(".cargo").join("bin"),
        home.join(".npm-global").join("bin"),
        home.join(".local").join("share").join("pnpm"),
        home.join("bin"),
    ]
}

fn expand_tilde(value: &str) -> PathBuf {
    if value == "~" {
        if let Some(home) = home_dir() {
            return home;
        }
    }

    if let Some(stripped) = value.strip_prefix("~/") {
        if let Some(home) = home_dir() {
            return home.join(stripped);
        }
    }

    PathBuf::from(value)
}

/// The home whose `bin` directories this resolver searches.
///
/// Routed through [`crate::resolve_real_user_home`] rather than reading `HOME` /
/// `USERPROFILE` directly, for two reasons that pull the same way:
///
/// * **Isolation.** `resolve_real_user_home` honours `_AH_TEST_HOME`, the single
///   override a test uses to redirect every home this process resolves. Reading
///   the raw variables ignored it, so a test that redirected its home still had
///   this function search the DEVELOPER'S real `~/.local/bin` — and this
///   resolver then SPAWNS what it finds, to probe `--version`
///   (see [`AgentBinary::from_agent_type`]). That is a real agent launch behind
///   an isolated test's back.
/// * **Correctness.** On Windows the raw variables are not authoritative for the
///   real profile, and on unix `HOME` is trivially reassigned; the shared
///   resolver consults the passwd database / known-folder API instead.
///
/// This deliberately matches the sibling resolver in
/// `ah_agents::binary_resolver`, which already used the shared helper.
fn home_dir() -> Option<PathBuf> {
    crate::resolve_real_user_home()
}

fn is_executable_candidate(path: &Path) -> bool {
    if !path.exists() || !path.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            return meta.permissions().mode() & 0o111 != 0;
        }
        false
    }

    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    fn write_script(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}")).expect("write stand-in");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    /// The `--version` probe is a real child that reports its
    /// environment: none of the server's secrets planted here reaches it, a
    /// name that is not one does.
    #[serial_test::serial(env)]
    #[test]
    fn a_version_probe_inherits_no_server_secret() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = dir.path().join("env.txt");
        let binary = dir.path().join("claude");
        write_script(
            &binary,
            &format!("env > '{}'\necho '2.1.0 (Claude Code)'\n", report.display()),
        );
        // SAFETY: serialized with the other tests that touch the environment.
        unsafe {
            std::env::set_var("AH_VAULT_PASSPHRASE", "planted-passphrase");
            std::env::set_var("AH_SHIELD_SECRET", "planted-shield");
            std::env::set_var("AH_SESSION_ID", "kept-session");
        }
        let version = probe_runnable_version(&binary, Duration::from_secs(30));
        unsafe {
            std::env::remove_var("AH_VAULT_PASSPHRASE");
            std::env::remove_var("AH_SHIELD_SECRET");
            std::env::remove_var("AH_SESSION_ID");
        }
        assert!(version.is_some(), "vacuity: the probe ran");
        let seen = std::fs::read_to_string(&report).expect("the probe reported");
        assert!(
            seen.contains("AH_SESSION_ID=kept-session"),
            "vacuity: {seen}"
        );
        assert!(!seen.contains("planted"), "{seen}");
    }

    /// A binary whose `--version` never answers is listed with an unknown
    /// version at the probe's limit, and the probe's payload is killed.
    #[serial_test::parallel(env)]
    #[test]
    fn a_hung_version_probe_is_bounded_and_killed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pid_file = dir.path().join("payload.pid");
        let binary = dir.path().join("claude");
        write_script(
            &binary,
            &format!(
                "if [ \"$1\" = \"--version\" ]; then\n  sleep 600 &\n  echo $! > '{}'\n  wait\nfi\nexit 0\n",
                pid_file.display()
            ),
        );
        // Run it once, so the first-exec cost of a new file (macOS scans it
        // before it runs, which can outlast the short limit below) is not
        // charged to the probe.
        let warm_up = std::process::Command::new(&binary)
            .arg("warm-up")
            .stdin(std::process::Stdio::null())
            .status()
            .expect("run the stand-in once");
        assert!(
            warm_up.success(),
            "the stand-in's warm-up run failed: {warm_up}"
        );

        let started = Instant::now();
        let version = probe_runnable_version(&binary, Duration::from_millis(500));
        let elapsed = started.elapsed();

        assert_eq!(version.as_deref(), Some("unknown"));
        assert!(
            elapsed < Duration::from_secs(10),
            "the probe took {elapsed:?}"
        );
        let payload: i32 = std::fs::read_to_string(&pid_file)
            .expect("the stand-in recorded its payload")
            .trim()
            .parse()
            .expect("a pid");
        let deadline = Instant::now() + Duration::from_secs(10);
        // SAFETY: signal 0 only checks for the process's existence.
        while unsafe { libc::kill(payload, 0) } == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // SAFETY: as above.
        assert!(
            unsafe { libc::kill(payload, 0) } != 0,
            "the payload {payload} outlived the probe"
        );
    }

    /// A prompt answer is parsed; exit 127 (interpreter missing) means the
    /// binary cannot run here.
    #[serial_test::parallel(env)]
    #[test]
    fn a_prompt_version_is_parsed_and_exit_127_is_not_runnable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let answering = dir.path().join("answering");
        write_script(&answering, "echo '2.1.5 (Claude Code)'\n");
        assert_eq!(
            probe_runnable_version(&answering, Duration::from_secs(30)).as_deref(),
            Some("2.1.5")
        );

        let broken = dir.path().join("broken");
        write_script(&broken, "exit 127\n");
        assert_eq!(
            probe_runnable_version(&broken, Duration::from_secs(30)),
            None
        );
    }
}
