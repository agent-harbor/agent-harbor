// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Detached launch for `ah review`**: inside an agent session the command
//! spawns the run and returns its coordinates instead of holding the foreground
//! for an hour.
//!
//! ## What this closes
//!
//! `specs/Auto-Daemonization.md` § "Choosing foreground or detached" already
//! specifies the shape and the flags; its § "Implementation gap" item 3 names
//! exactly what was missing and calls `ah review` out by name:
//!
//! > `ah review`'s no-multiplexer mode runs reviewers as direct children and
//! > waits for them — which keeps the quiet output and the honest exit signal,
//! > but not the immediate return.
//!
//! `IN_AGENT_SHELL` suppressed the multiplexer ([`review_uses_multiplexer`])
//! and nothing else, so a supervising agent that ran `ah review` blocked for
//! the whole run. Six real campaign sessions were only usable by wrapping the
//! command in `nohup`; this is that workaround, made part of the product.
//!
//! [`review_uses_multiplexer`]: crate::review::review_uses_multiplexer
//!
//! ## The flag, and why this spelling
//!
//! `--detach` / `--no-detach`, with `AH_DETACH_AGENTS` and
//! `agents.detach = auto | always | never`. Not invented here: that is the
//! table at `specs/Auto-Daemonization.md` § "Choosing foreground or detached",
//! and reusing it is the same argument `--loop` made — one axis, one
//! vocabulary — rather than giving `ah review` a private spelling that the
//! other launching commands would then have to differ from.
//!
//! Two bare booleans rather than one `Option<bool>` valued flag
//! (`--detach true|false`, the shape `--allow-network` uses in the same argument
//! struct), because the spec writes the pair and because a pair reads better in
//! the place this flag is actually typed: a supervising agent writes
//! `--no-detach` when it wants to block. They are `conflicts_with` each other,
//! and neither carries a clap `default_value` — per `specs/Configuration.md`
//! ("CLI options that participate in this precedence chain must not rely on
//! Clap `default_value`"), a clap-supplied default is indistinguishable from an
//! explicit override and would stomp on the file layers.
//!
//! ## `auto` is `IN_AGENT_SHELL` only, and not "stdout is not a terminal"
//!
//! `specs/Auto-Daemonization.md` defines `auto` with three clauses, the second
//! being "stdout is not a terminal". This command deliberately implements only
//! the first, and says so rather than quietly diverging.
//!
//! `ah review`'s exit code **is** the review verdict — a non-zero exit means a
//! reviewer found a blocking issue, a branch failed to collect, or the
//! coordinator merge conflicted — and every scripted caller, CI job and
//! `just` recipe that pipes it relies on that. Detaching on a pipe would turn
//! that exit code into "the run was started", silently, for callers who never
//! asked. `IN_AGENT_SHELL` is the one signal that means the caller is an
//! Agent-Harbor-spawned agent, which is precisely the caller that *has* the
//! notification channel and `ah session report` to read the verdict from later.
//! A person, a pipe and CI all keep today's behaviour unless they opt in.
//!
//! ## Detachment by re-exec, and what owns the run afterwards
//!
//! `specs/Auto-Daemonization.md` § "Why this belongs to the daemon locally"
//! wants the local daemon to be the supervisor, and item 1 of its
//! implementation gap ("the local daemon answering session creation by
//! launching an agent") has not landed. So this detaches by re-exec: the
//! launcher fixes the run directory, hands the same argv to a `setsid` child
//! with the run directory pinned in its environment, and returns.
//!
//! **The owner/lifetime relationship is the thing most at risk here**, and it
//! is handled explicitly. `review_run_lifetime` keys on the *owner process*
//! being alive: a run whose owner marker names a live process holds all of its
//! reviewers' workspaces, and `ah review cleanup` / `cleanup-orphans` must
//! refuse to release them. Detaching moves the owner from the process the user
//! typed into to the child. So the launcher writes the owner marker **naming
//! the child**, immediately after the spawn and before it prints anything —
//! which is strictly earlier than the foreground path claims it (there, the
//! marker is written after workspaces are prepared), so the window in which a
//! sweeper could see workspaces with no live owner gets smaller rather than
//! larger. The child then rewrites the same marker with its own pid and start
//! time as it always did, and removes it when it is done with its resources.
//!
//! **A detached run must not become an orphan.** The launcher therefore does
//! not return until it has seen the child survive [`DETACHED_CHILD_GRACE`]:
//! the one failure that a detached launch turns from an error into indefinite
//! silence is a child that cannot even start, and that child has already
//! exited by then. Past that point the child owns its own terminal state and
//! reports it the way the foreground run does — the stored report, one
//! `session.finished`, branch collection, and teardown.

// A launching command intentionally prints its run's coordinates to stdout.
#![allow(clippy::disallowed_methods)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use ah_server::spawn::{DetachedOutput, spawn_detached_with_output};
use anyhow::{Context as _, Result};

pub use crate::review_session::DETACHED_CHILD_GRACE;

/// Environment layer for the detach decision
/// (`specs/Auto-Daemonization.md` § "Choosing foreground or detached").
pub const DETACH_ENV: &str = "AH_DETACH_AGENTS";

/// Configuration key for the default policy, in any scope.
pub const DETACH_CONFIG_KEY: &str = "agents.detach";

/// Set on the re-exec'd child so it runs the review in the foreground.
///
/// An environment variable rather than an appended `--no-detach`, because the
/// child is handed the caller's argv verbatim and a caller that already passed
/// `--detach` would then be passing two conflicting flags. Also hidden from the
/// CLI surface on purpose: it is not a thing a user sets, it is how a process
/// tells its own child which half of the launch it is.
pub const DETACHED_CHILD_ENV: &str = "AH_REVIEW_DETACHED_CHILD";

/// Pins the detached child to the run directory the launcher already created,
/// registered a session for, and printed the id of.
///
/// Without it the child would mint a fresh UUID run directory and the id the
/// caller was handed would name nothing — the single worst outcome available
/// here, because a detached run is only reachable by its id.
pub const DETACHED_RUN_DIR_ENV: &str = "AH_REVIEW_DETACHED_RUN_DIR";

/// Where a detached run's own stdout and stderr go, inside the run directory.
pub const DETACHED_LOG_NAME: &str = "detached-run.log";

/// The configured default policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetachPolicy {
    /// Decide from the environment: detach for an Agent-Harbor-spawned agent
    /// shell, foreground otherwise.
    #[default]
    Auto,
    /// Always detach.
    Always,
    /// Never detach.
    Never,
}

impl DetachPolicy {
    /// Parse a configuration or environment value.
    ///
    /// Accepts the three policy words from the spec's table and, for the
    /// environment layer whose documented meaning is "truthy detaches, falsy
    /// forces foreground", the ordinary booleans as well. An unrecognised value
    /// is `None`, and the caller treats that as "this layer said nothing" after
    /// complaining — refusing to run a review over a typo in a detach policy
    /// would be a worse trade than running it in the foreground.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "always" | "true" | "yes" | "1" | "y" | "on" => Some(Self::Always),
            "never" | "false" | "no" | "0" | "n" | "off" => Some(Self::Never),
            _ => None,
        }
    }
}

/// Every layer of the detach decision, so the resolution is one pure function.
#[derive(Debug, Clone, Default)]
pub struct DetachInputs {
    /// This process **is** the detached child. Wins over everything: the child
    /// must run the review, not spawn a third process.
    pub detached_child: bool,
    /// `--detach` was passed.
    pub flag_detach: bool,
    /// `--no-detach` was passed.
    pub flag_no_detach: bool,
    /// `AH_DETACH_AGENTS`.
    pub environment: Option<String>,
    /// `agents.detach`, from the merged configuration document.
    pub config: Option<String>,
    /// `IN_AGENT_SHELL` is set: Agent Harbor spawned this shell for an agent,
    /// so there is no human holding the foreground.
    pub in_agent_shell: bool,
}

/// Resolve whether this invocation detaches.
///
/// Precedence is `specs/Configuration.md`'s: CLI flags > environment > config
/// scopes > built-in default. The child marker sits above all of them because
/// it is not a preference — it is a statement about which process this is.
#[must_use]
pub fn resolve_detach(inputs: &DetachInputs) -> bool {
    if inputs.detached_child {
        return false;
    }
    if inputs.flag_no_detach {
        return false;
    }
    if inputs.flag_detach {
        return true;
    }
    let policy = inputs
        .environment
        .as_deref()
        .and_then(DetachPolicy::parse)
        .or_else(|| inputs.config.as_deref().and_then(DetachPolicy::parse))
        .unwrap_or_default();
    match policy {
        DetachPolicy::Always => true,
        DetachPolicy::Never => false,
        // See the module docs: only the `IN_AGENT_SHELL` clause of the spec's
        // `auto`, so a pipe and CI keep `ah review`'s exit-code contract.
        DetachPolicy::Auto => inputs.in_agent_shell,
    }
}

/// Read every layer out of this process and resolve the decision.
pub fn review_detach_requested(
    flag_detach: bool,
    flag_no_detach: bool,
    repo_root: Option<&Path>,
) -> bool {
    resolve_detach(&DetachInputs {
        detached_child: std::env::var_os(DETACHED_CHILD_ENV).is_some(),
        flag_detach,
        flag_no_detach,
        environment: non_empty(std::env::var(DETACH_ENV).ok()),
        config: crate::session_progress::config_string(repo_root, DETACH_CONFIG_KEY),
        in_agent_shell: std::env::var_os(crate::review::IN_AGENT_SHELL_ENV).is_some(),
    })
}

/// The run directory a detached child was pinned to, if this is one.
#[must_use]
pub fn detached_child_run_dir() -> Option<PathBuf> {
    let dir = non_empty(std::env::var(DETACHED_RUN_DIR_ENV).ok())?;
    Some(PathBuf::from(dir))
}

/// What the launcher asks for.
pub struct DetachedRunRequest<'a> {
    /// The program to re-exec. Production passes [`std::env::current_exe`];
    /// a test passes a stand-in so the spawn, the owner marker and the
    /// early-death check are exercised without an hour-long review.
    pub program: PathBuf,
    /// The arguments after the program. Production passes this process's own,
    /// verbatim, so the child runs exactly the review the caller asked for.
    pub argv: Vec<OsString>,
    /// The run directory the launcher has already created.
    pub run_dir: &'a Path,
    /// How long to wait before believing the child is alive.
    pub grace: Duration,
}

/// A detached child that is running.
#[derive(Debug, Clone)]
pub struct DetachedRunLaunch {
    /// The child's pid, which is also the run's owner.
    pub child_pid: u32,
    /// Where the child's stdout and stderr are being appended.
    pub log_path: PathBuf,
}

/// The two ways a detached launch can end.
pub enum DetachedRunOutcome {
    /// The child survived the grace period and owns the run.
    Running(DetachedRunLaunch),
    /// The child exited within the grace period, so the run never started.
    /// The launcher's caller reports this as a failed run rather than printing
    /// coordinates for something that is already over.
    DiedImmediately {
        /// Coordinates, still useful: the log is where it said why.
        launch: DetachedRunLaunch,
        /// The child's exit status.
        status: ExitStatus,
        /// The tail of the child's log, so the failure is in the error itself.
        log_tail: String,
    },
}

/// Spawn the run in a detached child and claim the run directory for it.
///
/// Returns as soon as the child is known to be alive. See the module docs for
/// why the owner marker is written here, naming the child, before anything is
/// printed.
pub async fn launch_detached_review_run(
    request: DetachedRunRequest<'_>,
) -> Result<DetachedRunOutcome> {
    let DetachedRunRequest {
        program,
        argv,
        run_dir,
        grace,
    } = request;

    std::fs::create_dir_all(run_dir)
        .with_context(|| format!("failed to create review run dir {}", run_dir.display()))?;
    let log_path = run_dir.join(DETACHED_LOG_NAME);

    let mut args = Vec::with_capacity(argv.len() + 1);
    args.push(program.clone().into_os_string());
    args.extend(argv);

    let env = vec![
        (OsString::from(DETACHED_CHILD_ENV), OsString::from("1")),
        (
            OsString::from(DETACHED_RUN_DIR_ENV),
            run_dir.as_os_str().to_os_string(),
        ),
    ];

    let mut child =
        spawn_detached_with_output(args, env, DetachedOutput::SharedFile(log_path.clone()))
            .with_context(|| {
                format!(
                    "failed to launch the detached review run via {}",
                    program.display()
                )
            })?;
    let child_pid = child.id();
    let launch = DetachedRunLaunch {
        child_pid,
        log_path: log_path.clone(),
    };

    // Claim the run directory for the child BEFORE returning, so nothing that
    // reads `review_run_lifetime` can see this run as finished while its child
    // is preparing workspaces. The child rewrites the same marker with its own
    // start time in `run_prepared_reviewers`.
    crate::review::write_review_run_owner_marker_for_process(run_dir, child_pid)?;

    tokio::time::sleep(grace).await;
    match child.try_wait() {
        Ok(Some(status)) => {
            // The run never started, so the claim must go: leaving a marker
            // that names a dead pid would read as "finished" anyway, but
            // removing it is the honest state and keeps the next `ah review
            // cleanup` from having to reason about a pid at all.
            crate::review::remove_review_run_owner_marker(run_dir);
            Ok(DetachedRunOutcome::DiedImmediately {
                launch,
                status,
                log_tail: log_tail(&log_path),
            })
        }
        Ok(None) => Ok(DetachedRunOutcome::Running(launch)),
        Err(error) => {
            // Could not tell. Treat it as alive: the child was spawned, and
            // declaring a live run dead is the failure mode that lets a sweeper
            // destroy its workspaces.
            tracing::warn!(
                component = "ah-cli",
                operation = "review_detach",
                child_pid,
                "could not check on the detached review run's child: {error:#}"
            );
            Ok(DetachedRunOutcome::Running(launch))
        }
    }
}

/// The last few lines of `path`, for an error message.
fn log_tail(path: &Path) -> String {
    const LINES: usize = 20;
    let Ok(contents) = std::fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = contents.lines().collect();
    let start = lines.len().saturating_sub(LINES);
    lines[start..].join("\n")
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> DetachInputs {
        DetachInputs::default()
    }

    #[test]
    fn a_person_at_a_terminal_keeps_the_foreground() {
        assert!(!resolve_detach(&inputs()));
    }

    #[test]
    fn a_pipe_keeps_the_foreground_so_the_exit_code_still_means_the_verdict() {
        // `specs/Auto-Daemonization.md`'s generic `auto` would detach here.
        // `ah review` does not: see the module docs.
        assert!(!resolve_detach(&inputs()));
    }

    #[test]
    fn an_agent_shell_detaches() {
        assert!(resolve_detach(&DetachInputs {
            in_agent_shell: true,
            ..inputs()
        }));
    }

    #[test]
    fn an_agent_that_wants_to_block_passes_no_detach() {
        assert!(!resolve_detach(&DetachInputs {
            in_agent_shell: true,
            flag_no_detach: true,
            ..inputs()
        }));
    }

    #[test]
    fn a_user_who_wants_detachment_passes_detach() {
        assert!(resolve_detach(&DetachInputs {
            flag_detach: true,
            ..inputs()
        }));
    }

    #[test]
    fn the_environment_overrides_the_config_and_the_flags_override_both() {
        // env `never` beats config `always`
        assert!(!resolve_detach(&DetachInputs {
            in_agent_shell: true,
            environment: Some("never".to_string()),
            config: Some("always".to_string()),
            ..inputs()
        }));
        // env `always` detaches even outside an agent shell
        assert!(resolve_detach(&DetachInputs {
            environment: Some("1".to_string()),
            ..inputs()
        }));
        // config alone is enough
        assert!(resolve_detach(&DetachInputs {
            config: Some("always".to_string()),
            ..inputs()
        }));
        // and a flag beats the environment in both directions
        assert!(resolve_detach(&DetachInputs {
            environment: Some("never".to_string()),
            flag_detach: true,
            ..inputs()
        }));
        assert!(!resolve_detach(&DetachInputs {
            environment: Some("always".to_string()),
            flag_no_detach: true,
            ..inputs()
        }));
    }

    #[test]
    fn an_unusable_policy_value_leaves_the_decision_to_the_next_layer() {
        assert!(resolve_detach(&DetachInputs {
            environment: Some("maybe".to_string()),
            config: Some("always".to_string()),
            ..inputs()
        }));
        assert_eq!(DetachPolicy::parse("maybe"), None);
    }

    #[test]
    fn the_detached_child_never_detaches_again() {
        // Every other layer says detach; the child marker still wins, because
        // otherwise the re-exec would recurse forever.
        assert!(!resolve_detach(&DetachInputs {
            detached_child: true,
            flag_detach: true,
            in_agent_shell: true,
            environment: Some("always".to_string()),
            config: Some("always".to_string()),
            flag_no_detach: false,
        }));
    }

    #[test]
    fn auto_is_the_default_policy() {
        assert_eq!(DetachPolicy::default(), DetachPolicy::Auto);
        assert_eq!(DetachPolicy::parse("auto"), Some(DetachPolicy::Auto));
    }
}
