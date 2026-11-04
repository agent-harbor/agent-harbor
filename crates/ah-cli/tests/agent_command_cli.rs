// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI parsing/dispatch tests for the `ah agent command` namespace
//! (Session-Leadership-Migration M0).
//!
//! Verifies that `ah agent command switch-os` is registered in the command
//! tree, is dispatchable, and resolves the active session context from the
//! environment (`AH_SESSION_ID`). No daemon required.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use ah_cli::agent::command::{
    AhrFlusher, CommandCommands, SessionContext, SwitchOsArgs, SwitchOsHandoff,
};
use ah_cli::{AgentCommands, Commands};
use ah_domain_types::OperatingSystem;
use ah_rest_api_contract::{SwitchOsRequest, SwitchOsResponse};
use anyhow::Result;
use async_trait::async_trait;
use std::sync::Mutex;

/// The `ah agent command switch-os` command is registered in the CLI command
/// tree and parses its OS argument and `--executor` option.
#[test]
#[serial_test::parallel(env)]
fn test_agent_command_namespace_registered() {
    let args = vec![
        "ah",
        "agent",
        "command",
        "switch-os",
        "windows",
        "--executor",
        "win-builder-3",
    ];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).expect("switch-os must be dispatchable");
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Command { subcommand: CommandCommands::SwitchOs(ref a) }
                    if a.os == OperatingSystem::Windows
                        && a.executor.as_deref() == Some("win-builder-3")
            )
    ));
}

/// `switch-os` without `--executor` parses (server selects the target).
#[test]
#[serial_test::parallel(env)]
fn test_agent_command_switch_os_without_executor() {
    let args = vec!["ah", "agent", "command", "switch-os", "linux"];
    let cli = ah_cli::try_parse_on_ah_main_stack(args).expect("switch-os without executor parses");
    assert!(matches!(
        cli.command,
        Some(Commands::Agent { subcommand })
            if matches!(
                subcommand.as_ref(),
                AgentCommands::Command { subcommand: CommandCommands::SwitchOs(ref a) }
                    if a.os == OperatingSystem::Linux && a.executor.is_none()
            )
    ));
}

/// An invalid OS is rejected by the value-enum parser.
#[test]
#[serial_test::parallel(env)]
fn test_agent_command_switch_os_rejects_unknown_os() {
    let args = vec!["ah", "agent", "command", "switch-os", "plan9"];
    assert!(ah_cli::try_parse_on_ah_main_stack(args).is_err());
}

/// A flush double that records what it was asked to flush.
struct SeenFlusher {
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl AhrFlusher for SeenFlusher {
    async fn flush_and_block_until_acked(&self, session_id: &str) -> Result<u64> {
        self.seen.lock().unwrap().push(session_id.to_string());
        Ok(9)
    }
}

/// A handoff double that records the requests it is handed.
#[derive(Default)]
struct SeenHandoff {
    seen: Mutex<Vec<SwitchOsRequest>>,
}

#[async_trait]
impl SwitchOsHandoff for SeenHandoff {
    async fn request_handoff(
        &self,
        ctx: &SessionContext,
        request: &SwitchOsRequest,
    ) -> Result<SwitchOsResponse> {
        self.seen.lock().unwrap().push(request.clone());
        Ok(SwitchOsResponse {
            session_id: ctx.session_id.clone(),
            source_executor: request.source_executor.clone(),
            target_os: request.target_os,
            target_executor: request
                .executor
                .clone()
                .unwrap_or_else(|| "server-selected".to_string()),
            flushed_seq: request.flushed_seq,
            target_lease_id: "lease-9".to_string(),
            retired_source_lease_id: None,
            preferred_host: None,
            published_blobs: 0,
            materialization: None,
            continued: true,
            target_account: None,
        })
    }
}

/// `switch-os` resolves the active session context, drives the synchronous flush
/// against the resolved session, and then requests the handoff carrying the
/// acknowledged high-water-mark.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_switch_os_resolves_active_session_context() {
    let ctx = SessionContext {
        session_id: "active-session-7".to_string(),
        executor_id: Some("src-exec".to_string()),
        remote_server: Some("http://upstream.example".to_string()),
    };
    let args = SwitchOsArgs {
        os: OperatingSystem::Macos,
        executor: Some("mac-mini-2".to_string()),
        allow_account_switch: false,
    };
    let flusher = SeenFlusher {
        seen: Mutex::new(Vec::new()),
    };
    let handoff = SeenHandoff::default();
    let outcome = args
        .run_with_flusher(&ctx, &flusher, &handoff)
        .await
        .expect("switch-os flush + handoff completes");
    assert_eq!(
        flusher.seen.lock().unwrap().as_slice(),
        &["active-session-7"]
    );
    assert_eq!(outcome.session_id, "active-session-7");
    assert_eq!(outcome.target_os, OperatingSystem::Macos);
    assert_eq!(outcome.target_executor.as_deref(), Some("mac-mini-2"));
    assert_eq!(outcome.flushed_seq, 9);

    // The handoff was requested against the resolved session, pinned to the
    // requested executor, and carries the acked high-water-mark.
    let seen = handoff.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "exactly one handoff request");
    assert_eq!(seen[0].executor.as_deref(), Some("mac-mini-2"));
    assert_eq!(seen[0].source_executor.as_deref(), Some("src-exec"));
    assert_eq!(seen[0].flushed_seq, 9);
    assert_eq!(outcome.handoff.target_executor, "mac-mini-2");
}

/// Session-context resolution reads `AH_SESSION_ID` from the environment and
/// fails clearly when it is absent (the command is agent-invoked, in-session).
#[test]
#[serial_test::serial(env)]
fn test_session_context_requires_session_id() {
    let _env = env_snapshot::EnvSnapshot::take();
    // Serialize env mutation within this test; other tests here don't touch
    // AH_SESSION_ID so a local save/restore is sufficient.
    let saved = std::env::var("AH_SESSION_ID").ok();
    let saved_exec = std::env::var("AH_EXECUTOR_ID").ok();

    std::env::remove_var("AH_SESSION_ID");
    std::env::remove_var("AH_EXECUTOR_ID");
    assert!(
        SessionContext::from_env().is_err(),
        "resolution must fail when AH_SESSION_ID is unset"
    );

    std::env::set_var("AH_SESSION_ID", "sess-env-1");
    std::env::set_var("AH_EXECUTOR_ID", "exec-env-1");
    let ctx = SessionContext::from_env().expect("resolves when AH_SESSION_ID is set");
    assert_eq!(ctx.session_id, "sess-env-1");
    assert_eq!(ctx.executor_id.as_deref(), Some("exec-env-1"));

    // Restore prior environment.
    match saved {
        Some(v) => std::env::set_var("AH_SESSION_ID", v),
        None => std::env::remove_var("AH_SESSION_ID"),
    }
    match saved_exec {
        Some(v) => std::env::set_var("AH_EXECUTOR_ID", v),
        None => std::env::remove_var("AH_EXECUTOR_ID"),
    }
}

/// Legacy `ah agent sandbox` is rejected; canonical `ah sandbox` parses.
#[test]
#[serial_test::parallel(env)]
fn test_agent_sandbox_rejected_canonical_ah_sandbox_accepted() {
    let legacy_args = vec!["ah", "agent", "sandbox", "--", "echo", "hi"];
    let legacy_parse = ah_cli::try_parse_on_ah_main_stack(legacy_args);
    assert!(
        legacy_parse.is_err(),
        "`ah agent sandbox` must be rejected as an unrecognized subcommand"
    );

    let canonical_args = vec!["ah", "sandbox", "--", "echo", "hi"];
    let canonical_parse = ah_cli::try_parse_on_ah_main_stack(canonical_args);
    assert!(
        canonical_parse.is_ok(),
        "canonical `ah sandbox` must parse cleanly"
    );
    let cli = canonical_parse.unwrap();
    assert!(matches!(cli.command, Some(Commands::Sandbox(_))));
}
