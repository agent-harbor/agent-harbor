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
