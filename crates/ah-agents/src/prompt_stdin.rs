// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delivery of an agent's prompt over the child's standard input, in a form that
//! survives being re-wrapped by a launcher.
//!
//! Several agents (Claude Code, Codex) take their prompt on stdin in `--print` /
//! non-interactive mode. Unix expresses that as an `sh -c '… < $prompt_file'`
//! wrapper, so the redirect lives in the command's ARGV. Windows cannot use that
//! wrapper — MSYS bash re-parses the command line when re-executing a native
//! Windows exe and mangles argv containing embedded double quotes (see the long
//! rationale on `codex::wrap_command_with_prompt_stdin`) — so it installs the
//! redirect as a `Stdio::from(File)` on the [`Command`] itself.
//!
//! That difference matters because a `std::process::Command` exposes getters for
//! its program, args, cwd and env, but NOT for its stdio configuration. Any
//! launcher that rebuilds the command — most importantly `ah agent start`'s
//! transparent request-capture wrapper, which constructs a fresh
//! `llm-api-proxy raw-tls-mitm-launch …` command and copies program/args/cwd/env
//! across — silently loses a `Stdio`-installed redirect while keeping an
//! argv-based one. On Windows the agent then starts with no prompt on stdin and
//! dies with e.g. `Input must be provided either through stdin or as a prompt
//! argument when using --print`.
//!
//! The fix is to record the prompt file in the command's ENVIRONMENT alongside
//! the redirect. Environment IS copied by such re-wrapping, so the outer command
//! can re-establish the same redirect with [`inherit_prompt_stdin_redirect`].
//! The proxy launches its child with `Stdio::inherit()` for stdin, so the
//! redirect reaches the agent through the wrapper.

use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tracing::warn;

use crate::traits::{AgentError, AgentResult};

/// Environment variable recording the file an agent's prompt is fed from on
/// stdin. Set by [`apply_prompt_stdin_redirect`]; consumed by
/// [`inherit_prompt_stdin_redirect`].
///
/// It is deliberately also visible to the agent process: it is a path to a file
/// the launcher itself wrote under the session home, so it leaks nothing, and
/// having it in the child env makes the redirect self-describing when debugging
/// a launch.
pub const PROMPT_STDIN_FILE_ENV: &str = "AH_AGENT_PROMPT_STDIN_FILE";

/// Redirect `command`'s stdin to `prompt_file` AND record the path in the
/// command's environment so a launcher that re-wraps the command can reproduce
/// the redirect.
///
/// A failure to open the prompt file is logged and otherwise ignored: the agent
/// still launches (and will report its own "no prompt" error), which is strictly
/// better than aborting a session because a temp file vanished.
pub fn apply_prompt_stdin_redirect(command: &mut Command, prompt_file: &Path) {
    match std::fs::File::open(prompt_file) {
        Ok(file) => {
            command.stdin(std::process::Stdio::from(file));
            command.env(PROMPT_STDIN_FILE_ENV, prompt_file);
        }
        Err(error) => {
            warn!(
                prompt_file = %prompt_file.display(),
                error = %error,
                "Failed to open agent prompt file for stdin redirection"
            );
        }
    }
}

/// Re-establish a prompt-stdin redirect on `wrapper` from the environment the
/// inner command carries.
///
/// `envs` is the inner command's environment (`Command::get_envs()`), which the
/// caller has typically just copied onto `wrapper`. Returns `true` when a
/// redirect was applied, so callers can log or assert on it.
///
/// No-op when the variable is absent (the Unix argv-based wrapper, an
/// interactive launch, or an agent that takes its prompt as a CLI argument), so
/// this is safe to call unconditionally.
pub fn inherit_prompt_stdin_redirect<'a>(
    wrapper: &mut Command,
    envs: impl IntoIterator<Item = (&'a std::ffi::OsStr, Option<&'a std::ffi::OsStr>)>,
) -> bool {
    let Some(prompt_file) = envs.into_iter().find_map(|(key, value)| {
        (key == std::ffi::OsStr::new(PROMPT_STDIN_FILE_ENV)).then_some(value).flatten()
    }) else {
        return false;
    };

    match std::fs::File::open(prompt_file) {
        Ok(file) => {
            wrapper.stdin(std::process::Stdio::from(file));
            true
        }
        Err(error) => {
            warn!(
                prompt_file = %Path::new(prompt_file).display(),
                error = %error,
                "Failed to re-open agent prompt file while wrapping the agent command"
            );
            false
        }
    }
}

/// The `sh -c` script of the Unix stdin-prompt wrapper: `$1` is the prompt
/// file, the rest the agent's argv. It feeds the file on the agent's stdin,
/// removes it when the wrapper exits, and exits with the agent's status. It
/// marks the agent it starts with its own pid
/// ([`ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV`]): the agent, not this
/// wrapper's `sh -c`, is what the agent's commands are started by.
///
/// The agent runs in the BACKGROUND and the wrapper `wait`s on it, forwarding
/// HUP/INT/TERM to it as they arrive. Running the agent in the foreground
/// instead would defer the wrapper's signal traps until the agent had already
/// returned on its own, so a SIGTERM delivered to the wrapper — which is
/// exactly how `ah session stop` stops a non-interactive run — would never
/// reach the agent, and the session could not be stopped. `wait` returns a
/// status greater than 128 when a trapped signal interrupts it, so the wrapper
/// re-`wait`s (the agent may still be handling the forwarded signal) until the
/// agent is actually gone, then propagates the agent's real termination status.
/// The prompt file is removed on the EXIT trap, which still fires after a
/// signal-driven exit, so cleanup is unchanged.
pub const PROMPT_STDIN_WRAPPER_SCRIPT: &str = concat!(
    r#"prompt_file=$1; shift; agent_pid=; "#,
    r#"forward() { if [ -n "$agent_pid" ]; then kill -"$1" "$agent_pid" 2>/dev/null; fi; }; "#,
    r#"trap 'rm -f -- "$prompt_file"' EXIT; "#,
    r#"trap 'forward HUP' HUP; trap 'forward INT' INT; trap 'forward TERM' TERM; "#,
    r#"AH_AGENT_LAUNCHED_BY=$$ "$@" < "$prompt_file" & agent_pid=$!; "#,
    r#"while :; do wait "$agent_pid"; status=$?; "#,
    r#"if [ "$status" -gt 128 ] && kill -0 "$agent_pid" 2>/dev/null; then continue; fi; "#,
    r#"break; done; exit "$status""#
);

/// Mark `command` — which this process is about to start as the agent or as
/// the agent's launch wrapper — with this process's pid
/// ([`ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV`]), so the live
/// Anti-Halting Monitor never takes it for a command the agent runs.
pub fn mark_agent_launch(command: &mut std::process::Command) {
    command.env(
        ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV,
        std::process::id().to_string(),
    );
}

/// Run `original` (the agent) under the Unix stdin-prompt wrapper:
/// `sh -c PROMPT_STDIN_WRAPPER_SCRIPT <wrapper_name> <prompt_file> <program> <args…>`,
/// with `original`'s working directory and environment, marked as the
/// agent's launch wrapper ([`mark_agent_launch`]). `wrapper_name` (`$0`)
/// names the wrapper in process listings.
#[cfg(not(windows))]
pub fn wrap_command_with_prompt_stdin_shell(
    original: Command,
    prompt_file: &Path,
    wrapper_name: &str,
) -> Command {
    let program = original.as_std().get_program().to_os_string();
    let args: Vec<std::ffi::OsString> =
        original.as_std().get_args().map(|arg| arg.to_os_string()).collect();
    let current_dir = original.as_std().get_current_dir().map(Path::to_path_buf);
    let envs: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> = original
        .as_std()
        .get_envs()
        .map(|(key, value)| (key.to_os_string(), value.map(|value| value.to_os_string())))
        .collect();

    let mut wrapped = Command::new("sh");
    if let Some(current_dir) = current_dir {
        wrapped.current_dir(current_dir);
    }
    for (key, value) in envs {
        if let Some(value) = value {
            wrapped.env(key, value);
        } else {
            wrapped.env_remove(key);
        }
    }
    mark_agent_launch(wrapped.as_std_mut());
    wrapped
        .arg("-c")
        .arg(PROMPT_STDIN_WRAPPER_SCRIPT)
        .arg(wrapper_name)
        .arg(prompt_file)
        .arg(program)
        .args(args);
    wrapped
}

/// The directory, below the agent's own directory in the launch home
/// (`.claude`, `.gemini`, `.codex`), that holds the prompt files a launch
/// feeds the agent on its standard input.
pub(crate) const PROMPT_FILE_DIR: &str = "agent-harbor-prompts";

/// Write `prompt` to a new owner-only file
/// `<home>/<agent_dir>/agent-harbor-prompts/<uuid>.prompt`, created
/// exclusively, for the launch to feed the agent on its standard input, and
/// return its path. `agent` names the agent in errors.
///
/// `managed_home` is [`crate::traits::AgentLaunchConfig::uses_isolated_home`].
/// An Agent Harbor-managed home is shared by the agent's sessions and written
/// by the agent, while the launcher runs outside the agent's sandbox with the
/// operator's rights, so there the file is created through
/// [`crate::managed_home_files::write_if_absent`]: a symbolic link on the way,
/// such as one an earlier session left at `<agent_dir>/agent-harbor-prompts`,
/// refuses the launch instead of carrying the prompt into the directory it
/// names. In the caller's own home the directory is created as before.
pub(crate) async fn write_prompt_file(
    home: &Path,
    agent_dir: &str,
    agent: &str,
    prompt: &str,
    managed_home: bool,
) -> AgentResult<PathBuf> {
    let relative = Path::new(agent_dir)
        .join(PROMPT_FILE_DIR)
        .join(format!("{}.prompt", uuid::Uuid::new_v4()));
    let prompt_file = home.join(&relative);

    if managed_home {
        let created =
            crate::managed_home_files::write_if_absent(home, &relative, prompt.as_bytes())
                .map_err(|e| {
                    AgentError::ConfigCreationFailed(format!(
                        "Failed to create {agent} prompt file: {e}"
                    ))
                })?;
        if !created {
            return Err(AgentError::ConfigCreationFailed(format!(
                "Failed to create {agent} prompt file {prompt_file:?}: it already exists"
            )));
        }
        return Ok(prompt_file);
    }

    let prompt_dir = home.join(agent_dir).join(PROMPT_FILE_DIR);
    tokio::fs::create_dir_all(&prompt_dir).await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to create {agent} prompt directory {prompt_dir:?}: {e}"
        ))
    })?;

    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(&prompt_file).await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to create {agent} prompt file {prompt_file:?}: {e}"
        ))
    })?;
    file.write_all(prompt.as_bytes()).await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to write {agent} prompt file {prompt_file:?}: {e}"
        ))
    })?;
    file.flush().await.map_err(|e| {
        AgentError::ConfigCreationFailed(format!(
            "Failed to flush {agent} prompt file {prompt_file:?}: {e}"
        ))
    })?;

    Ok(prompt_file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wrapper feeds the prompt file on the agent's stdin, removes it,
    /// exits with the agent's status — and marks the agent with its own pid
    /// while the wrapper itself carries the launcher's: each names its
    /// parent.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_prompt_wrapper_runs_the_agent_marked_as_launched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let prompt_file = dir.path().join("task.prompt");
        std::fs::write(&prompt_file, b"say hello\n").expect("write prompt");
        let report = dir.path().join("report");
        let mut agent = Command::new("sh");
        agent.arg("-c").arg(format!(
            "{{ cat; echo \"marker=$AH_AGENT_LAUNCHED_BY parent=$PPID\"; }} > '{}'; exit 7",
            report.display()
        ));
        let mut wrapped =
            wrap_command_with_prompt_stdin_shell(agent, &prompt_file, "ah-test-stdin-prompt");
        let wrapper_marker = wrapped
            .as_std()
            .get_envs()
            .find(|(key, _)| {
                *key == std::ffi::OsStr::new(ah_command_trace_proto::AGENT_LAUNCHED_BY_ENV)
            })
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned());
        assert_eq!(
            wrapper_marker,
            Some(std::process::id().to_string()),
            "the wrapper names its launcher"
        );
        let status = wrapped.status().await.expect("run the wrapper");
        assert_eq!(status.code(), Some(7), "the agent's status");
        assert!(!prompt_file.exists(), "the prompt file is removed");
        let report = std::fs::read_to_string(&report).expect("report");
        assert!(report.starts_with("say hello"), "{report}");
        let line = report.lines().last().unwrap_or_default();
        let marker = line
            .split_whitespace()
            .find_map(|word| word.strip_prefix("marker="))
            .unwrap_or_default();
        let parent = line
            .split_whitespace()
            .find_map(|word| word.strip_prefix("parent="))
            .unwrap_or_default();
        assert!(
            !marker.is_empty() && marker == parent,
            "the agent names its parent, the wrapper: {line}"
        );
    }

    /// Regression: `ah session stop` stops a non-interactive run by sending
    /// SIGTERM to the launched wrapper process. The wrapper must forward that
    /// signal to the agent it backgrounded and then exit with the agent's own
    /// status. An earlier version ran the agent in the foreground, so the
    /// wrapper's signal trap did not fire until the agent had already returned
    /// on its own — the SIGTERM never reached the agent and the session could
    /// not be stopped.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_sigterm_to_the_wrapper_reaches_the_backgrounded_agent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let prompt_file = dir.path().join("task.prompt");
        std::fs::write(&prompt_file, b"say hello\n").expect("write prompt");
        let ready = dir.path().join("ready");
        let report = dir.path().join("report");

        // The agent installs its own TERM handler, signals that it is ready,
        // then blocks on `wait` (a builtin, so the trap interrupts it at once).
        // On TERM it records that it was signalled and exits with a distinctive
        // status, which the wrapper must propagate verbatim.
        // The paths travel as environment variables (the wrapper copies the
        // agent command's env), so the trap body can reference them without any
        // nested-quoting hazard: a single-quoted trap string is evaluated when
        // the signal fires, at which point "$AH_TEST_REPORT" expands.
        // The agent blocks on `wait` over a background `sleep`; its TERM trap
        // reaps that `sleep` before exiting so the test leaves no lingering
        // child (exiting a shell does not reap its background jobs).
        let mut agent = Command::new("sh");
        agent.env("AH_TEST_REPORT", &report).env("AH_TEST_READY", &ready).arg("-c").arg(
            r#"trap 'kill "$sp" 2>/dev/null; printf term > "$AH_TEST_REPORT"; exit 42' TERM; "#
                .to_string()
                + r#"printf ready > "$AH_TEST_READY"; sleep 30 & sp=$!; wait"#,
        );
        let mut wrapped =
            wrap_command_with_prompt_stdin_shell(agent, &prompt_file, "ah-test-stdin-term");
        let mut child = wrapped.spawn().expect("spawn the wrapper");
        let wrapper_pid = child.id().expect("the wrapper has a pid");

        // Wait for the agent to be running before stopping it.
        let waited = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !ready.exists() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            waited.is_ok(),
            "the agent never signalled that it was ready"
        );

        // Stop the run exactly as `ah session stop` does: SIGTERM the wrapper.
        let killed = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(wrapper_pid.to_string())
            .status()
            .expect("send SIGTERM to the wrapper");
        assert!(killed.success(), "kill -TERM failed");

        let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
            .await
            .expect("the wrapper did not exit after SIGTERM — signal was swallowed")
            .expect("wait on the wrapper");

        assert_eq!(
            status.code(),
            Some(42),
            "the wrapper must exit with the agent's own TERM-handler status"
        );
        let report = std::fs::read_to_string(&report).expect("the agent recorded the signal");
        assert_eq!(
            report, "term",
            "the agent must have received the forwarded TERM"
        );
        assert!(!prompt_file.exists(), "the prompt file is removed on exit");
    }

    /// The redirect must be recoverable from the command's environment, because
    /// that is the only part of a `Command`'s stdio-relevant state a re-wrapping
    /// launcher can actually read back.
    #[test]
    #[serial_test::parallel(env)]
    fn redirect_is_recorded_in_the_command_environment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let prompt_file = dir.path().join("task.prompt");
        std::fs::write(&prompt_file, b"say hello").expect("write prompt");

        let mut inner = Command::new("agent");
        apply_prompt_stdin_redirect(&mut inner, &prompt_file);

        let recorded = inner
            .as_std()
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new(PROMPT_STDIN_FILE_ENV))
            .and_then(|(_, value)| value)
            .expect("prompt stdin file must be recorded in the child environment");
        assert_eq!(Path::new(recorded), prompt_file);
    }

    /// Regression: `ah agent start`'s transparent request-capture wrapper builds
    /// a NEW command and copies only program/args/cwd/env. Without this hand-off
    /// the prompt redirect is dropped and the agent starts with empty stdin.
    #[test]
    #[serial_test::parallel(env)]
    fn wrapper_recovers_the_redirect_from_the_copied_environment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let prompt_file = dir.path().join("task.prompt");
        std::fs::write(&prompt_file, b"say hello").expect("write prompt");

        let mut inner = Command::new("agent");
        apply_prompt_stdin_redirect(&mut inner, &prompt_file);

        let envs: Vec<_> = inner
            .as_std()
            .get_envs()
            .map(|(key, value)| (key.to_os_string(), value.map(|v| v.to_os_string())))
            .collect();

        let mut wrapper = Command::new("llm-api-proxy");
        let applied = inherit_prompt_stdin_redirect(
            &mut wrapper,
            envs.iter().map(|(key, value)| (key.as_os_str(), value.as_deref())),
        );
        assert!(applied, "wrapper must recover the prompt-stdin redirect");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wrapper_is_a_noop_without_the_marker() {
        let mut wrapper = Command::new("llm-api-proxy");
        let applied = inherit_prompt_stdin_redirect(&mut wrapper, std::iter::empty());
        assert!(!applied, "no marker means no redirect to reproduce");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn missing_prompt_file_does_not_record_a_dangling_redirect() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("absent.prompt");

        let mut inner = Command::new("agent");
        apply_prompt_stdin_redirect(&mut inner, &missing);

        assert!(
            inner
                .as_std()
                .get_envs()
                .all(|(key, _)| key != std::ffi::OsStr::new(PROMPT_STDIN_FILE_ENV)),
            "a redirect that could not be installed must not be advertised"
        );
    }
}
