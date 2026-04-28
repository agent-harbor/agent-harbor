// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_agents::native_failover::{
    ClaudeUsageLimit, CodexRateLimitTelemetry, NativeAgentAttemptResult, NativeAgentLauncher,
    NativeFailoverAccount, NativeFailoverAgent, NativeFailoverEvent,
    NativeFailoverExhaustedOrRecoverable, NativeFailoverRequest, NativeSessionState,
    ResumeFailoverDecision, classify_claude_usage_limit, claude_native_session_state,
    codex_native_session_state, decide_restart_resume, discover_claude_session_by_pid,
    discover_codex_session_from_open_files, infer_native_resume_session_id,
    latest_codex_rate_limit_telemetry, parse_codex_rate_limit_line, plan_native_restart_failover,
    run_native_restart_failover, transplant_session_state,
};
use ah_agents::traits::AgentResult;
use async_trait::async_trait;

#[test]
fn claude_usage_limit_classifier_accepts_only_quota_limits() {
    let eligible = [
        ("You've hit your session limit", ClaudeUsageLimit::Session),
        ("You've hit your weekly limit", ClaudeUsageLimit::Weekly),
        ("You've hit your Opus limit", ClaudeUsageLimit::Opus),
        (
            "You've hit your limit - resets 5:20am",
            ClaudeUsageLimit::RateLimited,
        ),
        (
            "API Error: Request rejected (429)",
            ClaudeUsageLimit::RequestRejected429,
        ),
        (
            "API Error: Server is temporarily limiting requests",
            ClaudeUsageLimit::RateLimited,
        ),
        (
            "Rate limit exceeded. Please try again later.",
            ClaudeUsageLimit::RateLimited,
        ),
        ("rate_limit_exceeded", ClaudeUsageLimit::RateLimited),
        ("Too Many Requests", ClaudeUsageLimit::RateLimited),
        (
            "Credit balance is too low",
            ClaudeUsageLimit::CreditBalanceLow,
        ),
    ];

    for (message, expected) in eligible {
        assert_eq!(classify_claude_usage_limit(message), Some(expected));
    }

    for message in [
        "Not logged in",
        "Invalid API key",
        "OAuth token revoked",
        "Unable to connect to API",
        "Prompt is too long",
        "Error during compaction: Conversation too long",
        "Request too large",
        "API Error: 500",
        "API Error: Repeated 529 Overloaded errors",
    ] {
        assert_eq!(
            classify_claude_usage_limit(message),
            None,
            "message should not trigger failover: {message}"
        );
    }
}

#[test]
fn codex_rate_limit_telemetry_is_parsed_from_rollout() {
    let line = r#"{"timestamp":"2026-01-30T10:25:07.964Z","type":"event_msg","payload":{"type":"token_count","info":{"model_context_window":258400},"rate_limits":{"primary":{"used_percent":99.5,"window_minutes":300,"resets_at":1769784737},"secondary":{"used_percent":12.0,"window_minutes":10080,"resets_at":1770198579},"credits":{"has_credits":true,"unlimited":false,"balance":3.5},"plan_type":"plus"}}}"#;

    let telemetry = parse_codex_rate_limit_line(line).unwrap().unwrap();

    assert_eq!(telemetry.primary.unwrap().used_percent, 99.5);
    assert_eq!(telemetry.secondary.unwrap().window_minutes, Some(10080));
    assert_eq!(telemetry.credits.unwrap().balance, Some(3.5));
    assert_eq!(telemetry.plan_type.as_deref(), Some("plus"));
}

#[test]
fn codex_failover_requires_native_rate_limit_telemetry() {
    let below_threshold = parse_codex_rate_limit_line(
        r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":88.0},"secondary":{"used_percent":10.0},"credits":{"has_credits":false,"unlimited":false,"balance":null}}}}"#,
    )
    .unwrap()
    .unwrap();
    assert!(!below_threshold.is_exhausted(99.0));

    let exhausted = parse_codex_rate_limit_line(
        r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":100.0},"secondary":{"used_percent":10.0}}}}"#,
    )
    .unwrap()
    .unwrap();
    assert!(exhausted.is_exhausted(99.0));

    let credits_exhausted = parse_codex_rate_limit_line(
        r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"credits":{"has_credits":true,"unlimited":false,"balance":0.0}}}}"#,
    )
    .unwrap()
    .unwrap();
    assert!(credits_exhausted.is_exhausted(99.0));

    let non_telemetry = parse_codex_rate_limit_line(
        r#"{"type":"response_item","payload":{"message":"rate_limit_exceeded 429"}}"#,
    )
    .unwrap();
    assert!(non_telemetry.is_none());
}

#[tokio::test]
async fn latest_codex_rate_limit_telemetry_uses_newest_event() {
    let temp_dir = tempfile::tempdir().unwrap();
    let rollout = temp_dir.path().join("rollout.jsonl");
    tokio::fs::write(
        &rollout,
        concat!(
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":{\"primary\":{\"used_percent\":10.0}}}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":{\"primary\":{\"used_percent\":98.0},\"plan_type\":\"team\"}}}\n",
        ),
    )
    .await
    .unwrap();

    let telemetry = latest_codex_rate_limit_telemetry(&rollout).await.unwrap().unwrap();
    assert_eq!(telemetry.primary.unwrap().used_percent, 98.0);
    assert_eq!(telemetry.plan_type.as_deref(), Some("team"));
}

#[tokio::test]
async fn claude_session_discovery_uses_supervised_pid() {
    let home = tempfile::tempdir().unwrap();
    let pid = 4242;
    let session_id = "840289b5-8164-4cef-ab16-5e35b0d4196c";
    let cwd = "/Users/magnus/Documents/Projects/agent-harbor";
    let metadata_path = home.path().join(".claude/sessions/4242.json");
    let transcript_path = home.path().join(format!(
        ".claude/projects/-Users-magnus-Documents-Projects-agent-harbor/{session_id}.jsonl"
    ));
    let session_env = home.path().join(format!(".claude/session-env/{session_id}"));

    tokio::fs::create_dir_all(metadata_path.parent().unwrap()).await.unwrap();
    tokio::fs::create_dir_all(transcript_path.parent().unwrap()).await.unwrap();
    tokio::fs::create_dir_all(&session_env).await.unwrap();
    tokio::fs::write(
        &metadata_path,
        format!(r#"{{"sessionId":"{session_id}","cwd":"{cwd}","status":"active"}}"#),
    )
    .await
    .unwrap();
    tokio::fs::write(&transcript_path, "{\"type\":\"message\"}\n").await.unwrap();

    let discovered = discover_claude_session_by_pid(home.path(), pid).await.unwrap();

    assert_eq!(discovered.pid, pid);
    assert_eq!(discovered.session_id, session_id);
    assert_eq!(discovered.cwd, std::path::PathBuf::from(cwd));
    assert_eq!(discovered.process_metadata, metadata_path);
    assert_eq!(discovered.transcript, transcript_path);
    assert!(discovered.companions.contains(&session_env));

    let state = claude_native_session_state(&discovered);
    assert_eq!(state.transcript, discovered.transcript);
    assert!(state.companions.contains(&discovered.process_metadata));
}

#[tokio::test]
async fn codex_rollout_discovery_uses_supervised_process_open_file() {
    let home = tempfile::tempdir().unwrap();
    let rollout = home
        .path()
        .join(".codex/sessions/2026/04/28/rollout-2026-04-28T15-53-03-019dd313-ccd9-7772-a75f-324b664550da.jsonl");
    let unrelated = home
        .path()
        .join(".codex/sessions/2026/04/28/rollout-2026-04-28T15-00-00-unrelated.jsonl");
    tokio::fs::create_dir_all(rollout.parent().unwrap()).await.unwrap();
    tokio::fs::write(
        &rollout,
        r#"{"timestamp":"2026-04-28T15:53:03Z","type":"session_meta","payload":{"meta":{"id":"019dd313-ccd9-7772-a75f-324b664550da","cwd":"/workspace","originator":"codex-cli"}}}"#,
    )
    .await
    .unwrap();
    tokio::fs::write(
        &unrelated,
        r#"{"type":"session_meta","payload":{"meta":{"id":"unrelated","cwd":"/wrong"}}}"#,
    )
    .await
    .unwrap();

    let discovered = discover_codex_session_from_open_files(
        home.path(),
        1234,
        [
            home.path().join(".codex/log/codex-tui.log"),
            rollout.clone(),
        ],
    )
    .await
    .unwrap();

    assert_eq!(discovered.pid, 1234);
    assert_eq!(
        discovered.session_id.as_deref(),
        Some("019dd313-ccd9-7772-a75f-324b664550da")
    );
    assert_eq!(
        discovered.cwd.as_deref(),
        Some(std::path::Path::new("/workspace"))
    );
    assert_eq!(discovered.rollout_path, rollout);

    let state = codex_native_session_state(&discovered);
    assert_eq!(state.transcript, discovered.rollout_path);
    assert!(state.companions.is_empty());
}

#[tokio::test]
async fn native_transplant_preserves_full_history_without_summarizing() {
    let source_home = tempfile::tempdir().unwrap();
    let destination_home = tempfile::tempdir().unwrap();
    let transcript = source_home.path().join(".codex/sessions/2026/04/28/rollout-test.jsonl");
    let companion_file = source_home.path().join(".codex/session-meta/state.json");

    tokio::fs::create_dir_all(transcript.parent().unwrap()).await.unwrap();
    tokio::fs::create_dir_all(companion_file.parent().unwrap()).await.unwrap();
    tokio::fs::write(&transcript, "line one\nline two\n").await.unwrap();
    tokio::fs::write(&companion_file, "{\"state\":true}\n").await.unwrap();

    let copied = transplant_session_state(
        &NativeSessionState {
            transcript: transcript.clone(),
            companions: vec![source_home.path().join(".codex/session-meta")],
        },
        source_home.path(),
        destination_home.path(),
    )
    .await
    .unwrap();

    assert_eq!(copied.len(), 2);
    let transplanted_transcript =
        destination_home.path().join(".codex/sessions/2026/04/28/rollout-test.jsonl");
    let transplanted_companion = destination_home.path().join(".codex/session-meta/state.json");

    assert_eq!(
        tokio::fs::read_to_string(transplanted_transcript).await.unwrap(),
        "line one\nline two\n"
    );
    assert_eq!(
        tokio::fs::read_to_string(transplanted_companion).await.unwrap(),
        "{\"state\":true}\n"
    );
}

#[tokio::test]
async fn prompt_injection_fallback_runs_after_transplant_failure() {
    let source_home = tempfile::tempdir().unwrap();
    let destination_home = tempfile::tempdir().unwrap();
    let outside_transcript = tempfile::NamedTempFile::new().unwrap();
    tokio::fs::write(outside_transcript.path(), "full transcript\n").await.unwrap();

    let decision = decide_restart_resume(
        &NativeSessionState {
            transcript: outside_transcript.path().to_path_buf(),
            companions: Vec::new(),
        },
        source_home.path(),
        destination_home.path(),
        "claude-work",
        "claude-backup",
    )
    .await
    .unwrap();

    match decision {
        ResumeFailoverDecision::PromptInjection {
            prompt,
            transcript_path,
        } => {
            assert_eq!(transcript_path, outside_transcript.path());
            assert!(prompt.contains("full transcript"));
            assert!(!prompt.contains("Summary"));
        }
        ResumeFailoverDecision::NativeTransplant { .. } => {
            panic!("native transplant should fail for transcript outside source home")
        }
    }
}

#[tokio::test]
async fn prompt_injection_fallback_failure_is_recoverable() {
    let source_home = tempfile::tempdir().unwrap();
    let destination_home = tempfile::tempdir().unwrap();
    let missing_transcript = tempfile::tempdir().unwrap().path().join("missing.jsonl");

    let error = decide_restart_resume(
        &NativeSessionState {
            transcript: missing_transcript.clone(),
            companions: vec![source_home.path().join(".codex/session-meta")],
        },
        source_home.path(),
        destination_home.path(),
        "codex-primary",
        "codex-secondary",
    )
    .await
    .unwrap_err();

    assert_eq!(error.exhausted_account, "codex-primary");
    assert_eq!(error.next_account, "codex-secondary");
    assert!(
        error.transplant_error.contains("outside source home")
            || error.transplant_error.contains("Failed to stat")
    );
    assert!(error.prompt_injection_error.contains("Failed to read transcript"));
    assert!(error.preserved_paths.contains(&missing_transcript));
}

#[test]
fn codex_rate_limit_telemetry_shape_is_public_for_account_cache() {
    let telemetry = CodexRateLimitTelemetry {
        primary: None,
        secondary: None,
        credits: None,
        plan_type: Some("team".to_string()),
    };

    assert_eq!(telemetry.plan_type.as_deref(), Some("team"));
}

#[test]
fn native_resume_session_id_is_inferred_from_transcript_paths() {
    assert_eq!(
        infer_native_resume_session_id(
            NativeFailoverAgent::Claude,
            std::path::Path::new(
                "/tmp/.claude/projects/-workspace/840289b5-8164-4cef-ab16-5e35b0d4196c.jsonl",
            ),
        )
        .as_deref(),
        Some("840289b5-8164-4cef-ab16-5e35b0d4196c")
    );

    assert_eq!(
        infer_native_resume_session_id(
            NativeFailoverAgent::Codex,
            std::path::Path::new(
                "/tmp/.codex/sessions/2026/04/28/rollout-2026-04-28T15-53-03-019dd313-ccd9-7772-a75f-324b664550da.jsonl",
            ),
        )
        .as_deref(),
        Some("019dd313-ccd9-7772-a75f-324b664550da")
    );
}

#[tokio::test]
async fn native_failover_restarts_with_next_same_agent_account_claude() {
    let primary = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    let codex_account = tempfile::tempdir().unwrap();
    let pid = 5151;
    let session_id = "840289b5-8164-4cef-ab16-5e35b0d4196c";
    let cwd = "/Users/magnus/Documents/Projects/agent-harbor";
    let transcript = primary.path().join(format!(
        ".claude/projects/-Users-magnus-Documents-Projects-agent-harbor/{session_id}.jsonl"
    ));
    let metadata = primary.path().join(".claude/sessions/5151.json");

    tokio::fs::create_dir_all(transcript.parent().unwrap()).await.unwrap();
    tokio::fs::create_dir_all(metadata.parent().unwrap()).await.unwrap();
    tokio::fs::write(
        &metadata,
        format!(r#"{{"sessionId":"{session_id}","cwd":"{cwd}"}}"#),
    )
    .await
    .unwrap();
    tokio::fs::write(&transcript, "user: keep all context\nassistant: working\n")
        .await
        .unwrap();

    assert_eq!(
        classify_claude_usage_limit("You've hit your session limit"),
        Some(ClaudeUsageLimit::Session)
    );

    let discovered = discover_claude_session_by_pid(primary.path(), pid).await.unwrap();
    let plan = plan_native_restart_failover(NativeFailoverRequest {
        agent: NativeFailoverAgent::Claude,
        exhausted_account: "claude-primary".to_string(),
        exhausted_home: primary.path().to_path_buf(),
        attempted_accounts: Vec::new(),
        session_state: claude_native_session_state(&discovered),
        accounts: vec![
            NativeFailoverAccount {
                label: "claude-primary".to_string(),
                agent: NativeFailoverAgent::Claude,
                home: primary.path().to_path_buf(),
                exhausted: true,
            },
            NativeFailoverAccount {
                label: "codex-backup".to_string(),
                agent: NativeFailoverAgent::Codex,
                home: codex_account.path().to_path_buf(),
                exhausted: false,
            },
            NativeFailoverAccount {
                label: "claude-backup".to_string(),
                agent: NativeFailoverAgent::Claude,
                home: backup.path().to_path_buf(),
                exhausted: false,
            },
        ],
    })
    .await
    .unwrap();

    assert_eq!(plan.next_account.label, "claude-backup");
    assert_eq!(
        plan.attempted_accounts,
        ["claude-primary".to_string(), "claude-backup".to_string()]
    );
    assert!(matches!(
        plan.resume,
        ResumeFailoverDecision::NativeTransplant { .. }
    ));

    let copied_transcript = backup.path().join(format!(
        ".claude/projects/-Users-magnus-Documents-Projects-agent-harbor/{session_id}.jsonl"
    ));
    assert_eq!(
        tokio::fs::read_to_string(copied_transcript).await.unwrap(),
        "user: keep all context\nassistant: working\n"
    );
}

#[tokio::test]
async fn native_failover_restarts_with_next_same_agent_account_codex() {
    let primary = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    let rollout = primary
        .path()
        .join(".codex/sessions/2026/04/28/rollout-2026-04-28T15-53-03-019dd313.jsonl");
    tokio::fs::create_dir_all(rollout.parent().unwrap()).await.unwrap();
    tokio::fs::write(
        &rollout,
        concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"meta\":{\"id\":\"019dd313\",\"cwd\":\"/workspace\"}}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":{\"primary\":{\"used_percent\":100.0}}}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"message\":\"continue coding\"}}\n",
        ),
    )
    .await
    .unwrap();

    let telemetry = latest_codex_rate_limit_telemetry(&rollout).await.unwrap().unwrap();
    assert!(telemetry.is_exhausted(99.0));

    let discovered =
        discover_codex_session_from_open_files(primary.path(), 9191, [rollout.clone()])
            .await
            .unwrap();
    let plan = plan_native_restart_failover(NativeFailoverRequest {
        agent: NativeFailoverAgent::Codex,
        exhausted_account: "codex-primary".to_string(),
        exhausted_home: primary.path().to_path_buf(),
        attempted_accounts: Vec::new(),
        session_state: codex_native_session_state(&discovered),
        accounts: vec![
            NativeFailoverAccount {
                label: "codex-primary".to_string(),
                agent: NativeFailoverAgent::Codex,
                home: primary.path().to_path_buf(),
                exhausted: true,
            },
            NativeFailoverAccount {
                label: "codex-backup".to_string(),
                agent: NativeFailoverAgent::Codex,
                home: backup.path().to_path_buf(),
                exhausted: false,
            },
        ],
    })
    .await
    .unwrap();

    assert_eq!(plan.next_account.label, "codex-backup");
    assert!(matches!(
        plan.resume,
        ResumeFailoverDecision::NativeTransplant { .. }
    ));

    let copied_rollout = backup
        .path()
        .join(".codex/sessions/2026/04/28/rollout-2026-04-28T15-53-03-019dd313.jsonl");
    assert_eq!(
        tokio::fs::read_to_string(copied_rollout).await.unwrap(),
        tokio::fs::read_to_string(&rollout).await.unwrap()
    );
}

#[tokio::test]
async fn native_failover_exhausted_accounts_reports_attempts() {
    let primary = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    let transcript = primary.path().join(".claude/projects/-workspace/session.jsonl");
    tokio::fs::create_dir_all(transcript.parent().unwrap()).await.unwrap();
    tokio::fs::write(&transcript, "context\n").await.unwrap();

    let error = plan_native_restart_failover(NativeFailoverRequest {
        agent: NativeFailoverAgent::Claude,
        exhausted_account: "claude-primary".to_string(),
        exhausted_home: primary.path().to_path_buf(),
        attempted_accounts: vec!["claude-backup".to_string()],
        session_state: NativeSessionState {
            transcript,
            companions: Vec::new(),
        },
        accounts: vec![
            NativeFailoverAccount {
                label: "claude-primary".to_string(),
                agent: NativeFailoverAgent::Claude,
                home: primary.path().to_path_buf(),
                exhausted: true,
            },
            NativeFailoverAccount {
                label: "claude-backup".to_string(),
                agent: NativeFailoverAgent::Claude,
                home: backup.path().to_path_buf(),
                exhausted: false,
            },
            NativeFailoverAccount {
                label: "codex-fresh".to_string(),
                agent: NativeFailoverAgent::Codex,
                home: backup.path().to_path_buf(),
                exhausted: false,
            },
        ],
    })
    .await
    .unwrap_err();

    let NativeFailoverExhaustedOrRecoverable::Exhausted(exhausted) = error else {
        panic!("expected exhausted error");
    };
    assert_eq!(exhausted.exhausted_account, "claude-primary");
    assert!(exhausted.attempted_accounts.contains(&"claude-primary".to_string()));
    assert!(exhausted.attempted_accounts.contains(&"claude-backup".to_string()));
    assert_eq!(
        exhausted.available_same_agent_accounts,
        ["claude-primary".to_string(), "claude-backup".to_string()]
    );
}

#[tokio::test]
async fn native_restart_loop_runs_next_account_after_limit() {
    let primary = tempfile::tempdir().unwrap();
    let backup = tempfile::tempdir().unwrap();
    let transcript = primary.path().join(".codex/sessions/2026/04/28/rollout-loop.jsonl");
    tokio::fs::create_dir_all(transcript.parent().unwrap()).await.unwrap();
    tokio::fs::write(&transcript, "full history\n").await.unwrap();

    let primary_account = NativeFailoverAccount {
        label: "codex-primary".to_string(),
        agent: NativeFailoverAgent::Codex,
        home: primary.path().to_path_buf(),
        exhausted: true,
    };
    let backup_account = NativeFailoverAccount {
        label: "codex-backup".to_string(),
        agent: NativeFailoverAgent::Codex,
        home: backup.path().to_path_buf(),
        exhausted: false,
    };

    let mut launcher = ScriptedNativeLauncher {
        transcript,
        calls: Vec::new(),
    };
    let run = run_native_restart_failover(
        NativeFailoverAgent::Codex,
        primary_account.clone(),
        vec![primary_account, backup_account],
        &mut launcher,
    )
    .await
    .unwrap();

    assert_eq!(run.final_account, "codex-backup");
    assert_eq!(run.exit_code, 0);
    assert_eq!(
        launcher.calls,
        [
            ("codex-primary".to_string(), false),
            ("codex-backup".to_string(), true)
        ]
    );
    assert!(run.events.iter().any(|event| matches!(
        event,
        NativeFailoverEvent::UsageLimitDetected { account } if account == "codex-primary"
    )));
    assert!(run.events.iter().any(|event| matches!(
        event,
        NativeFailoverEvent::NativeResumePrepared { next_account, .. } if next_account == "codex-backup"
    )));

    let copied = backup.path().join(".codex/sessions/2026/04/28/rollout-loop.jsonl");
    assert_eq!(
        tokio::fs::read_to_string(copied).await.unwrap(),
        "full history\n"
    );
}

struct ScriptedNativeLauncher {
    transcript: std::path::PathBuf,
    calls: Vec<(String, bool)>,
}

#[async_trait]
impl NativeAgentLauncher for ScriptedNativeLauncher {
    async fn run_native_agent(
        &mut self,
        account: &NativeFailoverAccount,
        resume: Option<&ResumeFailoverDecision>,
    ) -> AgentResult<NativeAgentAttemptResult> {
        self.calls.push((account.label.clone(), resume.is_some()));

        if account.label == "codex-primary" {
            Ok(NativeAgentAttemptResult::UsageLimited {
                session_state: NativeSessionState {
                    transcript: self.transcript.clone(),
                    companions: Vec::new(),
                },
            })
        } else {
            assert!(matches!(
                resume,
                Some(ResumeFailoverDecision::NativeTransplant { .. })
            ));
            Ok(NativeAgentAttemptResult::Completed { exit_code: 0 })
        }
    }
}
