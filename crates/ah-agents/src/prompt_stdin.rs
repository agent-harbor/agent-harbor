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

use std::path::Path;
use tokio::process::Command;
use tracing::warn;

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

#[cfg(test)]
mod tests {
    use super::*;

    /// The redirect must be recoverable from the command's environment, because
    /// that is the only part of a `Command`'s stdio-relevant state a re-wrapping
    /// launcher can actually read back.
    #[test]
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
    fn wrapper_is_a_noop_without_the_marker() {
        let mut wrapper = Command::new("llm-api-proxy");
        let applied = inherit_prompt_stdin_redirect(&mut wrapper, std::iter::empty());
        assert!(!applied, "no marker means no redirect to reproduce");
    }

    #[test]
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
