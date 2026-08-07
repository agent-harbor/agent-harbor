// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Browser TUI
//!
//! A terminal user interface for discovering, viewing, and exporting coding agent
//! session files from their standard locations on the filesystem.
//!
//! # Supported Agents
//!
//! - Claude Code: `~/.claude/projects/<encoded-path>/<session-id>.jsonl`
//! - Codex: `~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl`
//! - Goose: `~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl`
//! - OpenCode: `~/.local/share/opencode/sessions/<session-id>.json` (legacy)
//!   or `~/.local/share/opencode/storage/session/{projectID}/ses_*.json` (v1.1.x)
//!
//! # Usage
//!
//! ```bash
//! just run-session-browser
//! ```
//!
//! # Keybindings
//!
//! ## Session List
//! - `j`/`Down`: Move selection down
//! - `k`/`Up`: Move selection up
//! - `Enter`: Select session and view transcript
//! - `/`: Filter sessions by metadata
//! - `S` (Shift+S): Search across all session files on disk
//! - `s`: Save current session to file
//! - `r`: Refresh session list
//! - `Tab`: Switch focus to transcript
//! - `q`/`Esc`: Quit
//!
//! ## Transcript View
//! - `j`/`Down`: Scroll down
//! - `k`/`Up`: Scroll up
//! - `J`/`PageDown`: Scroll down fast
//! - `K`/`PageUp`: Scroll up fast
//! - `g`/`Home`: Scroll to top
//! - `G`/`End`: Scroll to bottom
//! - `/`: Search within transcript (with highlighting)
//! - `n`: Jump to next match
//! - `p`: Jump to previous match
//! - `Tab`: Switch focus to session list
//!
//! ## Disk Search Results
//! - `j`/`Down`: Navigate results
//! - `k`/`Up`: Navigate results
//! - `Enter`: Open selected session
//! - `Esc`: Return to session list

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

// Note: We use ah_core::observed_events::AgentType directly rather than the session
// watcher types, since we're doing our own parsing for human-readable output.
use ah_core::observed_events::AgentType;
use anyhow::{Context, Result};
use chrono::{DateTime, Local, Utc};
use crossterm::ExecutableCommand;
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use serde::Deserialize;

// ============================================================================
// Utilities
// ============================================================================

/// Safely truncate a string from the beginning at a character boundary.
///
/// Returns a string slice that is at most `max_bytes` bytes long, but always
/// ends at a valid UTF-8 character boundary.
fn truncate_str_start(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }

    // Find the last valid character boundary at or before max_bytes
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }

    &s[..end]
}

/// Safely truncate a string from the end at a character boundary.
///
/// Returns a string slice of at most `max_bytes` bytes from the end of the string,
/// but always starts at a valid UTF-8 character boundary.
fn truncate_str_end(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }

    // Find the first valid character boundary at or after (len - max_bytes)
    let mut start = s.len().saturating_sub(max_bytes);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }

    &s[start..]
}

/// Extract a context snippet around the first match of a query in a line.
///
/// Returns a trimmed snippet with at most `max_context` characters around the match,
/// with ellipsis indicators if truncated.
fn extract_search_context(line: &str, query_lower: &str) -> String {
    let max_context = 80;
    let line_lower = line.to_lowercase();

    // Find the first match position
    if let Some(match_pos) = line_lower.find(query_lower) {
        // Calculate window around the match
        let start = match_pos.saturating_sub(max_context / 2);
        let end = (match_pos + query_lower.len() + max_context / 2).min(line.len());

        // Adjust to character boundaries
        let mut adjusted_start = start;
        while adjusted_start > 0 && !line.is_char_boundary(adjusted_start) {
            adjusted_start -= 1;
        }

        let mut adjusted_end = end;
        while adjusted_end < line.len() && !line.is_char_boundary(adjusted_end) {
            adjusted_end += 1;
        }

        let snippet = &line[adjusted_start..adjusted_end];
        let prefix = if adjusted_start > 0 { "..." } else { "" };
        let suffix = if adjusted_end < line.len() { "..." } else { "" };

        format!("{}{}{}", prefix, snippet.trim(), suffix)
    } else {
        // Fallback: just return truncated line
        truncate_str_start(line.trim(), max_context).to_string()
    }
}

// ============================================================================
// Session Discovery
// ============================================================================

/// Metadata about a discovered session file.
#[derive(Debug, Clone)]
struct DiscoveredSession {
    /// Path to the session file
    path: PathBuf,
    /// Inferred agent type based on file path
    agent_type: AgentType,
    /// File modification time (used for sorting)
    modified: SystemTime,
    /// Human-readable size
    size_bytes: u64,
    /// Extracted project name or identifier (if available)
    project_hint: Option<String>,
}

impl DiscoveredSession {
    /// Create a display label for the session list.
    fn display_label(&self) -> String {
        let agent_name = match &self.agent_type {
            AgentType::ClaudeCode => "Claude",
            AgentType::Codex => "Codex",
            AgentType::Goose => "Goose",
            AgentType::OpenCode => "OpenCode",
            AgentType::Unknown(name) => name,
            _ => "Unknown",
        };

        let modified: DateTime<Local> = self.modified.into();
        let date_str = modified.format("%Y-%m-%d %H:%M").to_string();

        let size_str = format_size(self.size_bytes);

        if let Some(ref project) = self.project_hint {
            // Truncate project name if too long (show end of path)
            let project_display = if project.len() > 30 {
                format!("...{}", truncate_str_end(project, 27))
            } else {
                project.clone()
            };
            format!(
                "[{}] {} ({}) - {}",
                agent_name, date_str, size_str, project_display
            )
        } else {
            format!("[{}] {} ({})", agent_name, date_str, size_str)
        }
    }
}

/// Format bytes into human-readable size.
fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;

    if bytes >= MB {
        format!("{:.1}MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1}KB", bytes as f64 / KB as f64)
    } else {
        format!("{}B", bytes)
    }
}

/// Discover all session files from known agent locations.
fn discover_sessions() -> Vec<DiscoveredSession> {
    let mut sessions = Vec::new();

    // Get home directory
    let Some(home_dir) = dirs::home_dir() else {
        tracing::warn!("Could not determine home directory");
        return sessions;
    };

    // Claude Code: ~/.claude/projects/*/
    let claude_projects_dir = home_dir.join(".claude").join("projects");
    if claude_projects_dir.exists() {
        discover_claude_sessions(&claude_projects_dir, &mut sessions);
    }

    // Codex: ~/.codex/sessions/YYYY/MM/DD/
    let codex_sessions_dir = home_dir.join(".codex").join("sessions");
    if codex_sessions_dir.exists() {
        discover_codex_sessions(&codex_sessions_dir, &mut sessions);
    }

    // Goose: platform-specific (`~/.local/share/goose/sessions` on unix,
    // `%APPDATA%\Block\goose\data\sessions` on Windows) — see
    // `ah_core::agent_paths` for goose's own `etcetera` resolution.
    let goose_sessions_dir = ah_core::agent_paths::goose_sessions_dir(&home_dir);
    if goose_sessions_dir.exists() {
        discover_goose_sessions(&goose_sessions_dir, &mut sessions);
    }

    // OpenCode (legacy): ~/.local/share/opencode/sessions/
    let opencode_sessions_dir =
        home_dir.join(".local").join("share").join("opencode").join("sessions");
    if opencode_sessions_dir.exists() {
        discover_opencode_legacy_sessions(&opencode_sessions_dir, &mut sessions);
    }

    // OpenCode (v1.1.x): ~/.local/share/opencode/storage/session/
    let opencode_storage_dir = home_dir
        .join(".local")
        .join("share")
        .join("opencode")
        .join("storage")
        .join("session");
    if opencode_storage_dir.exists() {
        discover_opencode_v11_sessions(&opencode_storage_dir, &mut sessions);
    }

    // Sort by modification time (newest first)
    sessions.sort_by(|a, b| b.modified.cmp(&a.modified));

    sessions
}

/// Discover Claude Code session files.
/// Path pattern: ~/.claude/projects/<encoded-path>/<session-id>.jsonl
fn discover_claude_sessions(projects_dir: &Path, sessions: &mut Vec<DiscoveredSession>) {
    let Ok(entries) = fs::read_dir(projects_dir) else {
        return;
    };

    for entry in entries.flatten() {
        let project_dir = entry.path();
        if !project_dir.is_dir() {
            continue;
        }

        // Extract project hint from encoded directory name
        // e.g., "-home-user-project" -> "/home/user/project"
        let project_hint =
            project_dir.file_name().and_then(|n| n.to_str()).map(|s| s.replace('-', "/"));

        let Ok(session_files) = fs::read_dir(&project_dir) else {
            continue;
        };

        for session_entry in session_files.flatten() {
            let session_path = session_entry.path();
            if session_path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }

            if let Ok(metadata) = session_path.metadata() {
                sessions.push(DiscoveredSession {
                    path: session_path,
                    agent_type: AgentType::ClaudeCode,
                    modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    size_bytes: metadata.len(),
                    project_hint: project_hint.clone(),
                });
            }
        }
    }
}

/// Discover Codex session files.
/// Path pattern: ~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
fn discover_codex_sessions(sessions_dir: &Path, sessions: &mut Vec<DiscoveredSession>) {
    // Walk year/month/day directory structure
    let Ok(years) = fs::read_dir(sessions_dir) else {
        return;
    };

    for year_entry in years.flatten() {
        let year_dir = year_entry.path();
        if !year_dir.is_dir() {
            continue;
        }

        let Ok(months) = fs::read_dir(&year_dir) else {
            continue;
        };

        for month_entry in months.flatten() {
            let month_dir = month_entry.path();
            if !month_dir.is_dir() {
                continue;
            }

            let Ok(days) = fs::read_dir(&month_dir) else {
                continue;
            };

            for day_entry in days.flatten() {
                let day_dir = day_entry.path();
                if !day_dir.is_dir() {
                    continue;
                }

                let Ok(files) = fs::read_dir(&day_dir) else {
                    continue;
                };

                for file_entry in files.flatten() {
                    let file_path = file_entry.path();
                    if file_path.to_string_lossy().ends_with(".rollout.jsonl") {
                        if let Ok(metadata) = file_path.metadata() {
                            sessions.push(DiscoveredSession {
                                path: file_path,
                                agent_type: AgentType::Codex,
                                modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                                size_bytes: metadata.len(),
                                project_hint: None,
                            });
                        }
                    }
                }
            }
        }
    }
}

/// Discover Goose session files.
/// Path pattern: ~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
fn discover_goose_sessions(sessions_dir: &Path, sessions: &mut Vec<DiscoveredSession>) {
    let Ok(entries) = fs::read_dir(sessions_dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
            if let Ok(metadata) = path.metadata() {
                sessions.push(DiscoveredSession {
                    path,
                    agent_type: AgentType::Goose,
                    modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    size_bytes: metadata.len(),
                    project_hint: None,
                });
            }
        }
    }
}

/// Discover OpenCode legacy session files.
/// Path pattern: ~/.local/share/opencode/sessions/<session-id>.json
fn discover_opencode_legacy_sessions(sessions_dir: &Path, sessions: &mut Vec<DiscoveredSession>) {
    let Ok(entries) = fs::read_dir(sessions_dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            if let Ok(metadata) = path.metadata() {
                sessions.push(DiscoveredSession {
                    path,
                    agent_type: AgentType::OpenCode,
                    modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    size_bytes: metadata.len(),
                    project_hint: None,
                });
            }
        }
    }
}

/// Discover OpenCode v1.1.x session files.
/// Path pattern: ~/.local/share/opencode/storage/session/{projectID}/ses_*.json
fn discover_opencode_v11_sessions(storage_dir: &Path, sessions: &mut Vec<DiscoveredSession>) {
    let Ok(project_dirs) = fs::read_dir(storage_dir) else {
        return;
    };

    for project_entry in project_dirs.flatten() {
        let project_dir = project_entry.path();
        if !project_dir.is_dir() {
            continue;
        }

        let project_hint = project_dir.file_name().and_then(|n| n.to_str()).map(|s| s.to_string());

        let Ok(files) = fs::read_dir(&project_dir) else {
            continue;
        };

        for file_entry in files.flatten() {
            let path = file_entry.path();
            let filename = path.file_name().and_then(|n| n.to_str()).unwrap_or("");

            if filename.starts_with("ses_") && filename.ends_with(".json") {
                if let Ok(metadata) = path.metadata() {
                    sessions.push(DiscoveredSession {
                        path,
                        agent_type: AgentType::OpenCode,
                        modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        size_bytes: metadata.len(),
                        project_hint: project_hint.clone(),
                    });
                }
            }
        }
    }
}

// ============================================================================
// Session Parsing
// ============================================================================

/// A parsed transcript entry for display.
#[derive(Debug, Clone)]
struct TranscriptEntry {
    /// Role (user/assistant/tool)
    role: String,
    /// Content to display
    content: String,
    /// Optional timestamp
    timestamp: Option<DateTime<Utc>>,
}

/// Parse a session file into human-readable transcript entries.
fn parse_session_transcript(session: &DiscoveredSession) -> Result<Vec<TranscriptEntry>> {
    match &session.agent_type {
        AgentType::ClaudeCode => parse_claude_code_session(&session.path),
        AgentType::Codex => parse_codex_session(&session.path),
        AgentType::Goose => parse_goose_session(&session.path),
        AgentType::OpenCode => parse_opencode_session(&session.path),
        _ => Ok(vec![TranscriptEntry {
            role: "system".to_string(),
            content: "Unsupported session format".to_string(),
            timestamp: None,
        }]),
    }
}

/// Parse Claude Code session file (JSONL format).
fn parse_claude_code_session(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let file = File::open(path).context("Failed to open session file")?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();

    for line in reader.lines() {
        let line = line.context("Failed to read line")?;
        if line.trim().is_empty() {
            continue;
        }

        // Parse Claude session entry
        if let Ok(entry) = serde_json::from_str::<ClaudeSessionEntryMinimal>(&line) {
            let timestamp = entry.timestamp.and_then(|ts| {
                DateTime::parse_from_rfc3339(&ts).ok().map(|dt| dt.with_timezone(&Utc))
            });

            match entry.entry_type.as_str() {
                "user" => {
                    let content = extract_claude_content(&entry.message);
                    if !content.is_empty() {
                        entries.push(TranscriptEntry {
                            role: "user".to_string(),
                            content,
                            timestamp,
                        });
                    }
                }
                "assistant" => {
                    let content = extract_claude_content(&entry.message);
                    if !content.is_empty() {
                        entries.push(TranscriptEntry {
                            role: "assistant".to_string(),
                            content,
                            timestamp,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    Ok(entries)
}

/// Minimal Claude session entry for parsing.
#[derive(Debug, Deserialize)]
struct ClaudeSessionEntryMinimal {
    #[serde(rename = "type")]
    entry_type: String,
    message: serde_json::Value,
    timestamp: Option<String>,
}

/// Extract text content from Claude message.
fn extract_claude_content(message: &serde_json::Value) -> String {
    // Handle string content directly
    if let Some(content) = message.get("content") {
        if let Some(text) = content.as_str() {
            return text.to_string();
        }

        // Handle content blocks array
        if let Some(blocks) = content.as_array() {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(block_type) = block.get("type").and_then(|t| t.as_str()) {
                    match block_type {
                        "text" => {
                            if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                                parts.push(text.to_string());
                            }
                        }
                        "tool_use" => {
                            let tool_name =
                                block.get("name").and_then(|n| n.as_str()).unwrap_or("unknown");
                            let input =
                                block.get("input").cloned().unwrap_or(serde_json::Value::Null);
                            parts.push(format!(
                                "[Tool: {}]\n{}",
                                tool_name,
                                format_json_compact(&input)
                            ));
                        }
                        "tool_result" => {
                            let tool_id =
                                block.get("tool_use_id").and_then(|id| id.as_str()).unwrap_or("?");
                            let result =
                                block.get("content").and_then(|c| c.as_str()).unwrap_or("");
                            // Truncate long tool results (using safe UTF-8 truncation)
                            let result_display = if result.len() > 500 {
                                format!(
                                    "{}...[truncated, {} bytes total]",
                                    truncate_str_start(result, 500),
                                    result.len()
                                )
                            } else {
                                result.to_string()
                            };
                            parts.push(format!("[Tool Result: {}]\n{}", tool_id, result_display));
                        }
                        _ => {}
                    }
                }
            }
            return parts.join("\n");
        }
    }

    String::new()
}

/// Parse Codex session file (rollout JSONL format).
fn parse_codex_session(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let file = File::open(path).context("Failed to open session file")?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();

    for (idx, line) in reader.lines().enumerate() {
        let line = line.context("Failed to read line")?;
        if line.trim().is_empty() {
            continue;
        }

        // First line is typically the session header
        if idx == 0 {
            if let Ok(header) = serde_json::from_str::<serde_json::Value>(&line) {
                if header.get("session_id").is_some() {
                    let cwd = header.get("cwd").and_then(|c| c.as_str()).unwrap_or("unknown");
                    entries.push(TranscriptEntry {
                        role: "system".to_string(),
                        content: format!("Session started in: {}", cwd),
                        timestamp: None,
                    });
                    continue;
                }
            }
        }

        // Parse rollout items
        if let Ok(item) = serde_json::from_str::<serde_json::Value>(&line) {
            if let Some(item_type) = item.get("type").and_then(|t| t.as_str()) {
                match item_type {
                    "message" => {
                        let role = item.get("role").and_then(|r| r.as_str()).unwrap_or("unknown");
                        let content = item.get("content").and_then(|c| c.as_str()).unwrap_or("");
                        if !content.is_empty() {
                            entries.push(TranscriptEntry {
                                role: role.to_string(),
                                content: content.to_string(),
                                timestamp: None,
                            });
                        }
                    }
                    "local_shell_call" | "function_call" => {
                        let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("unknown");
                        let args =
                            item.get("arguments").cloned().unwrap_or(serde_json::Value::Null);
                        entries.push(TranscriptEntry {
                            role: "tool".to_string(),
                            content: format!("[{}]\n{}", name, format_json_compact(&args)),
                            timestamp: None,
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(entries)
}

/// Parse Goose session file (JSONL format).
fn parse_goose_session(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let file = File::open(path).context("Failed to open session file")?;
    let reader = BufReader::new(file);
    let mut entries = Vec::new();

    for (idx, line) in reader.lines().enumerate() {
        let line = line.context("Failed to read line")?;
        if line.trim().is_empty() {
            continue;
        }

        // First line is typically the session header
        if idx == 0 {
            if let Ok(header) = serde_json::from_str::<serde_json::Value>(&line) {
                if header.get("session_id").is_some() {
                    let cwd =
                        header.get("working_dir").and_then(|c| c.as_str()).unwrap_or("unknown");
                    entries.push(TranscriptEntry {
                        role: "system".to_string(),
                        content: format!("Goose session in: {}", cwd),
                        timestamp: None,
                    });
                    continue;
                }
            }
        }

        // Parse message entries
        if let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("unknown");

            let timestamp = msg.get("created").and_then(|ts| ts.as_str()).and_then(|ts| {
                DateTime::parse_from_rfc3339(ts).ok().map(|dt| dt.with_timezone(&Utc))
            });

            // Extract content from content blocks
            if let Some(content_blocks) = msg.get("content").and_then(|c| c.as_array()) {
                for block in content_blocks {
                    if let Some(block_type) = block.get("type").and_then(|t| t.as_str()) {
                        match block_type {
                            "text" => {
                                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                                    entries.push(TranscriptEntry {
                                        role: role.to_string(),
                                        content: text.to_string(),
                                        timestamp,
                                    });
                                }
                            }
                            "toolRequest" => {
                                let tool = block
                                    .get("toolRequest")
                                    .and_then(|tr| tr.get("name"))
                                    .and_then(|n| n.as_str())
                                    .unwrap_or("unknown");
                                entries.push(TranscriptEntry {
                                    role: "tool".to_string(),
                                    content: format!("[Tool Request: {}]", tool),
                                    timestamp,
                                });
                            }
                            "toolResponse" => {
                                let result = block
                                    .get("toolResponse")
                                    .and_then(|tr| tr.get("result"))
                                    .and_then(|r| r.as_str())
                                    .unwrap_or("");
                                let result_display = if result.len() > 500 {
                                    format!("{}...[truncated]", truncate_str_start(result, 500))
                                } else {
                                    result.to_string()
                                };
                                entries.push(TranscriptEntry {
                                    role: "tool".to_string(),
                                    content: format!("[Tool Response]\n{}", result_display),
                                    timestamp,
                                });
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    Ok(entries)
}

/// Parse OpenCode session file (JSON format).
fn parse_opencode_session(path: &Path) -> Result<Vec<TranscriptEntry>> {
    let content = fs::read_to_string(path).context("Failed to read session file")?;
    let session: serde_json::Value =
        serde_json::from_str(&content).context("Failed to parse JSON")?;
    let mut entries = Vec::new();

    // Handle both legacy and v1.1.x formats
    if let Some(messages) = session.get("messages").and_then(|m| m.as_array()) {
        for msg in messages {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("unknown");

            // Handle content (string or array)
            let content_val = msg.get("content");
            let content_text = if let Some(text) = content_val.and_then(|c| c.as_str()) {
                text.to_string()
            } else if let Some(blocks) = content_val.and_then(|c| c.as_array()) {
                blocks
                    .iter()
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                String::new()
            };

            if !content_text.is_empty() {
                entries.push(TranscriptEntry {
                    role: role.to_string(),
                    content: content_text,
                    timestamp: None,
                });
            }

            // Handle tool calls
            if let Some(tool_calls) = msg.get("tool_calls").and_then(|tc| tc.as_array()) {
                for call in tool_calls {
                    let name = call
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|n| n.as_str())
                        .unwrap_or("unknown");
                    entries.push(TranscriptEntry {
                        role: "tool".to_string(),
                        content: format!("[Tool Call: {}]", name),
                        timestamp: None,
                    });
                }
            }
        }
    }

    Ok(entries)
}

/// Format JSON value compactly for display.
fn format_json_compact(value: &serde_json::Value) -> String {
    match serde_json::to_string_pretty(value) {
        Ok(s) => {
            // Limit to first 20 lines
            let lines: Vec<&str> = s.lines().take(20).collect();
            if s.lines().count() > 20 {
                format!("{}...[truncated]", lines.join("\n"))
            } else {
                lines.join("\n")
            }
        }
        Err(_) => value.to_string(),
    }
}

// ============================================================================
// TUI Application State
// ============================================================================

/// Focus state for the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    SessionList,
    Transcript,
    Search,            // Searching/filtering session list
    TranscriptSearch,  // Searching within transcript
    DiskSearch,        // Searching content across all sessions on disk
    DiskSearchResults, // Viewing disk search results
}

/// A search result from disk-wide content search.
/// Represents a session that contains at least one match.
#[derive(Debug, Clone)]
struct DiskSearchResult {
    /// The session that contains matches
    session_idx: usize,
    /// Number of matches found in this session
    match_count: usize,
    /// Context around the first match (snippet)
    first_match_context: String,
}

/// Application state.
struct App {
    /// Discovered sessions (all)
    sessions: Vec<DiscoveredSession>,
    /// Indices of sessions that match the current search filter
    filtered_indices: Vec<usize>,
    /// Selected index within the filtered list
    session_list_state: ListState,
    /// Parsed transcript for the selected session
    transcript: Vec<TranscriptEntry>,
    /// Scroll offset for the transcript view
    transcript_scroll: usize,
    /// Current focus
    focus: Focus,
    /// Previous focus (to restore after search)
    previous_focus: Focus,
    /// Search query string (for session list filtering)
    search_query: String,
    /// Transcript search query (for highlighting in transcript)
    transcript_search: String,
    /// Disk search query (for searching across all sessions)
    disk_search_query: String,
    /// Disk search results
    disk_search_results: Vec<DiskSearchResult>,
    /// Selected index in disk search results
    disk_search_results_state: ListState,
    /// Whether disk search is in progress
    disk_search_in_progress: bool,
    /// Status message to display
    status_message: Option<String>,
    /// Whether the app should quit
    should_quit: bool,
}

impl App {
    fn new() -> Self {
        let sessions = discover_sessions();
        let filtered_indices: Vec<usize> = (0..sessions.len()).collect();
        let mut session_list_state = ListState::default();
        if !filtered_indices.is_empty() {
            session_list_state.select(Some(0));
        }

        let mut app = App {
            sessions,
            filtered_indices,
            session_list_state,
            transcript: Vec::new(),
            transcript_scroll: 0,
            focus: Focus::SessionList,
            previous_focus: Focus::SessionList,
            search_query: String::new(),
            transcript_search: String::new(),
            disk_search_query: String::new(),
            disk_search_results: Vec::new(),
            disk_search_results_state: ListState::default(),
            disk_search_in_progress: false,
            status_message: None,
            should_quit: false,
        };

        // Load first session if available
        app.load_selected_session();
        app
    }

    fn refresh_sessions(&mut self) {
        self.sessions = discover_sessions();
        self.apply_filter();
        if self.filtered_indices.is_empty() {
            self.session_list_state.select(None);
            self.transcript.clear();
        } else {
            self.session_list_state.select(Some(0));
            self.load_selected_session();
        }
        self.status_message = Some(format!("Found {} sessions", self.sessions.len()));
    }

    /// Apply the current search filter to the session list.
    fn apply_filter(&mut self) {
        if self.search_query.is_empty() {
            // No filter - show all sessions
            self.filtered_indices = (0..self.sessions.len()).collect();
        } else {
            let query_lower = self.search_query.to_lowercase();
            self.filtered_indices = self
                .sessions
                .iter()
                .enumerate()
                .filter(|(_, session)| {
                    let label = session.display_label().to_lowercase();
                    label.contains(&query_lower)
                })
                .map(|(idx, _)| idx)
                .collect();
        }

        // Reset selection
        if self.filtered_indices.is_empty() {
            self.session_list_state.select(None);
        } else {
            self.session_list_state.select(Some(0));
        }
    }

    /// Get the actual session index for the currently selected filtered item.
    fn selected_session_index(&self) -> Option<usize> {
        self.session_list_state
            .selected()
            .and_then(|filtered_idx| self.filtered_indices.get(filtered_idx).copied())
    }

    fn load_selected_session(&mut self) {
        self.transcript.clear();
        self.transcript_scroll = 0;

        if let Some(session_idx) = self.selected_session_index() {
            if let Some(session) = self.sessions.get(session_idx) {
                match parse_session_transcript(session) {
                    Ok(entries) => {
                        self.transcript = entries;
                        self.status_message =
                            Some(format!("Loaded session: {} entries", self.transcript.len()));
                    }
                    Err(e) => {
                        self.status_message = Some(format!("Error loading session: {}", e));
                        self.transcript.push(TranscriptEntry {
                            role: "error".to_string(),
                            content: format!("Failed to parse session: {}", e),
                            timestamp: None,
                        });
                    }
                }
            }
        }
    }

    fn select_next_session(&mut self) {
        if self.filtered_indices.is_empty() {
            return;
        }

        let current = self.session_list_state.selected().unwrap_or(0);
        let next = if current >= self.filtered_indices.len() - 1 {
            0
        } else {
            current + 1
        };
        self.session_list_state.select(Some(next));
        self.load_selected_session();
    }

    fn select_previous_session(&mut self) {
        if self.filtered_indices.is_empty() {
            return;
        }

        let current = self.session_list_state.selected().unwrap_or(0);
        let prev = if current == 0 {
            self.filtered_indices.len() - 1
        } else {
            current - 1
        };
        self.session_list_state.select(Some(prev));
        self.load_selected_session();
    }

    fn scroll_transcript_down(&mut self, amount: usize) {
        self.transcript_scroll = self.transcript_scroll.saturating_add(amount);
    }

    fn scroll_transcript_up(&mut self, amount: usize) {
        self.transcript_scroll = self.transcript_scroll.saturating_sub(amount);
    }

    fn scroll_transcript_to_top(&mut self) {
        self.transcript_scroll = 0;
    }

    fn scroll_transcript_to_bottom(&mut self) {
        // Estimate total lines (rough, actual calculation would need area width)
        let total_lines: usize =
            self.transcript.iter().map(|e| e.content.lines().count() + 2).sum();
        self.transcript_scroll = total_lines.saturating_sub(10);
    }

    /// Find all line numbers that contain the current search term.
    /// Returns a vector of line indices (0-based) in the flattened transcript.
    fn find_match_lines(&self) -> Vec<usize> {
        if self.transcript_search.is_empty() {
            return Vec::new();
        }

        let query_lower = self.transcript_search.to_lowercase();
        let mut match_lines = Vec::new();
        let mut line_idx = 0;

        for entry in &self.transcript {
            // Skip the header line (role line)
            line_idx += 1;

            // Check each content line
            for content_line in entry.content.lines() {
                if content_line.to_lowercase().contains(&query_lower) {
                    match_lines.push(line_idx);
                }
                line_idx += 1;
            }

            // Account for separator line
            line_idx += 1;
        }

        match_lines
    }

    /// Navigate to the next match in the transcript.
    fn goto_next_match(&mut self) {
        let match_lines = self.find_match_lines();
        if match_lines.is_empty() {
            self.status_message = Some("No matches to navigate".to_string());
            return;
        }

        // Find the first match after current scroll position
        let current = self.transcript_scroll;
        let next_match = match_lines
            .iter()
            .find(|&&line| line > current)
            .or_else(|| match_lines.first()) // Wrap around to first match
            .copied();

        if let Some(line) = next_match {
            self.transcript_scroll = line;
            let pos = match_lines.iter().position(|&l| l == line).unwrap_or(0) + 1;
            self.status_message = Some(format!("Match {}/{}", pos, match_lines.len()));
        }
    }

    /// Navigate to the previous match in the transcript.
    fn goto_prev_match(&mut self) {
        let match_lines = self.find_match_lines();
        if match_lines.is_empty() {
            self.status_message = Some("No matches to navigate".to_string());
            return;
        }

        // Find the last match before current scroll position
        let current = self.transcript_scroll;
        let prev_match = match_lines
            .iter()
            .rev()
            .find(|&&line| line < current)
            .or_else(|| match_lines.last()) // Wrap around to last match
            .copied();

        if let Some(line) = prev_match {
            self.transcript_scroll = line;
            let pos = match_lines.iter().position(|&l| l == line).unwrap_or(0) + 1;
            self.status_message = Some(format!("Match {}/{}", pos, match_lines.len()));
        }
    }

    fn toggle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::SessionList => Focus::Transcript,
            Focus::Transcript => Focus::SessionList,
            Focus::Search => Focus::Search, // Don't toggle while searching
            Focus::TranscriptSearch => Focus::TranscriptSearch, // Don't toggle while searching
            Focus::DiskSearch => Focus::DiskSearch, // Don't toggle while searching
            Focus::DiskSearchResults => Focus::SessionList, // Return to session list
        };
    }

    /// Enter search mode.
    fn enter_search(&mut self) {
        self.previous_focus = self.focus;
        self.focus = Focus::Search;
        self.search_query.clear();
    }

    /// Cancel search and restore previous focus.
    fn cancel_search(&mut self) {
        self.focus = self.previous_focus;
        self.search_query.clear();
        self.apply_filter(); // Reset to show all sessions
    }

    /// Confirm search and return to session list.
    fn confirm_search(&mut self) {
        self.focus = Focus::SessionList;
        self.apply_filter();
        self.load_selected_session();
        let count = self.filtered_indices.len();
        self.status_message = Some(format!("Found {} matching sessions", count));
    }

    /// Handle a character input during search.
    fn handle_search_char(&mut self, c: char) {
        self.search_query.push(c);
        self.apply_filter();
    }

    /// Handle backspace during search.
    fn handle_search_backspace(&mut self) {
        self.search_query.pop();
        self.apply_filter();
    }

    /// Enter transcript search mode.
    fn enter_transcript_search(&mut self) {
        self.previous_focus = self.focus;
        self.focus = Focus::TranscriptSearch;
        self.transcript_search.clear();
    }

    /// Cancel transcript search.
    fn cancel_transcript_search(&mut self) {
        self.focus = Focus::Transcript;
        self.transcript_search.clear();
    }

    /// Confirm transcript search.
    fn confirm_transcript_search(&mut self) {
        self.focus = Focus::Transcript;
        // Keep the search query for highlighting
        if !self.transcript_search.is_empty() {
            // Count matches
            let query_lower = self.transcript_search.to_lowercase();
            let match_count: usize = self
                .transcript
                .iter()
                .map(|e| e.content.to_lowercase().matches(&query_lower).count())
                .sum();
            self.status_message = Some(format!("Found {} matches", match_count));
        }
    }

    /// Handle character input during transcript search.
    fn handle_transcript_search_char(&mut self, c: char) {
        self.transcript_search.push(c);
    }

    /// Handle backspace during transcript search.
    fn handle_transcript_search_backspace(&mut self) {
        self.transcript_search.pop();
    }

    /// Enter disk-wide search mode.
    fn enter_disk_search(&mut self) {
        self.previous_focus = self.focus;
        self.focus = Focus::DiskSearch;
        self.disk_search_query.clear();
        self.disk_search_results.clear();
        self.disk_search_results_state.select(None);
    }

    /// Cancel disk search and restore previous focus.
    fn cancel_disk_search(&mut self) {
        self.focus = self.previous_focus;
        self.disk_search_query.clear();
        self.disk_search_results.clear();
        self.disk_search_in_progress = false;
    }

    /// Execute the disk-wide search.
    /// Searches through all session files on disk for the query string.
    /// Results are aggregated per session (one entry per session with match count).
    fn execute_disk_search(&mut self) {
        if self.disk_search_query.is_empty() {
            self.status_message = Some("Search query cannot be empty".to_string());
            self.focus = Focus::SessionList;
            return;
        }

        self.disk_search_in_progress = true;
        self.disk_search_results.clear();

        let query_lower = self.disk_search_query.to_lowercase();
        let max_sessions = 100; // Limit to sessions with matches
        let mut total_matches = 0usize;

        // Search through all sessions, aggregating matches per session
        for (session_idx, session) in self.sessions.iter().enumerate() {
            if self.disk_search_results.len() >= max_sessions {
                break;
            }

            // Read the file and count matches
            if let Ok(file) = File::open(&session.path) {
                let reader = BufReader::new(file);
                let mut match_count = 0usize;
                let mut first_match_context: Option<String> = None;

                for line in reader.lines().map_while(Result::ok) {
                    let line_lower = line.to_lowercase();
                    // Count all occurrences in this line
                    let line_matches = line_lower.matches(&query_lower).count();
                    if line_matches > 0 {
                        match_count += line_matches;
                        // Capture context from the first match
                        if first_match_context.is_none() {
                            first_match_context = Some(extract_search_context(&line, &query_lower));
                        }
                    }
                }

                // Only add sessions that have at least one match
                if match_count > 0 {
                    total_matches += match_count;
                    self.disk_search_results.push(DiskSearchResult {
                        session_idx,
                        match_count,
                        first_match_context: first_match_context.unwrap_or_default(),
                    });
                }
            }
        }

        self.disk_search_in_progress = false;

        let session_count = self.disk_search_results.len();
        if session_count > 0 {
            self.disk_search_results_state.select(Some(0));
            self.focus = Focus::DiskSearchResults;
            let suffix = if session_count >= max_sessions {
                format!(" (showing first {} sessions)", max_sessions)
            } else {
                String::new()
            };
            self.status_message = Some(format!(
                "Found {} matches in {} sessions{}",
                total_matches, session_count, suffix
            ));
        } else {
            self.focus = Focus::SessionList;
            self.status_message = Some("No matches found".to_string());
        }
    }

    /// Handle character input during disk search.
    fn handle_disk_search_char(&mut self, c: char) {
        self.disk_search_query.push(c);
    }

    /// Handle backspace during disk search.
    fn handle_disk_search_backspace(&mut self) {
        self.disk_search_query.pop();
    }

    /// Select next result in disk search results.
    fn select_next_disk_result(&mut self) {
        if self.disk_search_results.is_empty() {
            return;
        }

        let current = self.disk_search_results_state.selected().unwrap_or(0);
        let next = if current >= self.disk_search_results.len() - 1 {
            0
        } else {
            current + 1
        };
        self.disk_search_results_state.select(Some(next));
    }

    /// Select previous result in disk search results.
    fn select_previous_disk_result(&mut self) {
        if self.disk_search_results.is_empty() {
            return;
        }

        let current = self.disk_search_results_state.selected().unwrap_or(0);
        let prev = if current == 0 {
            self.disk_search_results.len() - 1
        } else {
            current - 1
        };
        self.disk_search_results_state.select(Some(prev));
    }

    /// Open the session corresponding to the selected disk search result.
    fn open_disk_search_result(&mut self) {
        // Extract needed data upfront to avoid borrowing issues
        let (session_idx, match_count) = {
            let Some(result_idx) = self.disk_search_results_state.selected() else {
                return;
            };
            let Some(result) = self.disk_search_results.get(result_idx) else {
                return;
            };
            (result.session_idx, result.match_count)
        };
        let search_query = self.disk_search_query.clone();

        // Find the position in filtered_indices (reset filter first)
        self.search_query.clear();
        self.apply_filter();

        // Find and select the session in the list
        let filtered_pos = self.filtered_indices.iter().position(|&idx| idx == session_idx);
        if let Some(pos) = filtered_pos {
            self.session_list_state.select(Some(pos));
            self.load_selected_session();

            // Keep the search query for highlighting in transcript
            self.transcript_search = search_query;

            self.focus = Focus::Transcript;
            let match_word = if match_count == 1 { "match" } else { "matches" };
            self.status_message = Some(format!(
                "Loaded session with {} {} - use n/p to navigate",
                match_count, match_word
            ));
        }
    }

    fn save_current_session(&mut self) -> Result<PathBuf> {
        let Some(session_idx) = self.selected_session_index() else {
            anyhow::bail!("No session selected");
        };

        let Some(session) = self.sessions.get(session_idx) else {
            anyhow::bail!("Session not found");
        };

        // Generate output filename
        let timestamp = Local::now().format("%Y%m%d_%H%M%S");
        let agent_name = match &session.agent_type {
            AgentType::ClaudeCode => "claude",
            AgentType::Codex => "codex",
            AgentType::Goose => "goose",
            AgentType::OpenCode => "opencode",
            _ => "unknown",
        };
        let output_filename = format!("session_{}_{}.txt", agent_name, timestamp);
        let output_path = PathBuf::from(&output_filename);

        // Write transcript to file
        let mut file = File::create(&output_path)?;

        // Write header
        writeln!(file, "=")?;
        writeln!(file, "Session Transcript Export")?;
        writeln!(file, "Agent: {:?}", session.agent_type)?;
        writeln!(file, "Source: {}", session.path.display())?;
        writeln!(
            file,
            "Exported: {}",
            Local::now().format("%Y-%m-%d %H:%M:%S")
        )?;
        if let Some(ref project) = session.project_hint {
            writeln!(file, "Project: {}", project)?;
        }
        writeln!(file, "=")?;
        writeln!(file)?;

        // Write transcript entries
        for entry in &self.transcript {
            let role_header = match entry.role.as_str() {
                "user" => "## USER",
                "assistant" => "## ASSISTANT",
                "tool" => "## TOOL",
                "system" => "## SYSTEM",
                "error" => "## ERROR",
                _ => "## OTHER",
            };

            writeln!(file, "{}", role_header)?;
            if let Some(ts) = entry.timestamp {
                writeln!(file, "[{}]", ts.format("%Y-%m-%d %H:%M:%S UTC"))?;
            }
            writeln!(file)?;
            writeln!(file, "{}", entry.content)?;
            writeln!(file)?;
            writeln!(file, "---")?;
            writeln!(file)?;
        }

        Ok(output_path)
    }
}

// ============================================================================
// TUI Rendering
// ============================================================================

fn draw_ui(f: &mut ratatui::Frame, app: &mut App) {
    // Main layout: horizontal split
    let main_chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(35), Constraint::Percentage(65)])
        .split(f.area());

    // Left panel: session list or disk search results
    if app.focus == Focus::DiskSearchResults {
        draw_disk_search_results(f, app, main_chunks[0]);
    } else {
        draw_session_list(f, app, main_chunks[0]);
    }

    // Right panel: transcript + status (or disk search input)
    let right_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(3)])
        .split(main_chunks[1]);

    // Show disk search input overlay if in disk search mode
    if app.focus == Focus::DiskSearch {
        draw_disk_search_input(f, app, right_chunks[0]);
    } else {
        draw_transcript(f, app, right_chunks[0]);
    }
    draw_status_bar(f, app, right_chunks[1]);
}

fn draw_session_list(f: &mut ratatui::Frame, app: &mut App, area: Rect) {
    // Split area for search bar if in search mode
    let (list_area, search_area) = if app.focus == Focus::Search {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(3)])
            .split(area);
        (chunks[0], Some(chunks[1]))
    } else {
        (area, None)
    };

    // Build list items from filtered indices
    let items: Vec<ListItem> = app
        .filtered_indices
        .iter()
        .filter_map(|&idx| app.sessions.get(idx))
        .map(|s| ListItem::new(Line::from(s.display_label())))
        .collect();

    let border_style = if app.focus == Focus::SessionList || app.focus == Focus::Search {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let title = if app.search_query.is_empty() {
        format!(" Sessions ({}) ", app.sessions.len())
    } else {
        format!(
            " Sessions ({}/{}) ",
            app.filtered_indices.len(),
            app.sessions.len()
        )
    };

    let list = List::new(items)
        .block(Block::default().title(title).borders(Borders::ALL).border_style(border_style))
        .highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");

    f.render_stateful_widget(list, list_area, &mut app.session_list_state);

    // Draw search bar if in search mode
    if let Some(search_rect) = search_area {
        let search_text = format!("/{}", app.search_query);
        let search_style = Style::default().fg(Color::Yellow);
        let search_paragraph = Paragraph::new(search_text).style(search_style).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow))
                .title(" Search "),
        );
        f.render_widget(search_paragraph, search_rect);
    }
}

/// Highlight search matches in a line of text.
/// Returns a Line with highlighted spans for matches.
fn highlight_line(text: &str, search: &str) -> Line<'static> {
    if search.is_empty() {
        return Line::from(text.to_string());
    }

    let search_lower = search.to_lowercase();
    let text_lower = text.to_lowercase();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut last_end = 0;

    // Find all occurrences (case-insensitive)
    let mut search_start = 0;
    while let Some(pos) = text_lower[search_start..].find(&search_lower) {
        let match_start = search_start + pos;
        let match_end = match_start + search.len();

        // Add text before match
        if match_start > last_end {
            spans.push(Span::raw(text[last_end..match_start].to_string()));
        }

        // Add highlighted match (using original case from text)
        spans.push(Span::styled(
            text[match_start..match_end].to_string(),
            Style::default().bg(Color::Yellow).fg(Color::Black).add_modifier(Modifier::BOLD),
        ));

        last_end = match_end;
        search_start = match_end;
    }

    // Add remaining text after last match
    if last_end < text.len() {
        spans.push(Span::raw(text[last_end..].to_string()));
    }

    if spans.is_empty() {
        Line::from(text.to_string())
    } else {
        Line::from(spans)
    }
}

fn draw_transcript(f: &mut ratatui::Frame, app: &App, area: Rect) {
    // Clear the area first to prevent old content from bleeding through
    f.render_widget(Clear, area);

    // Split area for search bar if in transcript search mode
    let (transcript_area, search_area) = if app.focus == Focus::TranscriptSearch {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(3), Constraint::Length(3)])
            .split(area);
        (chunks[0], Some(chunks[1]))
    } else {
        (area, None)
    };

    let border_style = if app.focus == Focus::Transcript || app.focus == Focus::TranscriptSearch {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    // Build transcript lines with role coloring
    let mut lines: Vec<Line> = Vec::new();

    for entry in &app.transcript {
        // Role header with color
        let (role_text, role_color) = match entry.role.as_str() {
            "user" => ("USER", Color::Green),
            "assistant" => ("ASSISTANT", Color::Blue),
            "tool" => ("TOOL", Color::Yellow),
            "system" => ("SYSTEM", Color::Magenta),
            "error" => ("ERROR", Color::Red),
            _ => ("OTHER", Color::White),
        };

        let mut header_spans = vec![Span::styled(
            format!("[{}]", role_text),
            Style::default().fg(role_color).add_modifier(Modifier::BOLD),
        )];

        if let Some(ts) = entry.timestamp {
            header_spans.push(Span::raw(" "));
            header_spans.push(Span::styled(
                ts.format("%H:%M:%S").to_string(),
                Style::default().fg(Color::DarkGray),
            ));
        }

        lines.push(Line::from(header_spans));

        // Content lines with search highlighting
        for content_line in entry.content.lines() {
            lines.push(highlight_line(content_line, &app.transcript_search));
        }

        // Separator
        lines.push(Line::from(""));
    }

    // Apply scroll offset
    let visible_lines: Vec<Line> = lines.into_iter().skip(app.transcript_scroll).collect();

    // Build title with search info
    let title = if app.transcript_search.is_empty() {
        " Transcript ".to_string()
    } else {
        format!(" Transcript [search: {}] ", app.transcript_search)
    };

    let paragraph = Paragraph::new(visible_lines)
        .block(Block::default().title(title).borders(Borders::ALL).border_style(border_style))
        .wrap(Wrap { trim: false });

    f.render_widget(paragraph, transcript_area);

    // Draw search bar if in transcript search mode
    if let Some(search_rect) = search_area {
        let search_text = format!("/{}", app.transcript_search);
        let search_style = Style::default().fg(Color::Yellow);
        let search_paragraph = Paragraph::new(search_text).style(search_style).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow))
                .title(" Search Transcript "),
        );
        f.render_widget(search_paragraph, search_rect);
    }
}

fn draw_status_bar(f: &mut ratatui::Frame, app: &App, area: Rect) {
    let status_text = app.status_message.clone().unwrap_or_else(|| {
        match app.focus {
            Focus::Search => {
                "Enter: confirm | Esc: cancel | Type to filter sessions".to_string()
            }
            Focus::TranscriptSearch => {
                "Enter: confirm | Esc: cancel | Type to search transcript".to_string()
            }
            Focus::DiskSearch => {
                "Enter: search all sessions | Esc: cancel | Type search query".to_string()
            }
            Focus::DiskSearchResults => {
                "j/k: navigate | Enter: open | Esc: back | q: quit".to_string()
            }
            Focus::Transcript => {
                "/: search | n/p: next/prev match | j/k: scroll | g/G: top/bottom | Tab: sessions | q: quit".to_string()
            }
            Focus::SessionList => {
                "/: filter | S: disk search | j/k: nav | Enter: view | Tab: transcript | s: save | q: quit".to_string()
            }
        }
    });

    let paragraph =
        Paragraph::new(status_text).block(Block::default().borders(Borders::ALL).title(" Status "));

    f.render_widget(paragraph, area);
}

/// Draw the disk search input panel.
fn draw_disk_search_input(f: &mut ratatui::Frame, app: &App, area: Rect) {
    f.render_widget(Clear, area);

    // Create a centered input area
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(30),
            Constraint::Length(5),
            Constraint::Percentage(30),
            Constraint::Min(0),
        ])
        .split(area);

    let input_area = chunks[1];

    // Draw search input
    let search_text = format!("Search: {}_", app.disk_search_query);
    let paragraph = Paragraph::new(search_text).style(Style::default().fg(Color::Yellow)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::Cyan))
            .title(" Search All Sessions (Press Enter to search) "),
    );
    f.render_widget(paragraph, input_area);

    // Show info text below
    let info_text = format!(
        "This will search through all {} session files on disk.\n\
         Large searches may take a moment.",
        app.sessions.len()
    );
    let info = Paragraph::new(info_text)
        .style(Style::default().fg(Color::DarkGray))
        .block(Block::default().borders(Borders::NONE));
    f.render_widget(info, chunks[2]);
}

/// Draw the disk search results panel.
fn draw_disk_search_results(f: &mut ratatui::Frame, app: &mut App, area: Rect) {
    let border_style = Style::default().fg(Color::Cyan);

    // Build list items from search results
    let items: Vec<ListItem> = app
        .disk_search_results
        .iter()
        .map(|result| {
            // Get session info for display
            let session_label = app
                .sessions
                .get(result.session_idx)
                .map(|s| s.display_label())
                .unwrap_or_else(|| "Unknown session".to_string());

            // Format match count
            let match_word = if result.match_count == 1 {
                "match"
            } else {
                "matches"
            };
            let count_str = format!("({} {})", result.match_count, match_word);

            // Create multi-line item showing session, match count, and context
            let lines = vec![
                Line::from(vec![
                    Span::styled(
                        truncate_str_start(&session_label, 50).to_string(),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    Span::styled(count_str, Style::default().fg(Color::Yellow)),
                ]),
                Line::from(Span::styled(
                    format!("  {}", &result.first_match_context),
                    Style::default().fg(Color::DarkGray),
                )),
            ];
            ListItem::new(lines)
        })
        .collect();

    let title = format!(
        " Sessions with matches ({}) - '{}' ",
        app.disk_search_results.len(),
        truncate_str_start(&app.disk_search_query, 20)
    );

    let list = List::new(items)
        .block(Block::default().title(title).borders(Borders::ALL).border_style(border_style))
        .highlight_style(Style::default().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");

    f.render_stateful_widget(list, area, &mut app.disk_search_results_state);
}

// ============================================================================
// Main Event Loop
// ============================================================================

fn run_app(terminal: &mut Terminal<CrosstermBackend<io::Stdout>>, mut app: App) -> Result<()> {
    loop {
        terminal.draw(|f| draw_ui(f, &mut app))?;

        if event::poll(std::time::Duration::from_millis(100))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }

                // Clear status message on key press
                app.status_message = None;

                // Handle search modes separately
                if app.focus == Focus::Search {
                    match key.code {
                        KeyCode::Esc => {
                            app.cancel_search();
                        }
                        KeyCode::Enter => {
                            app.confirm_search();
                        }
                        KeyCode::Backspace => {
                            app.handle_search_backspace();
                        }
                        KeyCode::Char(c) => {
                            app.handle_search_char(c);
                        }
                        KeyCode::Down | KeyCode::Up => {
                            // Allow navigation while searching
                            if key.code == KeyCode::Down {
                                app.select_next_session();
                            } else {
                                app.select_previous_session();
                            }
                        }
                        _ => {}
                    }
                } else if app.focus == Focus::TranscriptSearch {
                    match key.code {
                        KeyCode::Esc => {
                            app.cancel_transcript_search();
                        }
                        KeyCode::Enter => {
                            app.confirm_transcript_search();
                        }
                        KeyCode::Backspace => {
                            app.handle_transcript_search_backspace();
                        }
                        KeyCode::Char(c) => {
                            app.handle_transcript_search_char(c);
                        }
                        _ => {}
                    }
                } else if app.focus == Focus::DiskSearch {
                    // Disk-wide search input mode
                    match key.code {
                        KeyCode::Esc => {
                            app.cancel_disk_search();
                        }
                        KeyCode::Enter => {
                            app.execute_disk_search();
                        }
                        KeyCode::Backspace => {
                            app.handle_disk_search_backspace();
                        }
                        KeyCode::Char(c) => {
                            app.handle_disk_search_char(c);
                        }
                        _ => {}
                    }
                } else if app.focus == Focus::DiskSearchResults {
                    // Disk search results navigation
                    match key.code {
                        KeyCode::Esc => {
                            // Go back to session list
                            app.focus = Focus::SessionList;
                            app.disk_search_results.clear();
                        }
                        KeyCode::Enter => {
                            app.open_disk_search_result();
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            app.select_next_disk_result();
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            app.select_previous_disk_result();
                        }
                        KeyCode::Char('q') => {
                            app.should_quit = true;
                        }
                        _ => {}
                    }
                } else {
                    // Normal mode key handling
                    match key.code {
                        KeyCode::Char('q') => {
                            app.should_quit = true;
                        }
                        KeyCode::Esc => {
                            // Clear search filters if active, otherwise quit
                            if !app.search_query.is_empty() {
                                app.search_query.clear();
                                app.apply_filter();
                                app.load_selected_session();
                            } else if !app.transcript_search.is_empty() {
                                app.transcript_search.clear();
                            } else {
                                app.should_quit = true;
                            }
                        }
                        KeyCode::Tab => {
                            app.toggle_focus();
                        }
                        KeyCode::Char('/') => {
                            // / in session list filters sessions, in transcript searches content
                            if app.focus == Focus::Transcript {
                                app.enter_transcript_search();
                            } else {
                                app.enter_search();
                            }
                        }
                        KeyCode::Char('r') => {
                            app.refresh_sessions();
                        }
                        KeyCode::Char('s') => match app.save_current_session() {
                            Ok(path) => {
                                app.status_message = Some(format!("Saved to: {}", path.display()));
                            }
                            Err(e) => {
                                app.status_message = Some(format!("Save failed: {}", e));
                            }
                        },
                        KeyCode::Char('S') => {
                            // Shift+S: disk-wide search
                            app.enter_disk_search();
                        }
                        _ => {
                            // Handle focus-specific keys
                            match app.focus {
                                Focus::SessionList => match key.code {
                                    KeyCode::Down | KeyCode::Char('j') => {
                                        app.select_next_session();
                                    }
                                    KeyCode::Up | KeyCode::Char('k') => {
                                        app.select_previous_session();
                                    }
                                    KeyCode::Enter => {
                                        app.load_selected_session();
                                        app.focus = Focus::Transcript;
                                    }
                                    _ => {}
                                },
                                Focus::Transcript => match key.code {
                                    KeyCode::Down | KeyCode::Char('j') => {
                                        app.scroll_transcript_down(1);
                                    }
                                    KeyCode::Up | KeyCode::Char('k') => {
                                        app.scroll_transcript_up(1);
                                    }
                                    KeyCode::Char('J') | KeyCode::PageDown => {
                                        app.scroll_transcript_down(10);
                                    }
                                    KeyCode::Char('K') | KeyCode::PageUp => {
                                        app.scroll_transcript_up(10);
                                    }
                                    KeyCode::Char('g') | KeyCode::Home => {
                                        app.scroll_transcript_to_top();
                                    }
                                    KeyCode::Char('G') | KeyCode::End => {
                                        app.scroll_transcript_to_bottom();
                                    }
                                    KeyCode::Char('n') => {
                                        app.goto_next_match();
                                    }
                                    KeyCode::Char('p') => {
                                        app.goto_prev_match();
                                    }
                                    _ => {}
                                },
                                Focus::Search
                                | Focus::TranscriptSearch
                                | Focus::DiskSearch
                                | Focus::DiskSearchResults => {
                                    // Already handled above
                                }
                            }
                        }
                    }
                }
            }
        }

        if app.should_quit {
            return Ok(());
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // Initialize tracing (optional, enable with RUST_LOG=debug)
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    stdout.execute(EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    // Create app and run
    let app = App::new();
    let result = run_app(&mut terminal, app);

    // Restore terminal
    disable_raw_mode()?;
    terminal.backend_mut().execute(LeaveAlternateScreen)?;

    result
}
