// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebUI chat providers' stream events as ACP updates (CLD-M14).
//!
//! Spec: `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: WebUI chat
//! providers as ACP agents (CLD-M14)". The events are what the Electron
//! automation host streams for one `submitResearchBrief` call
//! (`researchBriefEvent` notifications, `params.event`), the
//! `ChatStreamEventJson` union of
//! `electron-app/src/main/browser-automation/adapters/types.ts`. They are read
//! as JSON here, so an event kind the host adds later maps to nothing
//! instead of failing the turn.

use std::collections::HashMap;

use agent_client_protocol_schema::{
    ContentBlock, Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus, SessionUpdate, ToolCall,
    ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use serde_json::Value;

/// How one stream event ends the turn, if it does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEnd {
    Completed,
    Failed { error: String, code: Option<String> },
}

/// Maps one turn's stream events to updates. Code blocks are re-fenced as
/// Markdown in the message text; a deep-research plan is an ACP plan whose
/// entries follow the step updates; sources and citations are listed after
/// the answer.
#[derive(Debug, Default)]
pub struct ChatMapper {
    plan: Vec<PlanEntry>,
    /// Tool id → name, for the end event's update.
    tools: HashMap<String, String>,
    /// `[n] title url` lines, sent once when the turn completes.
    references: Vec<String>,
    model: Option<String>,
}

impl ChatMapper {
    pub fn new() -> Self {
        Self::default()
    }

    /// The model the provider reported in its `started` event.
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// The updates of one event, and whether it ended the turn.
    pub fn map(&mut self, event: &Value) -> (Vec<SessionUpdate>, Option<ChatEnd>) {
        let kind = event.get("event").and_then(Value::as_str).unwrap_or_default();
        let text = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
        let message = |t: String| SessionUpdate::AgentMessageChunk {
            content: ContentBlock::from(t),
        };
        match kind {
            "started" => {
                self.model = event.get("model").and_then(Value::as_str).map(str::to_owned);
                (Vec::new(), None)
            }
            "text_delta" | "code_delta" if !text("content").is_empty() => {
                (vec![message(text("content").to_owned())], None)
            }
            "code_block_start" => (vec![message(format!("\n```{}\n", text("language")))], None),
            "code_block_end" => (vec![message("\n```\n".to_owned())], None),
            "thinking_delta" if !text("content").is_empty() => (
                vec![SessionUpdate::AgentThoughtChunk {
                    content: ContentBlock::from(text("content").to_owned()),
                }],
                None,
            ),
            "research_plan_created" => {
                self.plan = event
                    .get("steps")
                    .and_then(Value::as_array)
                    .map(|steps| {
                        steps
                            .iter()
                            .map(|s| PlanEntry {
                                content: s
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned(),
                                priority: PlanEntryPriority::Medium,
                                status: PlanEntryStatus::Pending,
                                meta: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                (vec![self.plan_update()], None)
            }
            "research_step_update" => {
                let index = event.get("stepIndex").and_then(Value::as_i64).unwrap_or(-1);
                let Some(entry) = usize::try_from(index).ok().and_then(|i| self.plan.get_mut(i))
                else {
                    return (Vec::new(), None);
                };
                entry.status = match text("status") {
                    "completed" | "skipped" | "failed" => PlanEntryStatus::Completed,
                    "in_progress" | "running" => PlanEntryStatus::InProgress,
                    _ => PlanEntryStatus::Pending,
                };
                (vec![self.plan_update()], None)
            }
            "research_source" | "citation" => {
                let url = text("url");
                if !url.is_empty() {
                    let n = self.references.len() + 1;
                    let title = event.get("title").and_then(Value::as_str).unwrap_or(url);
                    self.references.push(format!("[{n}] {title} {url}"));
                }
                (Vec::new(), None)
            }
            "tool_call_start" => {
                let id = text("toolId").to_owned();
                let name = text("toolName").to_owned();
                if id.is_empty() {
                    return (Vec::new(), None);
                }
                self.tools.insert(id.clone(), name.clone());
                (
                    vec![SessionUpdate::ToolCall(ToolCall {
                        id: ToolCallId(id.into()),
                        title: if name.is_empty() {
                            "tool".to_owned()
                        } else {
                            name
                        },
                        kind: ToolKind::Other,
                        status: ToolCallStatus::InProgress,
                        content: Vec::new(),
                        locations: Vec::new(),
                        raw_input: event.get("arguments").cloned(),
                        raw_output: None,
                        meta: None,
                    })],
                    None,
                )
            }
            "tool_call_end" => {
                let id = text("toolId");
                if !self.tools.contains_key(id) {
                    return (Vec::new(), None);
                }
                let success = event.get("success").and_then(Value::as_bool).unwrap_or(true);
                (
                    vec![SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                        id: ToolCallId(id.into()),
                        fields: ToolCallUpdateFields {
                            status: Some(if success {
                                ToolCallStatus::Completed
                            } else {
                                ToolCallStatus::Failed
                            }),
                            raw_output: event.get("result").cloned(),
                            ..ToolCallUpdateFields::default()
                        },
                        meta: None,
                    })],
                    None,
                )
            }
            "image_generated" if !text("url").is_empty() => (
                vec![message(format!("\n![image]({})\n", text("url")))],
                None,
            ),
            "artifact_start" => {
                let title = event.get("title").and_then(Value::as_str).unwrap_or("artifact");
                (vec![message(format!("\n[artifact: {title}]\n"))], None)
            }
            "artifact_delta" if !text("content").is_empty() => {
                (vec![message(text("content").to_owned())], None)
            }
            "completed" => {
                let mut updates = Vec::new();
                if !self.references.is_empty() {
                    updates.push(message(format!("\n\n{}", self.references.join("\n"))));
                    self.references.clear();
                }
                (updates, Some(ChatEnd::Completed))
            }
            "failed" => (
                Vec::new(),
                Some(ChatEnd::Failed {
                    error: text("error").to_owned(),
                    code: event.get("errorCode").and_then(Value::as_str).map(str::to_owned),
                }),
            ),
            _ => (Vec::new(), None),
        }
    }

    fn plan_update(&self) -> SessionUpdate {
        SessionUpdate::Plan(Plan {
            entries: self.plan.clone(),
            meta: None,
        })
    }
}

/// A tool result as text content (for a backend that has one to show).
pub fn text_content(text: &str) -> ToolCallContent {
    ToolCallContent::Content {
        content: ContentBlock::from(text.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_code_and_thinking_stream_as_chunks() {
        let mut m = ChatMapper::new();
        let mut chunks = Vec::new();
        for e in [
            json!({"event": "started", "timestamp": "t", "model": "gpt-x"}),
            json!({"event": "thinking_delta", "content": "hmm", "summarized": false}),
            json!({"event": "text_delta", "content": "Here:"}),
            json!({"event": "code_block_start", "language": "rust"}),
            json!({"event": "code_delta", "content": "fn main() {}"}),
            json!({"event": "code_block_end"}),
            json!({"event": "some_future_event", "x": 1}),
        ] {
            let (updates, end) = m.map(&e);
            assert!(end.is_none());
            chunks.extend(updates);
        }
        assert_eq!(m.model(), Some("gpt-x"));
        assert!(matches!(chunks[0], SessionUpdate::AgentThoughtChunk { .. }));
        let text: String = chunks[1..]
            .iter()
            .map(|u| match u {
                SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::Text(t),
                } => t.text.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(text, "Here:\n```rust\nfn main() {}\n```\n");
    }

    #[test]
    fn research_plan_steps_and_sources() {
        let mut m = ChatMapper::new();
        let (u, _) = m.map(&json!({"event": "research_plan_created", "steps": [
            {"index": 0, "description": "search"}, {"index": 1, "description": "read"}]}));
        assert!(matches!(&u[0], SessionUpdate::Plan(p) if p.entries.len() == 2));
        let (u, _) = m.map(&json!({"event": "research_step_update", "stepIndex": 0,
                                   "status": "completed"}));
        let SessionUpdate::Plan(plan) = &u[0] else {
            panic!()
        };
        assert_eq!(plan.entries[0].status, PlanEntryStatus::Completed);
        assert!(
            m.map(&json!({"event": "research_step_update", "stepIndex": 7,
                              "status": "completed"}))
                .0
                .is_empty()
        );
        m.map(&json!({"event": "citation", "index": 1, "url": "https://e.org", "title": "E"}));
        let (u, end) = m.map(&json!({"event": "completed"}));
        assert_eq!(end, Some(ChatEnd::Completed));
        assert_eq!(u.len(), 1, "the references follow the answer");
    }

    #[test]
    fn failed_ends_the_turn_with_its_error() {
        let (_, end) = ChatMapper::new().map(&json!({"event": "failed", "error": "rate limited",
                                                     "errorCode": "RATE_LIMIT"}));
        assert_eq!(
            end,
            Some(ChatEnd::Failed {
                error: "rate limited".into(),
                code: Some("RATE_LIMIT".into())
            })
        );
    }
}
