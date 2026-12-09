// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the native event projection, kept out of `record.rs` so that file stays
//! under the repository's large-file limit.

use super::{
    agent_software_to_watcher_agent_type, fusion_feed_from_session_file_event,
    should_forward_native_event_to_api,
};
use ah_agents::{SessionEntryType, SessionFileEvent};
use ah_core::observed_events::AgentType;
use ah_domain_types::AgentSoftware;
use ah_rest_api_contract::SessionEvent;
use std::collections::{HashMap, HashSet};
use std::io::Write as _;

#[test]
fn antigravity_uses_shared_recorder_watcher() -> anyhow::Result<()> {
    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/native-event-projection");
    std::fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "antigravity-shared-watcher-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mapped = agent_software_to_watcher_agent_type(AgentSoftware::AntiGravity);
    std::fs::write(&log_path, format!("mapped={mapped:?}\n"))?;
    anyhow::ensure!(
        mapped == Some(AgentType::AntiGravity),
        "AntiGravity bypassed the shared recorder watcher; log={}",
        log_path.display()
    );
    Ok(())
}

#[test]
fn copilot_uses_shared_recorder_watcher() -> anyhow::Result<()> {
    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/native-event-projection");
    std::fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "copilot-shared-watcher-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mapped = agent_software_to_watcher_agent_type(AgentSoftware::Copilot);
    std::fs::write(&log_path, format!("mapped={mapped:?}\n"))?;
    anyhow::ensure!(
        mapped == Some(AgentType::Copilot),
        "Copilot bypassed the shared recorder watcher; log={}",
        log_path.display()
    );
    Ok(())
}

#[test]
#[allow(clippy::disallowed_methods)] // Test output reports the full-log path.
fn gemini_uses_shared_recorder_watcher() -> anyhow::Result<()> {
    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/native-event-projection");
    std::fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "gemini-shared-watcher-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mapped = agent_software_to_watcher_agent_type(AgentSoftware::Gemini);
    let log_contents = format!("mapped={mapped:?}\n");
    std::fs::write(&log_path, &log_contents)?;
    anyhow::ensure!(
        mapped == Some(AgentType::Gemini),
        "Gemini bypassed the shared recorder watcher; log={} ({} bytes)",
        log_path.display(),
        log_contents.len()
    );
    println!("test log: {}", log_path.display());
    Ok(())
}

#[test]
fn qwen_uses_shared_recorder_watcher() -> anyhow::Result<()> {
    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/native-event-projection");
    std::fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "qwen-shared-watcher-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mapped = agent_software_to_watcher_agent_type(AgentSoftware::Qwen);
    let log_contents = format!("mapped={mapped:?}\n");
    std::fs::write(&log_path, &log_contents)?;
    anyhow::ensure!(
        mapped == Some(AgentType::Qwen),
        "Qwen bypassed the shared recorder watcher; log={} ({} bytes)",
        log_path.display(),
        log_contents.len()
    );
    Ok(())
}

#[test]
fn rest_projection_stays_bounded_while_ahr_fusion_retains_native_payload() -> anyhow::Result<()> {
    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-logs/native-event-projection");
    std::fs::create_dir_all(&log_dir)?;
    let log_path = log_dir.join(format!(
        "bounded-rest-full-ahr-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let mut log = std::fs::File::create(&log_path)?;
    let hidden_tail = "NATIVE_PAYLOAD_AFTER_REST_BOUND";
    let content = format!(
        "{}{}",
        "x".repeat(ah_agents::NATIVE_SESSION_TOOL_OUTPUT_MAX_CHARS + 1),
        hidden_tail
    );
    let tool_result = SessionFileEvent::new(
        "tool-result".to_owned(),
        SessionEntryType::ToolResult {
            tool_id: "read:call-1".to_owned(),
            content: content.clone(),
            is_error: false,
        },
        0,
        AgentType::Codex,
    );

    let (fusion_event, _, _, _) =
        fusion_feed_from_session_file_event(&tool_result, &mut HashMap::new())
            .expect("tool result must enter AHR fusion");
    let api_event = ah_agents::native_session_file_event_to_api_event(&tool_result)
        .expect("tool result must enter the REST projection");
    let SessionEvent::ToolResult(fusion_result) = fusion_event else {
        anyhow::bail!(
            "AHR projection was not ToolResult; log={}",
            log_path.display()
        );
    };
    let SessionEvent::ToolResult(api_result) = api_event else {
        anyhow::bail!(
            "REST projection was not ToolResult; log={}",
            log_path.display()
        );
    };
    let fusion_output = String::from_utf8(fusion_result.tool_output)?;
    let api_output = String::from_utf8(api_result.tool_output)?;

    let user = |id: &str| {
        SessionFileEvent::new(
            id.to_owned(),
            SessionEntryType::UserMessage {
                content: "replayed prompt".to_owned(),
            },
            0,
            AgentType::Codex,
        )
    };
    let mut seen = HashSet::new();
    let first_user =
        should_forward_native_event_to_api(&AgentType::Codex, &user("user-1"), &mut seen);
    let duplicate_user =
        should_forward_native_event_to_api(&AgentType::Codex, &user("user-2"), &mut seen);
    writeln!(
        log,
        "fusion_chars={} api_chars={} first_user={} duplicate_user={}",
        fusion_output.chars().count(),
        api_output.chars().count(),
        first_user,
        duplicate_user
    )?;

    anyhow::ensure!(
        fusion_output.contains(hidden_tail),
        "AHR fusion lost the complete native payload; log={}",
        log_path.display()
    );
    anyhow::ensure!(
        api_output.contains("truncated native session tool output")
            && !api_output.contains(hidden_tail),
        "REST projection exceeded its historical bound; log={}",
        log_path.display()
    );
    anyhow::ensure!(
        first_user && !duplicate_user,
        "Codex replayed-user de-duplication regressed; log={}",
        log_path.display()
    );
    Ok(())
}
