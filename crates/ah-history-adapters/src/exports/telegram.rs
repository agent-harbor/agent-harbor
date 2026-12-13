// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Telegram Desktop export in JSON ("Export chat history" or "Export
//! Telegram data", format "Machine-readable JSON";
//! <https://telegram.org/blog/export-and-more>): a `result.json` holding one
//! chat (`{name, type, id, messages}`) or every chat (`{personal_information,
//! chats: {list: [...]}}`). A message's `text` is a string or a list of plain
//! strings and entities (`bold`, `italic`, `code`, `pre`, `text_link`, …),
//! rendered to Markdown here; `reply_to_message_id` threads replies; a
//! message's `file` (a path inside the export) is read for its text when its
//! name or `mime_type` says it is text, and then only its first MiB
//! ([`read_export_attachment`]).
//!
//! The user's own messages are those whose `from_id` is
//! `user<personal_information.user_id>`, or whose author is one of the
//! account's `self-names` (a single-chat export carries no personal
//! information).

use std::path::{Component, Path, PathBuf};

use ah_domain_types::conversation::{
    ConversationUnit, HistoryAuthorRole, HistoryReaction, MESSAGES_SOURCE,
};
use ah_local_db::history::SyncAccount;
use serde_json::Value;

use super::{ExportParser, ParsedExport, is_self, read_export_attachment, read_export_json};
use crate::attachments::{attachment, extract_text, is_text};
use crate::error::AdapterError;
use crate::model::{ConversationHead, DraftMessage, assemble, by_day, instant_of};

/// The platform name.
pub const PLATFORM: &str = "telegram";

/// The Telegram export parser.
#[derive(Debug, Default, Clone, Copy)]
pub struct TelegramExport;

/// A message's `text` as Markdown.
pub fn text_to_markdown(text: &Value) -> String {
    match text {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().map(entity_to_markdown).collect(),
        _ => String::new(),
    }
}

fn entity_to_markdown(part: &Value) -> String {
    let Some(object) = part.as_object() else {
        return part.as_str().unwrap_or_default().to_string();
    };
    let text = object.get("text").and_then(Value::as_str).unwrap_or_default();
    match object.get("type").and_then(Value::as_str).unwrap_or("plain") {
        "bold" => format!("**{text}**"),
        "italic" => format!("*{text}*"),
        "strikethrough" => format!("~~{text}~~"),
        "code" => format!("`{text}`"),
        "pre" => {
            let language = object.get("language").and_then(Value::as_str).unwrap_or_default();
            format!("\n```{language}\n{text}\n```\n")
        }
        "text_link" => match object.get("href").and_then(Value::as_str) {
            Some(href) if href.starts_with("http://") || href.starts_with("https://") => {
                format!("[{text}]({href})")
            }
            _ => text.to_string(),
        },
        "blockquote" => text.lines().map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n"),
        _ => text.to_string(),
    }
}

/// A path the export names, when it stays inside the export.
fn inside(root: &Path, relative: &str) -> Option<PathBuf> {
    let relative = Path::new(relative);
    if relative.is_absolute() || relative.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    Some(root.join(relative))
}

impl ExportParser for TelegramExport {
    fn platform(&self) -> &'static str {
        PLATFORM
    }

    fn parse(
        &self,
        path: &Path,
        account: &SyncAccount,
        self_names: &[String],
    ) -> Result<ParsedExport, AdapterError> {
        let file = if path.is_dir() {
            path.join("result.json")
        } else {
            path.to_path_buf()
        };
        let root = file.parent().map(Path::to_path_buf).unwrap_or_default();
        let document: Value = read_export_json(PLATFORM, &root, &file)?;
        let self_id = document
            .pointer("/personal_information/user_id")
            .and_then(Value::as_i64)
            .map(|id| format!("user{id}"));
        let chats: Vec<&Value> = match document.pointer("/chats/list").and_then(Value::as_array) {
            Some(list) => list.iter().collect(),
            None if document.get("messages").is_some() => vec![&document],
            None => {
                return Err(AdapterError::malformed(
                    PLATFORM,
                    format!(
                        "{} has no chats or messages: not a Telegram export",
                        file.display()
                    ),
                ));
            }
        };
        let mut files = vec![file.clone()];
        let mut conversations = Vec::new();
        for chat in chats {
            let chat_id = match chat.get("id") {
                Some(Value::Number(n)) => n.to_string(),
                Some(Value::String(s)) => s.clone(),
                _ => continue,
            };
            let name = chat
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
                .unwrap_or("Saved messages")
                .to_string();
            let mut drafts = Vec::new();
            for message in chat.get("messages").and_then(Value::as_array).into_iter().flatten() {
                let Some(id) = message.get("id").and_then(Value::as_i64) else {
                    continue;
                };
                let at = message
                    .get("date_unixtime")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<i64>().ok())
                    .or_else(|| {
                        message
                            .get("date")
                            .and_then(Value::as_str)
                            .and_then(|d| {
                                chrono::NaiveDateTime::parse_from_str(d, "%Y-%m-%dT%H:%M:%S").ok()
                            })
                            .map(|d| d.and_utc().timestamp())
                    })
                    .and_then(|s| instant_of(s, 0));
                let Some(at) = at else { continue };
                let service = message.get("type").and_then(Value::as_str) == Some("service");
                let author = message
                    .get("from")
                    .or_else(|| message.get("actor"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let author_id = message
                    .get("from_id")
                    .or_else(|| message.get("actor_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let role = if service {
                    HistoryAuthorRole::Bot
                } else if self_id.as_deref() == Some(author_id.as_str())
                    || author.as_deref().is_some_and(|a| is_self(a, self_names))
                {
                    HistoryAuthorRole::SelfUser
                } else {
                    HistoryAuthorRole::OtherHuman
                };
                let mut body = message.get("text").map(text_to_markdown).unwrap_or_default();
                if service && body.is_empty() {
                    body = message
                        .get("action")
                        .and_then(Value::as_str)
                        .map(|action| format!("*{}*", action.replace('_', " ")))
                        .unwrap_or_default();
                }
                let mut attachments = Vec::new();
                if let Some(relative) = message.get("file").and_then(Value::as_str) {
                    let file_name = message
                        .get("file_name")
                        .and_then(Value::as_str)
                        .unwrap_or(relative)
                        .to_string();
                    let media = message.get("mime_type").and_then(Value::as_str);
                    // A regular file inside the export only: a symbolic link
                    // could make the daemon read a file of someone's choice
                    // into the history. Its name and type decide whether it
                    // is text before a byte of it is read, and a text file
                    // is read only up to the attachment bound.
                    let text = inside(&root, relative)
                        .filter(|_| is_text(&file_name, media))
                        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
                        .and_then(|p| {
                            files.push(p.clone());
                            read_export_attachment(PLATFORM, &root, &p).ok()
                        })
                        .and_then(|bytes| extract_text(&file_name, media, &bytes));
                    attachments.push(attachment(&file_name, media, None, text));
                }
                if message.get("photo").is_some() {
                    attachments.push(attachment("photo", Some("image"), None, None));
                }
                drafts.push(DraftMessage {
                    id: id.to_string(),
                    author_id,
                    author_name: author,
                    role,
                    body,
                    at,
                    reply_to: message
                        .get("reply_to_message_id")
                        .and_then(Value::as_i64)
                        .map(|id| id.to_string()),
                    thread: None,
                    edited_at: message
                        .get("edited_unixtime")
                        .and_then(Value::as_str)
                        .and_then(|s| s.parse::<i64>().ok())
                        .and_then(|s| instant_of(s, 0)),
                    reactions: message
                        .get("reactions")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|reaction| {
                            Some(HistoryReaction {
                                label: reaction
                                    .get("emoji")
                                    .and_then(Value::as_str)
                                    .unwrap_or("reaction")
                                    .to_string(),
                                count: u32::try_from(reaction.get("count")?.as_u64()?).ok()?,
                            })
                        })
                        .collect(),
                    attachments,
                });
            }
            for (day, messages) in by_day(drafts) {
                conversations.push(assemble(
                    MESSAGES_SOURCE,
                    account,
                    ConversationHead {
                        platform_id: format!("{chat_id}/{day}"),
                        title: format!("{name} · {day}"),
                        unit: ConversationUnit::SlidingWindow,
                        url: None,
                        participants: Vec::new(),
                    },
                    &chat_id,
                    messages,
                ));
            }
        }
        Ok(ParsedExport {
            conversations,
            files,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Telegram's text entities become Markdown; an unsafe link keeps only
    /// its text; a path outside the export is refused.
    #[test]
    fn telegram_entities_become_markdown() {
        let text = json!([
            "Plan: ",
            {"type": "bold", "text": "ship"},
            " ",
            {"type": "italic", "text": "today"},
            ", see ",
            {"type": "text_link", "text": "notes", "href": "https://notes.example/1"},
            " ",
            {"type": "text_link", "text": "this", "href": "javascript:x"},
            " ",
            {"type": "code", "text": "make"},
            {"type": "pre", "text": "fn main() {}", "language": "rust"}
        ]);
        assert_eq!(
            text_to_markdown(&text),
            "Plan: **ship** *today*, see [notes](https://notes.example/1) this `make`\n```rust\nfn main() {}\n```\n"
        );
        assert!(inside(Path::new("/export"), "files/a.txt").is_some());
        assert!(inside(Path::new("/export"), "../a.txt").is_none());
        assert!(inside(Path::new("/export"), "/etc/passwd").is_none());
    }
}
