// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Slack workspace export (<https://slack.com/help/articles/201658943>),
//! unzipped: `users.json`, `channels.json` (and `groups.json`, `mpims.json`,
//! `dms.json` in exports that include them), and one directory per
//! conversation (named after the channel, or the DM's id) holding one
//! `YYYY-MM-DD.json` array of messages per day, in the shape of the Web
//! API's (`crate::slack::SlackMessage`). Messages are rendered and threaded
//! exactly as the API adapter does.

use std::collections::HashMap;
use std::path::Path;

use ah_domain_types::conversation::{
    ConversationUnit, HistoryAuthorRole, HistoryReaction, MESSAGES_SOURCE,
};
use ah_local_db::history::SyncAccount;
use serde::Deserialize;

use super::{ExportParser, ExportWalk, ParsedExport, is_self, read_export_json};
use crate::attachments::{attachment, extract_text};
use crate::error::AdapterError;
use crate::markdown::slack_to_markdown;
use crate::model::{ConversationHead, DraftMessage, assemble, by_day};
use crate::slack::{SlackMessage, SlackUser, ts_instant};

/// The platform name.
pub const PLATFORM: &str = "slack";

/// The Slack export parser.
#[derive(Debug, Default, Clone, Copy)]
pub struct SlackExport;

#[derive(Debug, Deserialize)]
struct ExportChannel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    members: Vec<String>,
}

impl ExportParser for SlackExport {
    fn platform(&self) -> &'static str {
        PLATFORM
    }

    fn parse(
        &self,
        root: &Path,
        account: &SyncAccount,
        self_names: &[String],
    ) -> Result<ParsedExport, AdapterError> {
        let mut files = Vec::new();
        let users_path = root.join("users.json");
        let users: Vec<SlackUser> = if users_path.is_file() {
            files.push(users_path.clone());
            read_export_json(PLATFORM, root, &users_path)?
        } else {
            Vec::new()
        };
        let names: HashMap<String, String> = users
            .iter()
            .filter_map(|user| user.display().map(|name| (user.id.clone(), name)))
            .collect();
        let mut channels: Vec<(ExportChannel, &'static str)> = Vec::new();
        for (file, kind) in [
            ("channels.json", "channel"),
            ("groups.json", "channel"),
            ("mpims.json", "group"),
            ("dms.json", "dm"),
        ] {
            let path = root.join(file);
            if path.is_file() {
                files.push(path.clone());
                let listed: Vec<ExportChannel> = read_export_json(PLATFORM, root, &path)?;
                channels.extend(listed.into_iter().map(|channel| (channel, kind)));
            }
        }
        if channels.is_empty() {
            return Err(AdapterError::malformed(
                PLATFORM,
                format!(
                    "{} has no channels.json: not a Slack export",
                    root.display()
                ),
            ));
        }
        let channel_names: HashMap<String, String> = channels
            .iter()
            .filter_map(|(c, _)| c.name.clone().map(|n| (c.id.clone(), n)))
            .collect();
        let self_ids: Vec<&String> = users
            .iter()
            .filter(|user| {
                user.display().is_some_and(|name| is_self(&name, self_names))
                    || user.name.as_deref().is_some_and(|name| is_self(name, self_names))
            })
            .map(|user| &user.id)
            .collect();
        let mut conversations = Vec::new();
        // One walk for every channel's directory: the export's bound on
        // entries holds for all of them together.
        let mut walk = ExportWalk::new(PLATFORM, root);
        for (channel, kind) in &channels {
            let dir_name = channel.name.clone().unwrap_or_else(|| channel.id.clone());
            // A directory name is the export's own; nothing outside the root
            // is read.
            if dir_name.contains(['/', '\\']) || dir_name == ".." || dir_name == "." {
                continue;
            }
            let dir = root.join(&dir_name);
            if !dir.is_dir() {
                continue;
            }
            let mut drafts = Vec::new();
            for day_file in walk.list_dir(&dir)? {
                if day_file.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                files.push(day_file.clone());
                let messages: Vec<SlackMessage> = read_export_json(PLATFORM, root, &day_file)?;
                for message in messages {
                    let Some(at) = ts_instant(&message.ts) else {
                        continue;
                    };
                    let body =
                        slack_to_markdown(&message.text, &|id| names.get(id).cloned(), &|id| {
                            channel_names.get(id).cloned()
                        });
                    let author_name = message
                        .user
                        .as_ref()
                        .and_then(|user| names.get(user).cloned())
                        .or(message.username.clone());
                    let role = if message.user.as_ref().is_some_and(|u| self_ids.contains(&u)) {
                        HistoryAuthorRole::SelfUser
                    } else if message.bot_id.is_some() || message.subtype.is_some() {
                        HistoryAuthorRole::Bot
                    } else {
                        HistoryAuthorRole::OtherHuman
                    };
                    let reply_of = message.thread_ts.clone().filter(|root| *root != message.ts);
                    drafts.push(DraftMessage {
                        id: message.ts.clone(),
                        author_id: message
                            .user
                            .clone()
                            .or(message.bot_id.clone())
                            .unwrap_or_else(|| "unknown".to_string()),
                        author_name,
                        role,
                        body,
                        at,
                        reply_to: reply_of.clone(),
                        thread: reply_of,
                        edited_at: message
                            .edited
                            .as_ref()
                            .and_then(|e| e.ts.as_deref())
                            .and_then(ts_instant),
                        reactions: message
                            .reactions
                            .iter()
                            .map(|r| HistoryReaction {
                                label: format!(":{}:", r.name),
                                count: r.count,
                            })
                            .collect(),
                        attachments: message
                            .files
                            .iter()
                            .map(|file| {
                                let name =
                                    file.name.clone().or(file.title.clone()).unwrap_or_default();
                                let text = file
                                    .plain_text
                                    .as_deref()
                                    .or(file.preview.as_deref())
                                    .and_then(|t| {
                                        extract_text(&name, Some("text/plain"), t.as_bytes())
                                    });
                                attachment(
                                    &name,
                                    file.mimetype.as_deref(),
                                    file.permalink.as_deref(),
                                    text,
                                )
                            })
                            .collect(),
                    });
                }
            }
            let title = match *kind {
                "dm" => {
                    let peers: Vec<String> = channel
                        .members
                        .iter()
                        .filter(|m| !self_ids.contains(m))
                        .map(|m| names.get(m).cloned().unwrap_or_else(|| m.clone()))
                        .collect();
                    format!("Direct message with {}", peers.join(", "))
                }
                "group" => format!("Group message {dir_name}"),
                _ => format!("#{dir_name}"),
            };
            for (day, messages) in by_day(drafts) {
                conversations.push(assemble(
                    MESSAGES_SOURCE,
                    account,
                    ConversationHead {
                        platform_id: format!("{}/{day}", channel.id),
                        title: format!("{title} · {day}"),
                        unit: ConversationUnit::SlidingWindow,
                        url: None,
                        participants: Vec::new(),
                    },
                    &channel.id,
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
