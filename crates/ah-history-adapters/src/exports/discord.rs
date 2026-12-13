// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Discord data package (<https://support.discord.com/hc/en-us/articles/360004027692>),
//! unzipped: its `messages/` directory holds `index.json` (channel id →
//! name) and one directory per channel (`c<id>/`, or `<id>/` in older
//! packages) with `channel.json` (`{id, type, name, guild: {name}}`) and the
//! messages, as `messages.json` (`[{ID, Timestamp, Contents, Attachments}]`)
//! or, in older packages, `messages.csv` with the same columns.
//!
//! A data package holds only the messages the user sent, so every message is
//! the user's own. Discord's Markdown is already Markdown; user mentions
//! (`<@123>`) stay ids, since the package does not name other users.
//!
//! The adapter reads exports rather than the API: reading a user's history
//! through the API with the user's own token is self-botting, which
//! Discord's terms forbid (<https://support.discord.com/hc/en-us/articles/115002192352>).

use std::collections::HashMap;
use std::path::Path;

use ah_domain_types::conversation::{ConversationUnit, HistoryAuthorRole, MESSAGES_SOURCE};
use ah_local_db::history::SyncAccount;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::Deserialize;

use super::{ExportParser, ExportWalk, ParsedExport, read_export_file, read_export_json};
use crate::attachments::attachment;
use crate::error::AdapterError;
use crate::model::{ConversationHead, DraftMessage, assemble, by_day};

/// The platform name.
pub const PLATFORM: &str = "discord";

/// The Discord data package parser.
#[derive(Debug, Default, Clone, Copy)]
pub struct DiscordExport;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PackageMessage {
    #[serde(rename = "ID")]
    id: serde_json::Value,
    timestamp: String,
    #[serde(default)]
    contents: String,
    #[serde(default)]
    attachments: String,
}

#[derive(Debug, Default, Deserialize)]
struct ChannelInfo {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    guild: Option<GuildInfo>,
}

#[derive(Debug, Default, Deserialize)]
struct GuildInfo {
    #[serde(default)]
    name: Option<String>,
}

/// A package timestamp (`2026-10-20 08:00:00`, with optional fractional
/// seconds and offset).
fn timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if let Ok(at) = DateTime::parse_from_rfc3339(&raw.replacen(' ', "T", 1)) {
        return Some(at.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(at) = DateTime::parse_from_str(raw, format) {
            return Some(at.with_timezone(&Utc));
        }
        if let Ok(at) = NaiveDateTime::parse_from_str(raw, format) {
            return Some(at.and_utc());
        }
    }
    None
}

/// Parse a package's `messages.csv` (RFC 4180 quoting).
fn parse_csv(text: &str) -> Vec<PackageMessage> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', true) => quoted = false,
            ('"', false) if field.is_empty() => quoted = true,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\n', false) => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            ('\r', false) => {}
            (c, _) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    let mut rows = rows.into_iter();
    let Some(header) = rows.next() else {
        return Vec::new();
    };
    let column = |name: &str| header.iter().position(|h| h.trim().eq_ignore_ascii_case(name));
    let (Some(id), Some(at)) = (column("ID"), column("Timestamp")) else {
        return Vec::new();
    };
    let contents = column("Contents");
    let attachments = column("Attachments");
    rows.filter(|r| r.len() > id.max(at))
        .map(|r| PackageMessage {
            id: serde_json::Value::String(r[id].clone()),
            timestamp: r[at].clone(),
            contents: contents.and_then(|c| r.get(c).cloned()).unwrap_or_default(),
            attachments: attachments.and_then(|c| r.get(c).cloned()).unwrap_or_default(),
        })
        .collect()
}

impl ExportParser for DiscordExport {
    fn platform(&self) -> &'static str {
        PLATFORM
    }

    fn parse(
        &self,
        path: &Path,
        account: &SyncAccount,
        _self_names: &[String],
    ) -> Result<ParsedExport, AdapterError> {
        let messages_dir = if path.join("messages").is_dir() {
            path.join("messages")
        } else {
            path.to_path_buf()
        };
        let mut files = Vec::new();
        let index_path = messages_dir.join("index.json");
        let index: HashMap<String, Option<String>> = if index_path.is_file() {
            files.push(index_path.clone());
            read_export_json(PLATFORM, path, &index_path)?
        } else {
            HashMap::new()
        };
        let mut conversations = Vec::new();
        let mut found_any = false;
        for dir in ExportWalk::new(PLATFORM, path).list_dir(&messages_dir)? {
            if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            let channel_file = dir.join("channel.json");
            if !channel_file.is_file() {
                continue;
            }
            found_any = true;
            files.push(channel_file.clone());
            let info: ChannelInfo = read_export_json(PLATFORM, path, &channel_file)?;
            let dir_id = dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.trim_start_matches('c').to_string())
                .unwrap_or_default();
            let channel_id = info.id.clone().unwrap_or(dir_id);
            let messages: Vec<PackageMessage> = if dir.join("messages.json").is_file() {
                files.push(dir.join("messages.json"));
                read_export_json(PLATFORM, path, &dir.join("messages.json"))?
            } else if dir.join("messages.csv").is_file() {
                files.push(dir.join("messages.csv"));
                let bytes = read_export_file(PLATFORM, path, &dir.join("messages.csv"))?;
                parse_csv(&String::from_utf8_lossy(&bytes))
            } else {
                Vec::new()
            };
            let title = match (&info.name, info.guild.as_ref().and_then(|g| g.name.clone())) {
                (Some(name), Some(guild)) => format!("#{name} in {guild}"),
                (Some(name), None) => name.clone(),
                _ => index
                    .get(&channel_id)
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| format!("Channel {channel_id}")),
            };
            let drafts: Vec<DraftMessage> = messages
                .into_iter()
                .filter_map(|message| {
                    let at = timestamp(&message.timestamp)?;
                    let id = match &message.id {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let attachments = message
                        .attachments
                        .split_whitespace()
                        .filter(|url| url.starts_with("https://"))
                        .map(|url| {
                            let name = url.rsplit('/').next().unwrap_or("attachment");
                            let name = name.split('?').next().unwrap_or(name);
                            attachment(name, None, Some(url), None)
                        })
                        .collect();
                    Some(DraftMessage {
                        id,
                        author_id: account.account_id.clone(),
                        author_name: account.label.clone(),
                        role: HistoryAuthorRole::SelfUser,
                        body: message.contents,
                        at,
                        reply_to: None,
                        thread: None,
                        edited_at: None,
                        reactions: Vec::new(),
                        attachments,
                    })
                })
                .collect();
            for (day, messages) in by_day(drafts) {
                conversations.push(assemble(
                    MESSAGES_SOURCE,
                    account,
                    ConversationHead {
                        platform_id: format!("{channel_id}/{day}"),
                        title: format!("{title} · {day}"),
                        unit: ConversationUnit::SlidingWindow,
                        url: None,
                        participants: Vec::new(),
                    },
                    &channel_id,
                    messages,
                ));
            }
        }
        if !found_any {
            return Err(AdapterError::malformed(
                PLATFORM,
                format!(
                    "{} holds no channel: not a Discord data package",
                    path.display()
                ),
            ));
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

    /// The package's CSV (quoted fields, embedded commas, quotes and
    /// newlines) and its timestamp forms parse.
    #[test]
    fn package_csv_and_timestamps_parse() {
        let rows = parse_csv(
            "ID,Timestamp,Contents,Attachments\r\n\
             101,2026-10-20 08:00:00.123000+00:00,\"hello, \"\"world\"\"\nsecond line\",\r\n\
             102,2026-10-20 09:00:00,plain,https://cdn.example/a/notes.txt\r\n",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].contents, "hello, \"world\"\nsecond line");
        assert_eq!(rows[1].attachments, "https://cdn.example/a/notes.txt");
        assert_eq!(
            timestamp(&rows[0].timestamp).map(|t| t.timestamp()),
            Some(1_792_483_200)
        );
        assert_eq!(
            timestamp("2026-10-20 09:00:00").map(|t| t.timestamp()),
            Some(1_792_486_800)
        );
        assert!(timestamp("yesterday").is_none());
    }
}
