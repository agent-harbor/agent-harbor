// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Conversation export renderers.

use ah_rest_api_contract::{Session, SessionEvent, SessionToolStatus};

const PAGE_STYLE: &str = "margin:0;background:#f8fafc;color:#111827;font-family:Inter,ui-sans-serif,system-ui,-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;line-height:1.55;";
const MAIN_STYLE: &str = "box-sizing:border-box;max-width:920px;margin:0 auto;padding:40px 28px;";
const SECTION_STYLE: &str = "background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;";
const H1_STYLE: &str = "font-size:28px;line-height:1.2;margin:0 0 12px 0;color:#0f172a;";
const H2_STYLE: &str = "font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;";
const META_STYLE: &str = "margin:0;color:#4b5563;font-size:13px;";
const PRE_STYLE: &str = "white-space:pre-wrap;overflow-wrap:anywhere;background:#0f172a;color:#e5e7eb;border-radius:6px;padding:12px;margin:10px 0 0 0;font-family:'JetBrains Mono','SFMono-Regular',Consolas,monospace;font-size:12px;line-height:1.45;";
const BODY_TEXT_STYLE: &str = "margin:0;white-space:pre-wrap;overflow-wrap:anywhere;";
const BADGE_STYLE: &str = "display:inline-block;border-radius:999px;background:#e0f2fe;color:#075985;padding:2px 8px;font-size:12px;font-weight:600;margin-left:8px;";
const DIFF_ADD_STYLE: &str = "display:block;color:#86efac;";
const DIFF_REMOVE_STYLE: &str = "display:block;color:#fca5a5;";
const DIFF_META_STYLE: &str = "display:block;color:#93c5fd;";
const DIFF_CONTEXT_STYLE: &str = "display:block;color:#e5e7eb;";

/// Indentation makes every external line literal Markdown, including fences,
/// HTML and forged role headings. The label is authored by AH, never the agent.
fn external_markdown_section(md: &mut String, title: &str, text: &str) {
    md.push_str(&format!("## {title} (external agent text)\n\n"));
    for line in text.replace("\r\n", "\n").replace('\r', "\n").lines() {
        md.push_str("    ");
        md.push_str(line);
        md.push('\n');
    }
    md.push('\n');
}

/// Render a session and its event stream as the legacy markdown export.
pub fn render_markdown(session: &Session, events: &[SessionEvent]) -> String {
    let mut md = String::new();

    md.push_str(&format!("# Session: {}\n\n", session.task.prompt));
    md.push_str(&format!("**Status:** {}\n", session.status));
    if let Some(ref started) = session.started_at {
        md.push_str(&format!("**Started:** {}\n", started));
    }
    if let Some(ref ended) = session.ended_at {
        md.push_str(&format!("**Ended:** {}\n", ended));
    }
    md.push_str("\n---\n\n");

    for event in events {
        match event {
            SessionEvent::UserInput(input) => {
                let content = String::from_utf8_lossy(&input.content);
                md.push_str(&format!("## User\n\n{}\n\n", content));
            }
            SessionEvent::Thought(thought) => {
                let content = String::from_utf8_lossy(&thought.thought);
                external_markdown_section(&mut md, "Agent (thinking)", &content);
            }
            SessionEvent::ToolUse(tool) => {
                let tool_name = String::from_utf8_lossy(&tool.tool_name);
                let tool_args = String::from_utf8_lossy(&tool.tool_args);
                md.push_str(&format!(
                    "## Tool: {}\n\n```\n{}\n```\n\n",
                    tool_name, tool_args
                ));
            }
            SessionEvent::ToolResult(result) => {
                let tool_name = String::from_utf8_lossy(&result.tool_name);
                let output = String::from_utf8_lossy(&result.tool_output);
                let status_str = tool_status_label(&result.status);
                md.push_str(&format!(
                    "### Tool Result: {} ({})\n\n```\n{}\n```\n\n",
                    tool_name, status_str, output
                ));
            }
            SessionEvent::FileEdit(edit) => {
                let path = String::from_utf8_lossy(&edit.file_path);
                md.push_str(&format!(
                    "## File Edit: {}\n\n+{} -{} lines\n\n",
                    path, edit.lines_added, edit.lines_removed
                ));
                if let Some(description) = edit.description.as_ref() {
                    let description = String::from_utf8_lossy(description);
                    if !description.trim().is_empty() {
                        md.push_str("```diff\n");
                        md.push_str(&description);
                        md.push_str("\n```\n\n");
                    }
                }
            }
            SessionEvent::Log(log) => {
                let msg = String::from_utf8_lossy(&log.message);
                if let Some(user_msg) = msg.strip_prefix("user: ") {
                    md.push_str(&format!("## User\n\n{}\n\n", user_msg));
                } else if let Some(feedback_msg) = msg.strip_prefix("feedback: ") {
                    md.push_str(&format!("## Feedback\n\n{}\n\n", feedback_msg));
                } else if let Some(reply) = msg.strip_prefix("[session-file:agent] ") {
                    external_markdown_section(&mut md, "Assistant", reply);
                } else if let Some(thought) = msg.strip_prefix("[session-file:thinking] ") {
                    external_markdown_section(&mut md, "Agent (thinking)", thought);
                }
            }
            SessionEvent::Error(err) => {
                let msg = String::from_utf8_lossy(&err.message);
                md.push_str(&format!("## Error\n\n{}\n\n", msg));
            }
            SessionEvent::Plan(plan) => {
                md.push_str("## Plan\n\n");
                for entry in &plan.entries {
                    let desc = String::from_utf8_lossy(&entry.content);
                    let status = String::from_utf8_lossy(&entry.status);
                    md.push_str(&format!("- [{}] {}\n", status, desc));
                }
                md.push('\n');
            }
            _ => {}
        }
    }

    if md.ends_with("---\n\n") {
        md.push_str("_No conversation events recorded for this session._\n");
    }

    md
}

/// Render a deterministic, self-contained HTML document for browser download
/// and for the PDF renderer input.
pub fn render_html(session: &Session, events: &[SessionEvent]) -> String {
    let mut html = String::new();
    html.push_str("<!doctype html>\n");
    html.push_str("<html lang=\"en\">\n<head>\n");
    html.push_str("<meta charset=\"utf-8\">\n");
    html.push_str("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n");
    html.push_str("<title>");
    push_escaped_text(&mut html, &format!("Session: {}", session.task.prompt));
    html.push_str("</title>\n");
    html.push_str("</head>\n");
    html.push_str(&format!("<body style=\"{}\">\n", PAGE_STYLE));
    html.push_str(&format!(
        "<main data-export=\"conversation\" data-session-id=\"{}\" style=\"{}\">\n",
        escape_attr(&session.id),
        MAIN_STYLE
    ));

    html.push_str(&format!(
        "<section data-section=\"session-header\" style=\"{}\">\n",
        SECTION_STYLE
    ));
    html.push_str(&format!("<h1 style=\"{}\">Session: ", H1_STYLE));
    push_escaped_text(&mut html, &session.task.prompt);
    html.push_str("</h1>\n");
    html.push_str(&format!(
        "<p style=\"{}\"><strong>Status:</strong> ",
        META_STYLE
    ));
    push_escaped_text(&mut html, &session.status.to_string());
    html.push_str("</p>\n");
    if let Some(started) = session.started_at.as_ref() {
        html.push_str(&format!(
            "<p style=\"{}\"><strong>Started:</strong> ",
            META_STYLE
        ));
        push_escaped_text(&mut html, &started.to_string());
        html.push_str("</p>\n");
    }
    if let Some(ended) = session.ended_at.as_ref() {
        html.push_str(&format!(
            "<p style=\"{}\"><strong>Ended:</strong> ",
            META_STYLE
        ));
        push_escaped_text(&mut html, &ended.to_string());
        html.push_str("</p>\n");
    }
    html.push_str("</section>\n");

    let mut rendered_any_event = false;
    for event in events {
        let rendered = match event {
            SessionEvent::UserInput(input) => {
                let content = String::from_utf8_lossy(&input.content);
                push_text_section(&mut html, "user", "User", &content);
                true
            }
            SessionEvent::Thought(thought) => {
                let content = String::from_utf8_lossy(&thought.thought);
                push_text_section(&mut html, "thinking", "Agent (thinking)", &content);
                true
            }
            SessionEvent::ToolUse(tool) => {
                let tool_name = String::from_utf8_lossy(&tool.tool_name);
                let tool_args = String::from_utf8_lossy(&tool.tool_args);
                html.push_str(&format!(
                    "<section data-role=\"tool-use\" data-tool-name=\"{}\" style=\"{}\">\n",
                    escape_attr(&tool_name),
                    SECTION_STYLE
                ));
                push_heading(&mut html, &format!("Tool: {}", tool_name));
                html.push_str(&format!("<pre style=\"{}\">", PRE_STYLE));
                push_escaped_text(&mut html, &tool_args);
                html.push_str("</pre>\n</section>\n");
                true
            }
            SessionEvent::ToolResult(result) => {
                let tool_name = String::from_utf8_lossy(&result.tool_name);
                let output = String::from_utf8_lossy(&result.tool_output);
                html.push_str(&format!(
                    "<section data-role=\"tool-result\" data-tool-name=\"{}\" data-status=\"{}\" style=\"{}\">\n",
                    escape_attr(&tool_name),
                    escape_attr(tool_status_label(&result.status)),
                    SECTION_STYLE
                ));
                html.push_str(&format!("<h2 style=\"{}\">Tool Result: ", H2_STYLE));
                push_escaped_text(&mut html, &tool_name);
                html.push_str(&format!(
                    "<span style=\"{}\">{}</span></h2>\n",
                    BADGE_STYLE,
                    escape_text(tool_status_label(&result.status))
                ));
                html.push_str(&format!("<pre style=\"{}\">", PRE_STYLE));
                push_escaped_text(&mut html, &output);
                html.push_str("</pre>\n</section>\n");
                true
            }
            SessionEvent::FileEdit(edit) => {
                let path = String::from_utf8_lossy(&edit.file_path);
                html.push_str(&format!(
                    "<section data-role=\"file-edit\" data-path=\"{}\" style=\"{}\">\n",
                    escape_attr(&path),
                    SECTION_STYLE
                ));
                push_heading(&mut html, &format!("File Edit: {}", path));
                html.push_str(&format!(
                    "<p style=\"{}\"><strong>Lines:</strong> +{} -{}</p>\n",
                    META_STYLE, edit.lines_added, edit.lines_removed
                ));
                if let Some(description) = edit.description.as_ref() {
                    let description = String::from_utf8_lossy(description);
                    if !description.trim().is_empty() {
                        push_diff_block(&mut html, &description);
                    }
                }
                html.push_str("</section>\n");
                true
            }
            SessionEvent::Log(log) => {
                let msg = String::from_utf8_lossy(&log.message);
                if let Some(user_msg) = msg.strip_prefix("user: ") {
                    push_text_section(&mut html, "user", "User", user_msg);
                    true
                } else if let Some(feedback_msg) = msg.strip_prefix("feedback: ") {
                    push_text_section(&mut html, "feedback", "Feedback", feedback_msg);
                    true
                } else if let Some(reply) = msg.strip_prefix("[session-file:agent] ") {
                    push_text_section(&mut html, "assistant", "Assistant", reply);
                    true
                } else if let Some(thought) = msg.strip_prefix("[session-file:thinking] ") {
                    push_text_section(&mut html, "thinking", "Agent (thinking)", thought);
                    true
                } else {
                    false
                }
            }
            SessionEvent::Error(err) => {
                let msg = String::from_utf8_lossy(&err.message);
                push_text_section(&mut html, "error", "Error", &msg);
                true
            }
            SessionEvent::Plan(plan) => {
                html.push_str(&format!(
                    "<section data-role=\"plan\" data-update=\"{}\" style=\"{}\">\n",
                    plan.is_update, SECTION_STYLE
                ));
                push_heading(&mut html, "Plan");
                html.push_str("<ol style=\"margin:0;padding-left:22px;\">\n");
                for entry in &plan.entries {
                    let desc = String::from_utf8_lossy(&entry.content);
                    let status = String::from_utf8_lossy(&entry.status);
                    html.push_str(&format!(
                        "<li data-status=\"{}\" style=\"margin:6px 0;\">",
                        escape_attr(&status)
                    ));
                    html.push_str("<strong>");
                    push_escaped_text(&mut html, &status);
                    html.push_str("</strong>: ");
                    push_escaped_text(&mut html, &desc);
                    html.push_str("</li>\n");
                }
                html.push_str("</ol>\n</section>\n");
                true
            }
            _ => false,
        };
        rendered_any_event |= rendered;
    }

    if !rendered_any_event {
        html.push_str(&format!(
            "<section data-role=\"empty\" style=\"{}\"><p style=\"{}\">No conversation events recorded for this session.</p></section>\n",
            SECTION_STYLE, BODY_TEXT_STYLE
        ));
    }

    html.push_str("</main>\n</body>\n</html>\n");
    html
}

/// Make a conservative attachment filename for an exported session.
pub fn export_filename(session_id: &str, extension: &str) -> String {
    let mut id = String::new();
    for ch in session_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            id.push(ch);
        } else {
            id.push('-');
        }
    }
    if id.is_empty() {
        id.push_str("unknown");
    }
    format!("session-{}.{}", id, extension)
}

fn push_text_section(html: &mut String, role: &str, title: &str, content: &str) {
    html.push_str(&format!(
        "<section data-role=\"{}\" style=\"{}\">\n",
        escape_attr(role),
        SECTION_STYLE
    ));
    push_heading(html, title);
    html.push_str(&format!("<p style=\"{}\">", BODY_TEXT_STYLE));
    push_escaped_text(html, content);
    html.push_str("</p>\n</section>\n");
}

fn push_heading(html: &mut String, title: &str) {
    html.push_str(&format!("<h2 style=\"{}\">", H2_STYLE));
    push_escaped_text(html, title);
    html.push_str("</h2>\n");
}

fn push_diff_block(html: &mut String, diff: &str) {
    html.push_str(&format!(
        "<pre data-kind=\"unified-diff\" style=\"{}\">",
        PRE_STYLE
    ));
    for line in diff.lines() {
        let style = if line.starts_with('+') && !line.starts_with("+++") {
            DIFF_ADD_STYLE
        } else if line.starts_with('-') && !line.starts_with("---") {
            DIFF_REMOVE_STYLE
        } else if line.starts_with("@@") || line.starts_with("diff ") || line.starts_with("index ")
        {
            DIFF_META_STYLE
        } else {
            DIFF_CONTEXT_STYLE
        };
        html.push_str(&format!("<span style=\"{}\">", style));
        push_escaped_text(html, line);
        html.push_str("</span>\n");
    }
    html.push_str("</pre>\n");
}

fn tool_status_label(status: &SessionToolStatus) -> &'static str {
    match status {
        SessionToolStatus::Started => "started",
        SessionToolStatus::Completed => "completed",
        SessionToolStatus::Failed => "failed",
    }
}

fn push_escaped_text(html: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => html.push_str("&amp;"),
            '<' => html.push_str("&lt;"),
            '>' => html.push_str("&gt;"),
            '"' => html.push_str("&quot;"),
            '\'' => html.push_str("&#39;"),
            _ => html.push(ch),
        }
    }
}

fn escape_text(text: &str) -> String {
    let mut escaped = String::new();
    push_escaped_text(&mut escaped, text);
    escaped
}

fn escape_attr(text: &str) -> String {
    escape_text(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        RuntimeConfig, RuntimeType, SessionLinks, SessionPlanEntry, SessionStatus, TaskInfo,
        VcsInfo, WorkspaceInfo,
    };
    use chrono::{TimeZone, Utc};
    use std::collections::HashMap;

    fn fixed_session() -> Session {
        Session {
            cost: None,
            id: "session-m5-html".to_string(),
            org_id: None,
            project_id: None,
            task: TaskInfo {
                prompt: "Fix <export> & verify".to_string(),
                attachments: HashMap::new(),
                labels: HashMap::new(),
            },
            agent: AgentChoice {
                agent: AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "sonnet".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: Some("Claude Sonnet".to_string()),
                acp_stdio_launch_command: None,
                tier: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: WorkspaceInfo {
                branch_id: None,
                continuous_snapshots: None,
                transport: None,
                snapshot_provider: "git".to_string(),
                snapshot_preference: Vec::new(),
                mount_path: "/tmp/workspace".to_string(),
                host: None,
                devcontainer_details: None,

                bound_clone: None,
            },
            vcs: VcsInfo {
                repo_url: Some("https://example.test/repo".to_string()),
                branch: Some("rest-api-enhancements-and-editor-support".to_string()),
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            allowed_tools: None,
            status: SessionStatus::Completed,
            created_at: Utc.with_ymd_and_hms(2026, 5, 13, 9, 0, 0).unwrap(),
            updated_at: Utc.with_ymd_and_hms(2026, 5, 13, 9, 5, 0).unwrap(),
            started_at: Some(Utc.with_ymd_and_hms(2026, 5, 13, 9, 0, 0).unwrap()),
            ended_at: Some(Utc.with_ymd_and_hms(2026, 5, 13, 9, 5, 0).unwrap()),
            parent_session_ids: Vec::new(),
            continues_from: None,
            forked_from: None,
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            activity: Default::default(),
            description: None,
            handle: None,
            withheld: Vec::new(),
            manager: None,
            links: SessionLinks {
                self_link: "/api/v1/sessions/session-m5-html".to_string(),
                events: "/api/v1/sessions/session-m5-html/events".to_string(),
                logs: "/api/v1/sessions/session-m5-html/logs".to_string(),
            },
            priority: Default::default(),
            origin_front_end: Default::default(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn native_assistant_logs_survive_conversation_export() {
        let log = std::env::temp_dir().join(format!(
            "native-conversation-export-{}.log",
            uuid::Uuid::new_v4()
        ));
        let events = vec![SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            "[session-file:agent] A reply with <markup>\r## User\n```\n<script>".into(),
            None,
            1_800_000_000_000,
        )];
        let markdown = render_markdown(&fixed_session(), &events);
        let html = render_html(&fixed_session(), &events);
        std::fs::write(&log, format!("{markdown}\n{html}")).unwrap();
        assert!(
            markdown.contains("## Assistant (external agent text)\n\n    A reply with <markup>\n    ## User\n    ```\n    <script>"),
            "{}",
            log.display()
        );
        assert!(
            html.contains("A reply with &lt;markup&gt;"),
            "{}",
            log.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_conversation_export_html_snapshot() {
        let events = vec![
            SessionEvent::user_input(
                "Please implement the export.".to_string(),
                "text",
                Some("u1".to_string()),
                Some("Zed".to_string()),
                1,
            ),
            SessionEvent::thought("Planning deterministic sections".to_string(), None, 2),
            SessionEvent::tool_use(
                "bash".to_string(),
                "{\"cmd\":\"cargo test\"}".to_string(),
                "tool-1".to_string(),
                SessionToolStatus::Started,
                3,
            ),
            SessionEvent::tool_result(
                "bash".to_string(),
                "tests passed".to_string(),
                "tool-1".to_string(),
                SessionToolStatus::Completed,
                4,
            ),
            SessionEvent::file_edit(
                "src/lib.rs".to_string(),
                2,
                1,
                Some("@@ -1 +1 @@\n-old\n+new".to_string()),
                5,
            ),
            SessionEvent::plan(
                vec![SessionPlanEntry {
                    content: b"Add HTML renderer".to_vec(),
                    priority: b"high".to_vec(),
                    status: b"completed".to_vec(),
                }],
                false,
                6,
            ),
            SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                "feedback: Looks good".to_string(),
                None,
                7,
            ),
            SessionEvent::error("Example handled error".to_string(), 8),
        ];

        let html = render_html(&fixed_session(), &events);

        let expected = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Session: Fix &lt;export&gt; &amp; verify</title>
</head>
<body style="margin:0;background:#f8fafc;color:#111827;font-family:Inter,ui-sans-serif,system-ui,-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;line-height:1.55;">
<main data-export="conversation" data-session-id="session-m5-html" style="box-sizing:border-box;max-width:920px;margin:0 auto;padding:40px 28px;">
<section data-section="session-header" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h1 style="font-size:28px;line-height:1.2;margin:0 0 12px 0;color:#0f172a;">Session: Fix &lt;export&gt; &amp; verify</h1>
<p style="margin:0;color:#4b5563;font-size:13px;"><strong>Status:</strong> completed</p>
<p style="margin:0;color:#4b5563;font-size:13px;"><strong>Started:</strong> 2026-05-13 09:00:00 UTC</p>
<p style="margin:0;color:#4b5563;font-size:13px;"><strong>Ended:</strong> 2026-05-13 09:05:00 UTC</p>
</section>
<section data-role="user" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">User</h2>
<p style="margin:0;white-space:pre-wrap;overflow-wrap:anywhere;">Please implement the export.</p>
</section>
<section data-role="thinking" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">Agent (thinking)</h2>
<p style="margin:0;white-space:pre-wrap;overflow-wrap:anywhere;">Planning deterministic sections</p>
</section>
<section data-role="tool-use" data-tool-name="bash" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">Tool: bash</h2>
<pre style="white-space:pre-wrap;overflow-wrap:anywhere;background:#0f172a;color:#e5e7eb;border-radius:6px;padding:12px;margin:10px 0 0 0;font-family:'JetBrains Mono','SFMono-Regular',Consolas,monospace;font-size:12px;line-height:1.45;">{&quot;cmd&quot;:&quot;cargo test&quot;}</pre>
</section>
<section data-role="tool-result" data-tool-name="bash" data-status="completed" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">Tool Result: bash<span style="display:inline-block;border-radius:999px;background:#e0f2fe;color:#075985;padding:2px 8px;font-size:12px;font-weight:600;margin-left:8px;">completed</span></h2>
<pre style="white-space:pre-wrap;overflow-wrap:anywhere;background:#0f172a;color:#e5e7eb;border-radius:6px;padding:12px;margin:10px 0 0 0;font-family:'JetBrains Mono','SFMono-Regular',Consolas,monospace;font-size:12px;line-height:1.45;">tests passed</pre>
</section>
<section data-role="file-edit" data-path="src/lib.rs" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">File Edit: src/lib.rs</h2>
<p style="margin:0;color:#4b5563;font-size:13px;"><strong>Lines:</strong> +2 -1</p>
<pre data-kind="unified-diff" style="white-space:pre-wrap;overflow-wrap:anywhere;background:#0f172a;color:#e5e7eb;border-radius:6px;padding:12px;margin:10px 0 0 0;font-family:'JetBrains Mono','SFMono-Regular',Consolas,monospace;font-size:12px;line-height:1.45;"><span style="display:block;color:#93c5fd;">@@ -1 +1 @@</span>
<span style="display:block;color:#fca5a5;">-old</span>
<span style="display:block;color:#86efac;">+new</span>
</pre>
</section>
<section data-role="plan" data-update="false" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">Plan</h2>
<ol style="margin:0;padding-left:22px;">
<li data-status="completed" style="margin:6px 0;"><strong>completed</strong>: Add HTML renderer</li>
</ol>
</section>
<section data-role="feedback" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">Feedback</h2>
<p style="margin:0;white-space:pre-wrap;overflow-wrap:anywhere;">Looks good</p>
</section>
<section data-role="error" style="background:#ffffff;border:1px solid #d1d5db;border-radius:8px;margin:0 0 18px 0;padding:18px 20px;break-inside:avoid;">
<h2 style="font-size:18px;line-height:1.3;margin:0 0 12px 0;color:#111827;">Error</h2>
<p style="margin:0;white-space:pre-wrap;overflow-wrap:anywhere;">Example handled error</p>
</section>
</main>
</body>
</html>
"#;

        assert_eq!(html, expected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn file_names_are_sanitized() {
        assert_eq!(
            export_filename("abc/def:ghi", "html"),
            "session-abc-def-ghi.html"
        );
    }
}
