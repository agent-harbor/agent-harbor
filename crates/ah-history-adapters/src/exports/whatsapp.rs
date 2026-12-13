// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp's "Export chat" text files
//! (<https://faq.whatsapp.com/1180414079177245>): one `.txt` per chat (named
//! `WhatsApp Chat with <name>.txt`, or `_chat.txt` inside a folder named
//! after the chat), with or without the media beside it. `path` names such a
//! file, or a directory holding them (and folders of them). A `.txt` file in
//! such a directory is a chat only when its start holds a message header:
//! the text files attached to a chat lie beside it under the same extension.
//!
//! The two layouts the apps write are read:
//!
//! - iOS: `[20/10/2026, 08:15:02] Name: text`;
//! - Android: `20/10/2026, 08:15 - Name: text`, or with a 12-hour clock
//!   (`10/20/26, 8:15 AM - Name: text`).
//!
//! A line that does not start with a date continues the message before it.
//! The date order (day or month first) is decided per file: a first number
//! above 12 means day first, a second one above 12 month first, and day
//! first otherwise. The times carry no zone and are read as UTC. A line
//! without `Name: ` is a system message (`bot`). An attached file
//! (`<attached: …>`, `… (file attached)`) is named, and read for its text when
//! it is beside the chat file and its name says it is text, and then only
//! its first MiB ([`read_export_attachment`]).
//!
//! An export carries no ids: a message's id is a stable hash of its time,
//! author and text, so a later export of the same chat merges with the
//! earlier one. The chat's name is its id, so a renamed chat starts a new
//! conversation.

use std::path::{Path, PathBuf};

use ah_domain_types::conversation::{ConversationUnit, HistoryAuthorRole, MESSAGES_SOURCE};
use ah_local_db::history::SyncAccount;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};

use super::{
    ExportParser, ExportWalk, ParsedExport, is_self, read_export_attachment, read_export_file,
    read_export_prefix,
};
use crate::attachments::{attachment, extract_text, is_text};
use crate::error::AdapterError;
use crate::model::{ConversationHead, DraftMessage, assemble, by_day};

/// The platform name.
pub const PLATFORM: &str = "whatsapp";

/// The WhatsApp export parser.
#[derive(Debug, Default, Clone, Copy)]
pub struct WhatsappExport;

/// A message line's header, before the date order is known.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Header {
    date: (u32, u32, u32),
    time: NaiveTime,
    rest: String,
}

/// 64-bit FNV-1a: a stable hash (unlike the standard library's).
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn parse_date(raw: &str) -> Option<(u32, u32, u32)> {
    let parts: Vec<&str> = raw.split(['/', '.', '-']).map(str::trim).collect();
    if parts.len() != 3
        || parts.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    Some((
        parts[0].parse().ok()?,
        parts[1].parse().ok()?,
        parts[2].parse().ok()?,
    ))
}

fn parse_time(raw: &str) -> Option<NaiveTime> {
    let cleaned = raw.replace(['\u{202f}', '\u{a0}'], " ");
    let cleaned = cleaned.trim();
    let (clock, meridiem) = match cleaned.rsplit_once(' ') {
        Some((clock, m)) if m.eq_ignore_ascii_case("am") || m.eq_ignore_ascii_case("pm") => {
            (clock.trim(), Some(m.to_ascii_lowercase()))
        }
        _ => (cleaned, None),
    };
    let numbers: Vec<u32> = clock.split(':').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    let (mut hour, minute, second) = match numbers.as_slice() {
        [h, m] => (*h, *m, 0),
        [h, m, s] => (*h, *m, *s),
        _ => return None,
    };
    match meridiem.as_deref() {
        Some("pm") if hour < 12 => hour += 12,
        Some("am") if hour == 12 => hour = 0,
        _ => {}
    }
    NaiveTime::from_hms_opt(hour, minute, second)
}

/// The header of a message line, when the line starts a message.
fn header(line: &str) -> Option<Header> {
    let line = line.trim_start_matches(['\u{200e}', '\u{200f}', '\u{feff}']);
    let (stamp, rest) = if let Some(inner) = line.strip_prefix('[') {
        let (stamp, rest) = inner.split_once(']')?;
        (stamp, rest.trim_start())
    } else {
        let (stamp, rest) = line.split_once(" - ")?;
        (stamp, rest)
    };
    let (date, time) = stamp.split_once(',')?;
    Some(Header {
        date: parse_date(date)?,
        time: parse_time(time)?,
        rest: rest.to_string(),
    })
}

fn resolve_date((a, b, c): (u32, u32, u32), day_first: bool) -> Option<NaiveDate> {
    let year = if c < 100 { 2000 + c } else { c };
    let (day, month) = if day_first { (a, b) } else { (b, a) };
    NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)
}

/// The chat's name from its file.
fn chat_name(file: &Path) -> String {
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("chat");
    if stem == "_chat" {
        if let Some(parent) = file.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) {
            return parent
                .trim_start_matches("WhatsApp Chat - ")
                .trim_start_matches("WhatsApp Chat with ")
                .to_string();
        }
    }
    stem.trim_start_matches("WhatsApp Chat with ")
        .trim_start_matches("WhatsApp Chat - ")
        .to_string()
}

/// The file a message attaches, when it names one.
fn attached_file(text: &str) -> Option<String> {
    let text = text.trim().trim_start_matches(['\u{200e}', '\u{200f}']);
    if let Some(inner) = text.strip_prefix("<attached: ") {
        return inner.strip_suffix('>').map(str::to_string);
    }
    text.strip_suffix(" (file attached)").map(|name| name.trim().to_string())
}

/// The directory an export at `path` is read within: the directory itself,
/// or a chat file's own directory (where its attached files lie).
fn export_root(path: &Path) -> PathBuf {
    if path.is_file() {
        path.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        path.to_path_buf()
    }
}

/// How much of a `.txt` file found in an export's directories is read to
/// tell a chat from a text file attached to one.
const CHAT_SNIFF_BYTES: u64 = 8 * 1024;

/// Whether the `.txt` file at `path` is an exported chat rather than a text
/// file attached to one, which the export keeps beside it under the same
/// extension: a chat starts with a message header, so a line of its first
/// [`CHAT_SNIFF_BYTES`] is one. Only that much is read, so an attachment of
/// any size is never read whole to find out (it is read for its text, up to
/// its own bound, by the message that attaches it).
fn is_chat(root: &Path, path: &Path) -> Result<bool, AdapterError> {
    let start = read_export_prefix(PLATFORM, root, path, CHAT_SNIFF_BYTES)?;
    Ok(String::from_utf8_lossy(&start).lines().any(|line| header(line).is_some()))
}

/// The chat files at `path`, inside `root`: `path` itself when it names a
/// file, else the `.txt` files in it and in its folders (which may also be
/// text attachments; see [`is_chat`]).
fn chat_files(root: &Path, path: &Path) -> Result<Vec<PathBuf>, AdapterError> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut out = Vec::new();
    // One walk for the directory and its folders: the export's bound on
    // entries holds for all of them together.
    let mut walk = ExportWalk::new(PLATFORM, root);
    for entry in walk.list_dir(path)? {
        let Ok(metadata) = std::fs::symlink_metadata(&entry) else {
            continue;
        };
        if metadata.is_file() && entry.extension().and_then(|e| e.to_str()) == Some("txt") {
            out.push(entry);
        } else if metadata.is_dir() {
            for nested in walk.list_dir(&entry)? {
                if std::fs::symlink_metadata(&nested).is_ok_and(|m| m.is_file())
                    && nested.extension().and_then(|e| e.to_str()) == Some("txt")
                {
                    out.push(nested);
                }
            }
        }
    }
    Ok(out)
}

impl ExportParser for WhatsappExport {
    fn platform(&self) -> &'static str {
        PLATFORM
    }

    fn parse(
        &self,
        path: &Path,
        account: &SyncAccount,
        self_names: &[String],
    ) -> Result<ParsedExport, AdapterError> {
        let root = export_root(path);
        let files = chat_files(&root, path)?;
        if files.is_empty() {
            return Err(AdapterError::malformed(
                PLATFORM,
                format!("{} holds no exported chat (.txt)", path.display()),
            ));
        }
        let named = path.is_file();
        let mut read = Vec::new();
        let mut conversations = Vec::new();
        for file in &files {
            read.push(file.clone());
            // A `.txt` found in a directory may be a text attachment: only a
            // chat is read whole (a file the account names is its chat).
            if !named && !is_chat(&root, file)? {
                continue;
            }
            let bytes = read_export_file(PLATFORM, &root, file)?;
            let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
            // Messages: (header, continuation lines).
            let mut messages: Vec<(Header, String)> = Vec::new();
            for line in text.lines() {
                match header(line) {
                    Some(head) => messages.push((head, String::new())),
                    None => {
                        if let Some((_, more)) = messages.last_mut() {
                            more.push('\n');
                            more.push_str(line);
                        }
                    }
                }
            }
            if messages.is_empty() {
                continue;
            }
            let day_first = if messages.iter().any(|(h, _)| h.date.0 > 12) {
                true
            } else {
                !messages.iter().any(|(h, _)| h.date.1 > 12)
            };
            let chat = chat_name(file);
            let dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
            let mut drafts = Vec::new();
            for (head, more) in messages {
                let Some(date) = resolve_date(head.date, day_first) else {
                    continue;
                };
                let at: DateTime<Utc> = date.and_time(head.time).and_utc();
                let (author, body) = match head.rest.split_once(": ") {
                    Some((author, body)) if !author.trim().is_empty() => {
                        (Some(author.trim().to_string()), format!("{body}{more}"))
                    }
                    _ => (None, format!("{}{more}", head.rest)),
                };
                let role = match &author {
                    None => HistoryAuthorRole::Bot,
                    Some(name) if is_self(name, self_names) => HistoryAuthorRole::SelfUser,
                    Some(_) => HistoryAuthorRole::OtherHuman,
                };
                let mut attachments = Vec::new();
                let mut body = body;
                if let Some(name) = attached_file(&body) {
                    let beside = dir.join(&name);
                    // Its name decides whether it is text before a byte of
                    // it is read, and a text file is read only up to the
                    // attachment bound.
                    let text = (!name.contains(['/', '\\']) && is_text(&name, None))
                        .then_some(&beside)
                        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
                        .and_then(|p| {
                            read.push(p.clone());
                            read_export_attachment(PLATFORM, &root, p).ok()
                        })
                        .and_then(|bytes| extract_text(&name, None, &bytes));
                    attachments.push(attachment(&name, None, None, text));
                    body = String::new();
                }
                let author_id = author.clone().unwrap_or_else(|| "system".to_string());
                let id = format!(
                    "{}-{:016x}",
                    at.timestamp(),
                    fnv1a(format!("{author_id}\u{0}{body}").as_bytes())
                );
                drafts.push(DraftMessage {
                    id,
                    author_id,
                    author_name: author,
                    role,
                    body: body.trim_start_matches(['\u{200e}', '\u{200f}']).to_string(),
                    at,
                    reply_to: None,
                    thread: None,
                    edited_at: None,
                    reactions: Vec::new(),
                    attachments,
                });
            }
            for (day, messages) in by_day(drafts) {
                conversations.push(assemble(
                    MESSAGES_SOURCE,
                    account,
                    ConversationHead {
                        platform_id: format!("{chat}/{day}"),
                        title: format!("{chat} · {day}"),
                        unit: ConversationUnit::SlidingWindow,
                        url: None,
                        participants: Vec::new(),
                    },
                    &chat,
                    messages,
                ));
            }
        }
        Ok(ParsedExport {
            conversations,
            files: read,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both layouts' headers parse, with 24- and 12-hour clocks, and the
    /// date order is decided from the numbers.
    #[test]
    fn both_layouts_and_clocks_parse() {
        let ios = header("\u{200e}[20/10/2026, 08:15:02] Fixture Bea: hello").expect("ios");
        assert_eq!(ios.date, (20, 10, 2026));
        assert_eq!(ios.time, NaiveTime::from_hms_opt(8, 15, 2).expect("time"));
        assert_eq!(ios.rest, "Fixture Bea: hello");
        let android = header("10/20/26, 8:15\u{202f}PM - Fixture Ada: hi").expect("android");
        assert_eq!(
            android.time,
            NaiveTime::from_hms_opt(20, 15, 0).expect("time")
        );
        assert_eq!(
            resolve_date(android.date, false),
            NaiveDate::from_ymd_opt(2026, 10, 20)
        );
        assert!(header("just a continuation line").is_none());
        assert!(header("[not, a date] x").is_none());
        assert_eq!(
            attached_file("<attached: 0001-notes.txt>").as_deref(),
            Some("0001-notes.txt")
        );
        assert_eq!(
            attached_file("IMG-1.jpg (file attached)").as_deref(),
            Some("IMG-1.jpg")
        );
        assert_eq!(
            chat_name(Path::new("/x/WhatsApp Chat with Fixture Bea.txt")),
            "Fixture Bea"
        );
        assert_eq!(
            chat_name(Path::new("/x/WhatsApp Chat - Family/_chat.txt")),
            "Family"
        );
        assert_eq!(fnv1a(b"stable"), fnv1a(b"stable"));
    }
}
