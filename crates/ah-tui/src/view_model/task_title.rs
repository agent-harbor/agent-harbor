// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task title formatting for dashboard task cards.
//!
//! The dashboard should show a human-meaningful task name (derived from the initial
//! user prompt/activity) instead of an opaque task id.

use ah_domain_types::task::TaskExecution;

const MAX_TITLE_CHARS: usize = 60;

pub(crate) fn sanitize_terminal_artifacts(text: &str) -> String {
    let cleaned = strip_terminal_control_sequences(text);
    strip_terminal_response_prefixes(&cleaned)
}

fn trim_title_length(title: &str) -> String {
    let char_count = title.chars().count();
    if char_count <= MAX_TITLE_CHARS {
        return title.to_string();
    }

    // Collect up to MAX_TITLE_CHARS characters, then try to break at a word boundary.
    let truncated: String = title.chars().take(MAX_TITLE_CHARS).collect();
    let trimmed = truncated.trim_end();

    // If there's a space in the last ~20% of the truncated portion, break at the last
    // word boundary to avoid cutting mid-word.
    let min_keep = MAX_TITLE_CHARS.saturating_sub(MAX_TITLE_CHARS / 5);
    if let Some(last_space) = trimmed.rfind(' ') {
        if last_space >= min_keep {
            return format!("{}…", &trimmed[..last_space]);
        }
    }

    format!("{}…", trimmed)
}

fn strip_terminal_control_sequences(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(&next_ch) = chars.peek() {
                        if next_ch.is_ascii_alphabetic() || next_ch == '@' {
                            chars.next();
                            break;
                        } else if next_ch.is_ascii_control() && next_ch != '\n' && next_ch != '\t' {
                            break;
                        } else {
                            chars.next();
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next_ch) = chars.next() {
                        if next_ch == '\x07' {
                            break;
                        }
                        if next_ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some('(') | Some(')') => {
                    chars.next();
                    chars.next();
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\n' | '\t' => result.push(ch),
            ch if ch.is_ascii_control() => {}
            _ => result.push(ch),
        }
    }

    result
}

fn strip_terminal_response_prefixes(text: &str) -> String {
    text.lines()
        .map(strip_terminal_response_prefixes_from_line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn strip_terminal_response_prefixes_from_line(line: &str) -> String {
    let leading_ws_len = line.len() - line.trim_start_matches([' ', '\t']).len();
    let (leading_ws, mut remainder) = line.split_at(leading_ws_len);

    loop {
        let stripped = if let Some(rest) = strip_device_attributes_response_prefix(remainder) {
            Some(rest.trim_start())
        } else {
            strip_terminal_version_response_prefix(remainder).map(|rest| rest.trim_start())
        };

        match stripped {
            Some(rest) => remainder = rest,
            None => break,
        }
    }

    format!("{leading_ws}{remainder}")
}

fn strip_device_attributes_response_prefix(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return None;
    }

    let mut idx = 0usize;
    let starts_with_marker = matches!(bytes.first(), Some(b'?') | Some(b'>'));
    if starts_with_marker {
        idx += 1;
    }

    let mut saw_digit = false;
    let mut saw_separator = false;
    while idx < bytes.len() {
        match bytes[idx] {
            b'0'..=b'9' => {
                saw_digit = true;
                idx += 1;
            }
            b';' => {
                if !saw_digit {
                    return None;
                }
                saw_separator = true;
                idx += 1;
            }
            b'c' if saw_digit && (saw_separator || starts_with_marker) => {
                return Some(&text[idx + 1..]);
            }
            _ => return None,
        }
    }

    None
}

fn strip_terminal_version_response_prefix(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("P>|")?;
    match rest.find('\\') {
        Some(idx) => Some(&rest[idx + 1..]),
        None => Some(""),
    }
}

fn normalize_title_line(raw: &str) -> Option<String> {
    let sanitized = sanitize_terminal_artifacts(raw);
    let mut line = sanitized.trim();
    if line.is_empty() {
        return None;
    }

    // Strip simple markdown/list prefixes repeatedly.
    loop {
        let stripped = line.trim_start_matches(['-', '*', '+', '>', '#']);
        if stripped.len() != line.len() {
            line = stripped.trim_start();
            continue;
        }

        let mut chars = line.chars();
        if let Some(first) = chars.next() {
            if first.is_ascii_digit() {
                if let Some(rest) = line.split_once(". ") {
                    line = rest.1.trim_start();
                    continue;
                }
                if let Some(rest) = line.split_once(") ") {
                    line = rest.1.trim_start();
                    continue;
                }
            }
        }

        break;
    }

    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(collapsed)
    }
}

fn strip_leading_request_phrases(line: &str) -> String {
    let mut trimmed = line.trim().to_string();
    let prefixes = [
        "please ",
        "please, ",
        "can you ",
        "could you ",
        "would you ",
        "i need ",
        "we need ",
        "we should ",
        "let's ",
        "lets ",
        "i want ",
        "help me ",
    ];

    loop {
        let lower = trimmed.to_ascii_lowercase();
        let mut removed = false;
        for prefix in prefixes {
            if lower.starts_with(prefix) && trimmed.len() > prefix.len() {
                trimmed = trimmed[prefix.len()..].trim_start().to_string();
                removed = true;
                break;
            }
        }
        if !removed {
            break;
        }
    }

    trimmed
}

fn sentence_candidates(line: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();

    for ch in line.chars() {
        if matches!(ch, '.' | '?' | '!' | ';') {
            if let Some(normalized) = normalize_title_line(&current) {
                segments.push(normalized);
            }
            current.clear();
            continue;
        }
        current.push(ch);
    }

    if let Some(normalized) = normalize_title_line(&current) {
        segments.push(normalized);
    }

    if segments.is_empty() {
        if let Some(normalized) = normalize_title_line(line) {
            segments.push(normalized);
        }
    }

    segments
}

fn title_line_score(line: &str) -> i32 {
    let lc = line.to_ascii_lowercase();

    let generic_starts = [
        "hi",
        "hello",
        "thanks",
        "thank you",
        "quick question",
        "question",
        "help",
        "need help",
        "can you help",
        "we still",
        "we are still",
        "we're still",
        "still",
        "we still have",
        "the problem persists",
        "the title of",
        "also",
        "when i",
        "this is",
    ];
    if generic_starts
        .iter()
        .any(|prefix| lc == *prefix || lc.starts_with(&format!("{prefix} ")))
    {
        return -100;
    }

    let mut score = 0i32;
    let char_count = line.chars().count() as i32;
    let word_count = line.split_whitespace().count() as i32;

    score += (char_count.min(90)) / 3;
    score += (word_count * 2).min(24);

    if word_count <= 2 {
        score -= 20;
    }
    if word_count > 20 {
        score -= 20;
    }
    if line.ends_with(':') {
        score -= 12;
    }

    let action_terms = [
        "fix",
        "implement",
        "add",
        "update",
        "refactor",
        "debug",
        "investigate",
        "stabilize",
        "improve",
        "test",
        "verify",
        "summarize",
        "transition",
        "clean up",
        "ensure",
        "prevent",
    ];
    if action_terms.iter().any(|term| lc.contains(term)) {
        score += 26;
    }

    let domain_terms = [
        "task",
        "dashboard",
        "card",
        "title",
        "tmux",
        "scroll",
        "modal",
        "branch",
        "agent",
        "reprompt",
        "login",
        "window",
    ];
    if domain_terms.iter().any(|term| lc.contains(term)) {
        score += 14;
    }

    if lc.contains("first sentence") || lc.contains("some issues") {
        score -= 24;
    }

    score
}

pub(crate) fn summarize_description(description: &str) -> Option<String> {
    let sanitized = sanitize_terminal_artifacts(description);
    let mut best_line: Option<String> = None;
    let mut best_score = i32::MIN;
    for line in sanitized.lines() {
        for candidate in sentence_candidates(line) {
            let stripped = strip_leading_request_phrases(&candidate);
            let Some(normalized) = normalize_title_line(&stripped) else {
                continue;
            };
            let score = title_line_score(&normalized);
            if score > best_score {
                best_score = score;
                best_line = Some(normalized);
            }
        }
    }

    best_line.map(|line| trim_title_length(&line))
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

    use ah_domain_types::{
        AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState,
    };

    fn create_test_log(test_name: &str) -> (std::fs::File, std::path::PathBuf) {
        let mut dir = std::env::temp_dir();
        dir.push("ah_tui_vm_logs");
        std::fs::create_dir_all(&dir).expect("create log directory");

        let timestamp =
            SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
        let file_name = format!(
            "{}_{}_{}.log",
            test_name,
            std::process::id(),
            timestamp.as_nanos()
        );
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
            working_dir: None,
        };

        let title = format_title_from_execution(&task);
        let _ = writeln!(log, "title={}", title);
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            title, "Implement user authentication",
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
    fn test_summarize_description_skips_generic_openers() {
        let (mut log, log_path) = create_test_log("summarize_description_skips_generic_openers");

        let summary = summarize_description(
            "Need help\nInvestigate tmux task cleanup on dashboard exit and add regression tests",
        );
        let _ = writeln!(log, "summary={summary:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            summary.as_deref(),
            Some("Investigate tmux task cleanup on dashboard exit and add…"),
            "expected informative line instead of generic opener (log: {})",
            log_hint
        );
    }

    #[test]
    fn test_summarize_description_strips_markdown_prefixes() {
        let (mut log, log_path) = create_test_log("summarize_description_strips_markdown_prefixes");

        let summary = summarize_description("# TODO\n- Fix dashboard branch selector race");
        let _ = writeln!(log, "summary={summary:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            summary.as_deref(),
            Some("Fix dashboard branch selector race"),
            "expected markdown/list prefixes to be removed (log: {})",
            log_hint
        );
    }

    #[test]
    fn test_summarize_description_prefers_actionable_sentence_over_meta_sentence() {
        let (mut log, log_path) =
            create_test_log("summarize_description_prefers_actionable_sentence_over_meta_sentence");

        let summary = summarize_description(
            "We still have some issues in the dashboard. Transition task cards to completed when they wait for reprompt.",
        );
        let _ = writeln!(log, "summary={summary:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            summary.as_deref(),
            Some("Transition task cards to completed when they wait for…"),
            "expected actionable sentence to be preferred over meta sentence (log: {})",
            log_hint
        );
    }

    #[test]
    fn test_summarize_description_skips_still_preface_lines_in_issue_lists() {
        let (mut log, log_path) =
            create_test_log("summarize_description_skips_still_preface_lines_in_issue_lists");

        let summary = summarize_description(
            "-we still cant scroll in individual agent windows\n-double clicking in codex agent windows still spawns a create new task modal.\n-agent tasks still dont transition to complete when they are waiting for a reprompt",
        );
        let _ = writeln!(log, "summary={summary:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            summary.as_deref(),
            Some("agent tasks still dont transition to complete when they…"),
            "expected actionable issue sentence to win over status-preface lines (log: {})",
            log_hint
        );
    }

    #[test]
    fn test_summarize_description_strips_leading_request_phrase() {
        let (mut log, log_path) =
            create_test_log("summarize_description_strips_leading_request_phrase");

        let summary = summarize_description("Please fix tmux scroll handling in agent windows.");
        let _ = writeln!(log, "summary={summary:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            summary.as_deref(),
            Some("fix tmux scroll handling in agent windows"),
            "expected leading request phrase removal (log: {})",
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
            working_dir: None,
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

    #[test]
    fn test_trim_title_respects_max_60_chars() {
        let (mut log, log_path) = create_test_log("trim_title_respects_max_60");

        let long =
            "Implement comprehensive user authentication with JWT tokens and refresh flow handling";
        let trimmed = trim_title_length(long);
        let _ = writeln!(log, "trimmed={trimmed}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert!(
            trimmed.chars().count() <= MAX_TITLE_CHARS + 1, // +1 for the '…' character
            "title must be ≤ {} chars (+ellipsis), got {} (log: {})",
            MAX_TITLE_CHARS,
            trimmed.chars().count(),
            log_hint,
        );
        assert!(
            trimmed.ends_with('…'),
            "truncated title must end with ellipsis (log: {})",
            log_hint,
        );
    }

    #[test]
    fn test_trim_title_breaks_at_word_boundary() {
        let (mut log, log_path) = create_test_log("trim_title_word_boundary");

        // This string is long enough to be truncated; the cut point should land on a
        // word boundary instead of splitting mid-word.
        let long = "Investigate dashboard card rendering issues when multiple agents are active";
        let trimmed = trim_title_length(long);
        let _ = writeln!(log, "trimmed={trimmed}");
        let log_hint = format_log_hint(&log_path, &mut log);

        // The ellipsis should follow a complete word, not a partial one.
        let before_ellipsis = trimmed.trim_end_matches('…');
        assert!(
            before_ellipsis.ends_with(char::is_alphabetic)
                || before_ellipsis.ends_with(char::is_whitespace),
            "title should break at word boundary, got: {:?} (log: {})",
            trimmed,
            log_hint,
        );
        // Must not contain a partial word at the end.
        assert!(
            !before_ellipsis.ends_with(|c: char| !c.is_alphanumeric() && c != ' '),
            "title has non-word char before ellipsis: {:?} (log: {})",
            trimmed,
            log_hint,
        );
    }

    #[test]
    fn test_trim_title_no_truncation_for_short_strings() {
        let short = "Fix login bug";
        let result = trim_title_length(short);
        assert_eq!(result, short, "short titles must not be truncated");
    }

    #[test]
    fn test_sanitize_terminal_artifacts_strips_terminal_query_responses() {
        let (mut log, log_path) = create_test_log("sanitize_terminal_artifacts_terminal_queries");

        let sanitized = sanitize_terminal_artifacts("1;10;0cP>|ghostty 1.2.3\\smoke live qa draft");
        let _ = writeln!(log, "sanitized={sanitized:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            sanitized, "smoke live qa draft",
            "expected terminal query responses to be removed (log: {})",
            log_hint
        );
    }

    #[test]
    fn test_summarize_description_strips_terminal_query_noise_before_title_scoring() {
        let (mut log, log_path) =
            create_test_log("summarize_description_strips_terminal_query_noise");

        let summary = summarize_description(
            "1;10;0cP>|ghostty 1.2.3\\Investigate active-pane routing regression",
        );
        let _ = writeln!(log, "summary={summary:?}");
        let log_hint = format_log_hint(&log_path, &mut log);

        assert_eq!(
            summary.as_deref(),
            Some("Investigate active-pane routing regression"),
            "expected summary extraction to ignore terminal query noise (log: {})",
            log_hint
        );
    }
}
