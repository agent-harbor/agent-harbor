// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task title formatting for dashboard task cards.
//!
//! The dashboard should show a human-meaningful task name (derived from the initial
//! user prompt/activity) instead of an opaque task id.

use ah_domain_types::task::TaskExecution;

pub(crate) fn summarize_description(description: &str) -> Option<String> {
    for line in description.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn first_non_empty_activity_line(activity: &[String]) -> Option<String> {
    for entry in activity {
        if let Some(line) = summarize_description(entry) {
            return Some(line);
        }
    }

    None
}

pub(crate) fn format_title_from_execution(task: &TaskExecution) -> String {
    let total_sessions = task.agents.iter().map(|agent| agent.count).sum::<usize>();

    let is_arena = total_sessions == 2
        && task.agents.len() == 2
        && task.agents.iter().all(|agent| agent.count == 1);

    if let Some(name) = first_non_empty_activity_line(&task.activity) {
        if is_arena {
            return format!("⚔ {}", name);
        }
        if total_sessions > 1 {
            return format!("👥 {}", name);
        }
        return name;
    }

    if is_arena {
        let left = task.agents[0].display_name();
        let right = task.agents[1].display_name();
        return format!("Arena: {} vs {}", left, right);
    }

    if total_sessions > 1 {
        let label = task
            .agents
            .iter()
            .map(|agent| {
                let name = agent.display_name();
                if agent.count == 1 {
                    name
                } else {
                    format!("{}×{}", name, agent.count)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        return format!("Multi-agent: {}", label);
    }

    task.agents
        .first()
        .map(|agent| agent.display_name())
        .unwrap_or_else(|| "Task".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::Write;
    use std::time::SystemTime;

    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};

    fn create_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
        let mut dir = std::env::temp_dir();
        dir.push("ah_tui_vm_logs");
        std::fs::create_dir_all(&dir).expect("create log directory");

        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        let file_name = format!("{}_{}_{}.log", test_name, std::process::id(), timestamp.as_nanos());
        dir.push(file_name);
        let file = std::fs::File::create(&dir).expect("create log file");
        (file, dir)
    }

    fn format_log_hint(log_path: &std::path::Path, log: &mut std::fs::File) -> String {
        let _ = log.flush();
        let size = std::fs::metadata(log_path).map(|m| m.len()).unwrap_or(0);
        format!("{} ({} bytes)", log_path.display(), size)
    }

    fn make_agent_choice() -> AgentChoice {
        AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Codex,
                version: "latest".to_string(),
            },
            model: "gpt-5.2-codex".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: Some("GPT-5.2 Codex".to_string()),
            acp_stdio_launch_command: None,
        }
    }

    #[test]
    fn test_task_title_derived_from_activity_prompt() {
        let (mut log, log_path) = create_test_log("task_title_from_activity");

        let task = TaskExecution {
            id: "task-001".to_string(),
            repository: "agent-harbor".to_string(),
            branch: "main".to_string(),
            agents: vec![make_agent_choice()],
            state: TaskState::Running,
            timestamp: "2026-02-05T12:00:00Z".to_string(),
            activity: vec![
                "  ".to_string(),
                "Implement user authentication\nwith JWT tokens".to_string(),
            ],
            delivery_status: vec![],
        };

        let title = format_title_from_execution(&task);
        let _ = writeln!(log, "title={}", title);
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            title,
            "Implement user authentication",
            "expected first non-empty activity line as title (log: {})",
            log_hint
        );
    }

    #[test]
    fn test_summarize_description_uses_first_non_empty_line() {
        let (mut log, log_path) = create_test_log("summarize_description_first_line");

        let summary = summarize_description(" \n\nFix flaky launcher retry path\nThen add tests");
        let _ = writeln!(log, "summary={summary:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            summary.as_deref(),
            Some("Fix flaky launcher retry path"),
            "expected first non-empty description line (log: {})",
            log_hint
        );
    }

    #[test]
    fn test_single_session_without_activity_falls_back_to_agent_display_name() {
        let (mut log, log_path) = create_test_log("single_session_fallback_agent_name");

        let task = TaskExecution {
            id: "task-123".to_string(),
            repository: "agent-harbor".to_string(),
            branch: "main".to_string(),
            agents: vec![make_agent_choice()],
            state: TaskState::Queued,
            timestamp: "2026-02-06T00:00:00Z".to_string(),
            activity: vec![],
            delivery_status: vec![],
        };

        let title = format_title_from_execution(&task);
        let _ = writeln!(log, "title={title}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            title, "GPT-5.2 Codex",
            "expected agent name fallback instead of task id (log: {})",
            log_hint
        );
    }
}
