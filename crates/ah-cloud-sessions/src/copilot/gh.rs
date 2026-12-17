// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `gh` transport of the Copilot service (`specs/Cloud-Environments.md`
//! § The Copilot cloud agent route).
//!
//! Every call the service makes goes through one [`GhRunner`]: the real
//! [`GhCli`] runs the `gh` binary; tests substitute a scripted runner, or a
//! mock `gh` on `PATH` behind [`GhCli`] itself. A call's standard input is
//! the only way a secret value or a prompt reaches `gh`, never its argument
//! list or its environment, so neither shows in a process listing.
//!
//! Failures are classified by [`classify`] from `gh`'s error output, which
//! names the HTTP status (`HTTP 403`, `HTTP 404`, …) for an API refusal
//! (<https://cli.github.com/manual/gh_help_exit-codes>). Every message
//! built from that output passes [`sanitize`], which replaces the values a
//! call carried and blanks credential-shaped text.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use ah_process_output::ReliableWaitWithOutput as _;

use crate::cloud_service::ServiceError;
use crate::service::ServiceId;

/// What one `gh` call answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GhOutput {
    /// The exit code; `None` when `gh` was killed by a signal.
    pub code: Option<i32>,
    /// Its standard output.
    pub stdout: String,
    /// Its standard error.
    pub stderr: String,
}

impl GhOutput {
    /// Whether `gh` exited 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Runs `gh` (the real binary, or a test's stand-in).
#[async_trait::async_trait]
pub trait GhRunner: Send + Sync {
    /// Run `gh <args>` with `stdin` (empty when `None`) and collect what it
    /// answered. An `Err` is a `gh` that could not be started or read; a `gh`
    /// that ran and failed is an `Ok` with a non-zero code.
    async fn run(&self, args: &[String], stdin: Option<Vec<u8>>) -> std::io::Result<GhOutput>;
}

/// The `gh` binary.
#[derive(Clone, Debug)]
pub struct GhCli {
    program: PathBuf,
}

impl Default for GhCli {
    fn default() -> Self {
        Self::new("gh")
    }
}

impl GhCli {
    /// `gh` at `program` (a bare name is looked up on `PATH`).
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    fn run_blocking(
        program: &PathBuf,
        args: &[String],
        stdin: Option<Vec<u8>>,
    ) -> std::io::Result<GhOutput> {
        let mut command = Command::new(program);
        command
            .args(args)
            // Non-interactive and plain: no prompt waits for a terminal
            // (`gh help environment`), no colour codes in what is parsed,
            // no update notice on stderr.
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_SPINNER_DISABLED", "1")
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = ah_process_output::spawn(&mut command)?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // The input is written on its own thread so a `gh` that writes
            // a lot before it reads cannot deadlock against this one. A
            // `gh` that exits without reading closes the pipe; its exit
            // status says whether that was a failure.
            std::thread::spawn(move || {
                let _ = pipe.write_all(&input);
            });
        }
        let output = child.reliable_wait_with_output()?;
        Ok(GhOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

#[async_trait::async_trait]
impl GhRunner for GhCli {
    async fn run(&self, args: &[String], stdin: Option<Vec<u8>>) -> std::io::Result<GhOutput> {
        let program = self.program.clone();
        let args = args.to_vec();
        tokio::task::spawn_blocking(move || Self::run_blocking(&program, &args, stdin))
            .await
            .map_err(|e| std::io::Error::other(format!("the gh call did not finish: {e}")))?
    }
}

/// What a failed call was doing, which decides the code a 403 gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GhOperation {
    /// Writing the environment (secrets, the variable, the workflow).
    Apply,
    /// `gh agent-task create`.
    Launch,
    /// Reading a task, its pull request or its repository.
    Read,
    /// Commenting on the task's pull request.
    Send,
}

/// The stable code of a 403 on launch: the Copilot coding agent is off for
/// the account or the repository.
pub const AGENT_DISABLED: &str = "copilot_agent_disabled";

/// How many lines of `gh`'s error output a message keeps.
const TAIL_LINES: usize = 4;

/// How many characters of `gh`'s error output a message keeps.
const TAIL_CHARS: usize = 400;

/// `text` with each of `values` replaced by `[secret]` and credential-shaped
/// text blanked (`ah_domain_types::secret_patterns`).
pub fn sanitize(text: &str, values: &[&str]) -> String {
    let mut out = text.to_string();
    for value in values.iter().filter(|v| !v.is_empty()) {
        out = out.replace(value, "[secret]");
    }
    let out = ah_domain_types::secret_patterns::blank_secrets(&out).into_owned();
    blank_github_tokens(&out)
}

/// `text` with every GitHub token (`ghp_…`, `github_pat_…`, the prefixes
/// the shared detectors do not know) replaced by `[secret]`.
fn blank_github_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let token = crate::declaration::GITHUB_TOKEN_PREFIXES
            .iter()
            .any(|p| word.starts_with(p) && word.len() >= p.len() + 20);
        out.push_str(if token { "[secret]" } else { word });
        word.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// The last lines of `stderr` (else `stdout`), on one line, sanitized.
fn tail(output: &GhOutput, values: &[&str]) -> String {
    let source = if output.stderr.trim().is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let lines: Vec<&str> = source.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(TAIL_LINES);
    let joined = lines[start..].join(" | ");
    let mut text = sanitize(&joined, values);
    if text.chars().count() > TAIL_CHARS {
        text = text.chars().take(TAIL_CHARS).collect::<String>() + "…";
    }
    text
}

/// Whether `text` names HTTP status `status` the way `gh` reports it
/// (`HTTP 403`, `(HTTP 403)`, `403 Forbidden`).
fn names_status(text: &str, status: u16) -> bool {
    let lower = text.to_ascii_lowercase();
    let reason = match status {
        401 => "unauthorized",
        403 => "forbidden",
        404 => "not found",
        _ => "",
    };
    lower.contains(&format!("http {status}"))
        || lower.contains(&format!("{status} {reason}"))
        || lower.contains(&format!("status {status}"))
}

/// The [`ServiceError`] of a failed `gh` call. `what` says what was being
/// done (`gh agent-task create in o/r`); `values` are the values the call
/// carried (a secret), replaced in the message.
pub fn classify(
    operation: GhOperation,
    what: &str,
    output: &GhOutput,
    values: &[&str],
) -> ServiceError {
    let both = format!("{}\n{}", output.stderr, output.stdout);
    let lower = both.to_ascii_lowercase();
    let detail = tail(output, values);
    let (code, message) = if names_status(&both, 401)
        || lower.contains("gh auth login")
        || lower.contains("not logged in")
    {
        (
            "login_missing",
            format!(
                "{what}: gh is not signed in to GitHub, or its login expired; run `gh auth login` \
                 ({detail})"
            ),
        )
    } else if names_status(&both, 403) || lower.contains("resource not accessible") {
        match operation {
            GhOperation::Launch => (
                AGENT_DISABLED,
                format!(
                    "{what}: GitHub refused to start the Copilot cloud agent (HTTP 403). The \
                     Copilot coding agent is not enabled for this account or repository: enable \
                     it in https://github.com/settings/copilot/features for a personal plan, or \
                     in the organization's Copilot policies (Copilot coding agent) and its \
                     repository access for an organization plan, then launch again ({detail})"
                ),
            ),
            GhOperation::Apply => (
                "forbidden",
                format!(
                    "{what}: GitHub refused the write (HTTP 403); the gh login needs the `repo` \
                     and `workflow` scopes and write access to the repository (`gh auth refresh \
                     -s repo,workflow`) ({detail})"
                ),
            ),
            GhOperation::Read | GhOperation::Send => (
                "forbidden",
                format!("{what}: GitHub refused it (HTTP 403) ({detail})"),
            ),
        }
    } else if names_status(&both, 404) || lower.contains("could not resolve to a repository") {
        ("not_found", format!("{what}: not found ({detail})"))
    } else {
        let status = output
            .code
            .map_or_else(|| "killed by a signal".to_string(), |c| format!("exit {c}"));
        (
            "gh_failed",
            format!("{what}: gh failed, {status} ({detail})"),
        )
    };
    ServiceError::Service {
        service: ServiceId::Copilot,
        code: code.to_string(),
        message,
    }
}

/// The [`ServiceError`] of a `gh` that could not be run at all.
pub fn not_started(what: &str, error: &std::io::Error) -> ServiceError {
    let message = if error.kind() == std::io::ErrorKind::NotFound {
        format!("{what}: the GitHub CLI `gh` is not installed or not on PATH (gh 2.80 or newer)")
    } else {
        format!("{what}: cannot run gh: {error}")
    };
    ServiceError::Service {
        service: ServiceId::Copilot,
        code: "gh_unavailable".to_string(),
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(stderr: &str) -> GhOutput {
        GhOutput {
            code: Some(1),
            stdout: String::new(),
            stderr: stderr.to_string(),
        }
    }

    fn code(e: &ServiceError) -> &str {
        e.code()
    }

    #[test]
    fn a_403_on_launch_is_the_disabled_agent_with_where_to_enable_it() {
        let e = classify(
            GhOperation::Launch,
            "gh agent-task create in o/r",
            &failed("failed to create job: HTTP 403: Forbidden"),
            &[],
        );
        assert_eq!(code(&e), AGENT_DISABLED);
        let text = e.to_string();
        assert!(text.contains("github.com/settings/copilot"), "{text}");
        assert!(text.contains("organization"), "{text}");
        assert!(text.contains("HTTP 403"), "{text}");
    }

    #[test]
    fn a_403_on_apply_names_the_scopes() {
        let e = classify(
            GhOperation::Apply,
            "w",
            &failed("gh: Resource not accessible by integration (HTTP 403)"),
            &[],
        );
        assert_eq!(code(&e), "forbidden");
        assert!(e.to_string().contains("workflow"), "{e}");
    }

    #[test]
    fn login_not_found_and_other_failures_are_told_apart() {
        let login = classify(
            GhOperation::Read,
            "w",
            &failed("To get started with GitHub CLI, please run:  gh auth login"),
            &[],
        );
        assert_eq!(code(&login), "login_missing");
        assert_eq!(
            code(&classify(
                GhOperation::Read,
                "w",
                &failed("HTTP 401: Bad credentials"),
                &[]
            )),
            "login_missing"
        );
        assert_eq!(
            code(&classify(
                GhOperation::Read,
                "w",
                &failed("gh: Not Found (HTTP 404)"),
                &[]
            )),
            "not_found"
        );
        let other = classify(GhOperation::Read, "w", &failed("boom"), &[]);
        assert_eq!(code(&other), "gh_failed");
        assert!(other.to_string().contains("exit 1"), "{other}");
        assert!(other.to_string().contains("boom"), "{other}");
    }

    #[test]
    fn messages_never_carry_the_values_or_a_credential() {
        let value = "correct-horse-battery-staple-9f2c";
        let token = "ghp_0123456789abcdefghijABCDEFGHIJ012345";
        let e = classify(
            GhOperation::Apply,
            "w",
            &failed(&format!("echo {value}\nleaked {token}\nfailed")),
            &[value],
        );
        let text = e.to_string();
        assert!(!text.contains(value), "{text}");
        assert!(!text.contains(token), "{text}");
        assert!(text.contains("[secret]"), "{text}");
    }

    #[test]
    fn a_missing_gh_says_how_to_get_it() {
        let e = not_started("w", &std::io::Error::from(std::io::ErrorKind::NotFound));
        assert_eq!(e.code(), "gh_unavailable");
        assert!(e.to_string().contains("not installed"), "{e}");
    }
}
