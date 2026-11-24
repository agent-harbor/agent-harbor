// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a recording takes the agent's native session files: the ownership lease
//! and the session it resumes ([`prepare_native_session_lease`]), and the ledger
//! of the files it records ([`listing_recorded_native_sessions`]).

use anyhow::{Context as _, Result};

use crate::record::RecordArgs;

/// Take the native-session ownership lease, or run the session WITHOUT native
/// ingestion when another recorder already holds it.
///
/// The lease exists to stop MISATTRIBUTION: an agent's native session files live
/// in a per-agent home, and two recorders watching the same `(home, workspace)`
/// pair cannot tell which new transcript belongs to which of them
/// (`prepare_recorder_session_watcher`). Declining to ingest is the whole remedy
/// the lease needs — a recorder that does not watch cannot mis-attribute
/// anything — but this call site read the contention as fatal and failed the
/// agent launch outright.
///
/// That made a documented mode impossible to run. `ah implement --loop rigid`
/// fans its reviewers out CONCURRENTLY, by design ("N independent reviewers in
/// parallel"), and every sub-session of one campaign gets the same agent and the
/// same in-place workspace — so the second reviewer to start died with
/// "native session home … is already being recorded for workspace …" before it
/// ever launched, and took the campaign with it. The session that loses the race
/// now records through the PTY like any other and simply carries no native
/// session-file ingestion.
///
/// Only CONTENTION degrades. Every other failure — a root that cannot be
/// created, a home that changed while the lease was being taken — is still
/// fatal, because those are states in which the recording would be wrong rather
/// than merely thinner.
pub(crate) fn prepare_native_session_lease(
    agent_type: &ah_core::observed_events::AgentType,
    env: &[(String, String)],
    workspace: &std::path::Path,
    resumed: Option<&std::path::Path>,
    resumed_id: Option<&str>,
) -> Result<Option<ah_agents::NativeSessionWatchPlan>> {
    let prepared = match (resumed, resumed_id) {
        (None, Some(id)) => {
            ah_agents::prepare_recorder_session_watcher_resuming_id(agent_type, env, workspace, id)
        }
        _ => ah_agents::prepare_recorder_session_watcher_resuming(
            agent_type, env, workspace, resumed,
        ),
    };
    match prepared {
        Ok(plan) => Ok(Some(plan)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            tracing::warn!(
                workspace = %workspace.display(),
                error = %error,
                "another recorder holds this agent home's lease for this workspace; \
                 running without native session-file ingestion"
            );
            Ok(None)
        }
        Err(error) => Err(error).context("prepare isolated native session-file watcher"),
    }
}

/// The fork the recorded agent makes under an id its own arguments name
/// (Claude Code's `--resume S --fork-session --session-id F`), whose
/// transcript `F.jsonl` the watcher follows from the fork's own records
/// (`specs/AHR-Event-Fusion.md`, "Native Session Ownership Invariant", rule 4,
/// the fork exception): the one the launcher named
/// (`--fork-native-session`, `--fork-native-origin`), or else the one the
/// recorded command's arguments name after their first `--` (the
/// `ah claude … --` passthrough, as the server's executor builds a Manager
/// fork's `ah agent record … -- ah claude … -- --resume S --fork-session
/// --session-id F`). `None` for any other launch.
///
/// A named id that is not a hyphenated UUID names no fork: Claude Code would
/// refuse it as a `--session-id`, and it would name no transcript the agent
/// writes.
pub(crate) fn launch_fork_of(
    args: &RecordArgs,
    agent_type: &ah_core::observed_events::AgentType,
) -> Option<ah_agents::LaunchFork> {
    let canonical = |id: &str| {
        uuid::Uuid::parse_str(id)
            .ok()
            .map(|parsed| parsed.hyphenated().to_string())
            .filter(|parsed| parsed.eq_ignore_ascii_case(id))
    };
    if let Some(named) = args.fork_native_session.as_deref() {
        let Some(session_id) = canonical(named) else {
            tracing::warn!(
                fork_native_session = named,
                "--fork-native-session is not a hyphenated UUID; not following the fork by its id"
            );
            return None;
        };
        return Some(ah_agents::LaunchFork {
            session_id,
            origin_session_id: args.fork_native_origin.as_deref().and_then(canonical),
        });
    }
    let separator = args.args.iter().position(|arg| arg == "--")?;
    ah_agents::launch_fork(agent_type, &args.args[separator + 1..])
}

/// Have the watcher of `plan` list each native session file it pins in the
/// ledger `ah session import --upload` skips
/// (`$AH_HOME/recorded-native-sessions.jsonl`,
/// `specs/Fleet-Session-Archive.md` §3 "Exclusions"), under this recording's
/// session id; a transcript followed for an in-place resume is not listed
/// (`--follow-native-session-in-place`). Without a home directory, or in a
/// test run whose `AH_HOME` is not isolated
/// (`recorded_native_sessions::ledger_is_isolated_for_tests`), there is no
/// ledger, and the recording goes on without one (a later import may upload
/// the session a second time: a duplicate, never a loss).
pub(crate) fn listing_recorded_native_sessions(
    plan: ah_agents::NativeSessionWatchPlan,
    args: &RecordArgs,
) -> ah_agents::NativeSessionWatchPlan {
    match ah_agents::recorded_native_sessions::RecordedNativeSessionsLedger::for_session(
        args.session_id.clone().unwrap_or_default(),
    ) {
        Some(ledger) => plan.listing_sessions_in(
            ledger,
            args.follow_native_session_in_place || args.resume_native_session.is_some(),
        ),
        None => {
            tracing::warn!(
                "no ledger of recorded native sessions (no home directory, or a test run \
                 without an isolated AH_HOME); a later `ah session import --upload` may upload \
                 this session a second time"
            );
            plan
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;
    use ah_core::observed_events::AgentType;

    const ORIGIN: &str = "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f";
    const FORK: &str = "0e9d7c6b-5a49-4382-a170-ffeeddccbbaa";

    fn record(words: &[&str]) -> RecordArgs {
        let mut argv = vec!["record"];
        argv.extend_from_slice(words);
        RecordArgs::parse_from(argv)
    }

    /// A Manager fork's recorder, as the server's executor starts it
    /// (`ah agent record … -- ah claude --no-record … -- --resume S
    /// --fork-session --session-id F`), reads the fork from the recorded
    /// command's own arguments after their first `--`: the inner `--`
    /// survives the recorder's own parsing, and F and S come out canonical.
    #[test]
    fn a_fork_is_read_from_the_recorded_commands_passthrough() {
        let args = record(&[
            "--agent-software",
            "claude",
            "--",
            "ah",
            "claude",
            "--no-record",
            "--manager-feed",
            "{}",
            "the prompt",
            "--",
            "--resume",
            &ORIGIN.to_uppercase(),
            "--fork-session",
            "--session-id",
            FORK,
            "--strict-mcp-config",
        ]);
        assert_eq!(
            launch_fork_of(&args, &AgentType::ClaudeCode),
            Some(ah_agents::LaunchFork {
                session_id: FORK.to_string(),
                origin_session_id: Some(ORIGIN.to_string()),
            })
        );
        assert_eq!(
            launch_fork_of(&args, &AgentType::Codex),
            None,
            "only Claude Code forks under a named id"
        );

        // A fork naming no id of its own, an in-place resume, and words
        // before the passthrough name no fork.
        for words in [
            vec!["--", "--resume", ORIGIN, "--fork-session"],
            vec!["--", "--resume", ORIGIN],
            vec!["--fork-session", "--session-id", FORK, "--resume", ORIGIN],
        ] {
            let mut argv = vec!["--agent-software", "claude", "--", "ah", "claude"];
            argv.extend(words.iter().copied());
            assert_eq!(
                launch_fork_of(&record(&argv), &AgentType::ClaudeCode),
                None,
                "{argv:?}"
            );
        }
    }

    /// The fork a launcher names (`--fork-native-session`,
    /// `--fork-native-origin`) is taken as named, canonical, whatever the
    /// recorded command says; one that is not a hyphenated UUID names none.
    #[test]
    fn a_fork_the_launcher_names_is_taken_as_named() {
        let args = record(&[
            "--agent-software",
            "claude",
            "--fork-native-session",
            &FORK.to_uppercase(),
            "--fork-native-origin",
            ORIGIN,
            "claude",
        ]);
        assert_eq!(
            launch_fork_of(&args, &AgentType::ClaudeCode),
            Some(ah_agents::LaunchFork {
                session_id: FORK.to_string(),
                origin_session_id: Some(ORIGIN.to_string()),
            })
        );
        let unnamed_origin = record(&[
            "--agent-software",
            "claude",
            "--fork-native-session",
            FORK,
            "claude",
        ]);
        assert_eq!(
            launch_fork_of(&unnamed_origin, &AgentType::ClaudeCode)
                .and_then(|fork| fork.origin_session_id),
            None
        );
        let not_an_id = record(&[
            "--agent-software",
            "claude",
            "--fork-native-session",
            "not-an-id",
            "claude",
        ]);
        assert_eq!(launch_fork_of(&not_an_id, &AgentType::ClaudeCode), None);
    }
}
