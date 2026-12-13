// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Apple Messages (iMessage and SMS) from the local store the Messages app
//! keeps, `~/Library/Messages/chat.db`, into the `messages` source.
//!
//! **A helper process reads the store.** `chat.db` is a foreign SQLite
//! database: same-user malware can write it, and the history key must never
//! share a process with the parse of such a file
//! (`specs/Encrypted-Chat-History-Database.md`, the SDS2 condition the
//! `ah_foreign_sqlite::isolation` tripwire enforces). So the daemon does not
//! open it: [`AppleMessagesAdapter`] spawns a helper (`ah history
//! read-apple-messages`, [`HelperCommand`]) that opens the store with
//! `ah_foreign_sqlite`'s hardened read-only open, leaving no side file
//! (the Messages app owns the store), reads one page of messages after a
//! `ROWID` with fixed SQL ([`read_store_page`]), and prints it as JSON
//! ([`StorePage`]). The daemon bounds the helper's output and time, drains
//! its output and error output at once (so a helper that fills one pipe
//! while the daemon reads the other cannot hang the sync), and builds the
//! conversations from the page.
//!
//! **What is read.** Each message's text (the `text` column, or, when the
//! Messages app left it empty, the string inside its `attributedBody`
//! typedstream), time (`date`, nanoseconds since 2001-01-01 since macOS
//! 10.13, seconds before), sender handle, `is_from_me`, its chat (one
//! conversation per chat and day), its thread originator (a reply), its
//! tapbacks (`associated_message_type` 2000–2005, summarized as reactions on
//! the message they target; their removals, 3000–3005, subtract), and its
//! attachments, read for their text only when the file lies inside the
//! store's own `Attachments` directory and is a regular file, so a planted
//! row cannot make the helper read a file elsewhere, and then only its first
//! MiB, however large the file.
//!
//! **Platform.** The store exists on macOS only, and reading it needs the
//! daemon's process to have Full Disk Access; the reader itself is portable
//! and is tested on every platform against an invented store.
//!
//! **Position.** The highest `ROWID` read; the final position keeps it, so a
//! later pass reads only newer messages.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_domain_types::conversation::{
    ConversationUnit, HistoryAuthorRole, HistoryReaction, MESSAGES_SOURCE,
};
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use serde::{Deserialize, Serialize};

use crate::attachments::{MAX_ATTACHMENT_BYTES, attachment, extract_text, is_text};
use crate::error::{AdapterError, scrub};
use crate::model::{
    ConversationHead, DraftMessage, assemble, by_day, decode_position, encode_position, instant_of,
    read_prefix,
};

/// The platform name.
pub const PLATFORM: &str = "imessage";
/// Messages per page.
pub const MESSAGES_PER_PAGE: usize = 500;
/// The largest page the daemon accepts from the helper (64 MiB).
pub const MAX_HELPER_OUTPUT: usize = 64 * 1024 * 1024;
/// How long the helper may take for one page.
pub const HELPER_TIMEOUT: Duration = Duration::from_secs(120);
/// The most of the helper's error output kept, for the error a failed run
/// ends with; the rest is read and dropped.
pub const MAX_HELPER_ERRORS: u64 = 4096;
/// Seconds between the Unix epoch and Apple's (2001-01-01T00:00:00Z).
const APPLE_EPOCH_OFFSET: i64 = 978_307_200;

/// One attachment of a stored message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreAttachment {
    /// Its name.
    pub name: String,
    /// Its media type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// Its text, when it is a text file inside the store's attachments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// One stored message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreMessage {
    /// Its `ROWID`.
    pub rowid: i64,
    /// Its `guid`.
    pub guid: String,
    /// Its text.
    pub text: String,
    /// Its time (Unix seconds).
    pub at: i64,
    /// Whether the user sent it.
    pub from_me: bool,
    /// The sender's handle (a phone number or address), when not the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// Its chat's `guid`.
    pub chat: String,
    /// Its chat's display name, or its identifier.
    pub chat_name: String,
    /// The message it replies to (`thread_originator_guid`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// When it was last edited (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<i64>,
    /// Its attachments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<StoreAttachment>,
    /// Tapbacks on it, summarized.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reactions: BTreeMap<String, i64>,
}

/// One page of the store, as the helper prints it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorePage {
    /// The messages, by `ROWID`.
    pub messages: Vec<StoreMessage>,
    /// The highest `ROWID` read (tapbacks included).
    pub last_rowid: i64,
    /// Whether more rows follow.
    pub more: bool,
}

/// An Apple time (`date` columns) as Unix seconds.
fn apple_time(raw: i64) -> i64 {
    // The column is the store's to write: any `i64` must decode without
    // overflow (`i64::MIN` has no absolute value), so the helper never
    // panics on a row; an instant out of range is dropped later instead.
    let seconds = if raw.unsigned_abs() > 1_000_000_000_000 {
        raw / 1_000_000_000
    } else {
        raw
    };
    seconds.saturating_add(APPLE_EPOCH_OFFSET)
}

/// The string inside an `attributedBody` typedstream: the bytes after the
/// `NSString` class name, a `+` marker and a length (one byte, or `0x81` and
/// two little-endian bytes, or `0x82` and four).
pub fn attributed_body_text(blob: &[u8]) -> Option<String> {
    let marker = b"NSString";
    let start = blob.windows(marker.len()).position(|w| w == marker)? + marker.len();
    let rest = &blob[start..];
    let plus = rest.iter().take(16).position(|b| *b == b'+')?;
    let rest = &rest[plus + 1..];
    let (length, body) = match *rest.first()? {
        0x81 => (
            usize::from(u16::from_le_bytes([*rest.get(1)?, *rest.get(2)?])),
            &rest[3..],
        ),
        0x82 => (
            usize::try_from(u32::from_le_bytes([
                *rest.get(1)?,
                *rest.get(2)?,
                *rest.get(3)?,
                *rest.get(4)?,
            ]))
            .ok()?,
            &rest[5..],
        ),
        n => (usize::from(n), &rest[1..]),
    };
    let bytes = body.get(..length)?;
    String::from_utf8(bytes.to_vec()).ok()
}

/// The tapback a type names, and whether it removes one.
fn tapback(kind: i64) -> Option<(&'static str, i64)> {
    let label = match kind % 1000 {
        0 => "loved",
        1 => "liked",
        2 => "disliked",
        3 => "laughed",
        4 => "emphasized",
        5 => "questioned",
        _ => return None,
    };
    match kind / 1000 {
        2 => Some((label, 1)),
        3 => Some((label, -1)),
        _ => None,
    }
}

/// Read one page of the store at `path`: messages after `after_rowid`, at
/// most `limit` rows. This is the helper's work; the daemon never calls it.
///
/// # Errors
///
/// The store cannot be opened safely (it is not a SQLite database, fails its
/// integrity check, lacks the tables, or this process holds the history
/// key), or a query fails.
pub fn read_store_page(
    path: &Path,
    after_rowid: i64,
    limit: usize,
) -> Result<StorePage, AdapterError> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
    const TABLES: &[&str] = &[
        "message",
        "handle",
        "chat",
        "chat_message_join",
        "attachment",
        "message_attachment_join",
    ];
    let io = |detail: String| AdapterError::Io {
        platform: PLATFORM,
        detail: scrub(&detail),
    };
    let connection = open_foreign_sqlite(
        path,
        ForeignOpenOptions::new().without_side_files().checking_tables(TABLES),
    )
    .map_err(|error| io(error.to_string()))?;
    let attachments_root = path.parent().map(|dir| dir.join("Attachments"));
    let limit = i64::try_from(limit.clamp(1, 10_000)).unwrap_or(500);
    let mut statement = connection
        .prepare(
            "SELECT m.ROWID, m.guid, m.text, m.attributedBody, m.date, m.is_from_me, h.id, \
                    m.thread_originator_guid, m.associated_message_type, m.associated_message_guid, \
                    m.date_edited, c.guid, c.display_name, c.chat_identifier \
             FROM message m \
             JOIN chat_message_join cmj ON cmj.message_id = m.ROWID \
             JOIN chat c ON c.ROWID = cmj.chat_id \
             LEFT JOIN handle h ON h.ROWID = m.handle_id \
             WHERE m.ROWID > ?1 ORDER BY m.ROWID LIMIT ?2",
        )
        .map_err(|error| io(format!("chat.db: {error}")))?;
    struct Row {
        rowid: i64,
        guid: String,
        text: Option<String>,
        body: Option<Vec<u8>>,
        date: i64,
        from_me: bool,
        handle: Option<String>,
        originator: Option<String>,
        kind: i64,
        target: Option<String>,
        edited: i64,
        chat: String,
        chat_name: Option<String>,
        chat_identifier: Option<String>,
    }
    let rows = statement
        .query_map(rusqlite::params![after_rowid, limit + 1], |row| {
            Ok(Row {
                rowid: row.get(0)?,
                guid: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                text: row.get(2)?,
                body: row.get(3)?,
                date: row.get::<_, Option<i64>>(4)?.unwrap_or_default(),
                from_me: row.get::<_, Option<i64>>(5)?.unwrap_or_default() != 0,
                handle: row.get(6)?,
                originator: row.get(7)?,
                kind: row.get::<_, Option<i64>>(8)?.unwrap_or_default(),
                target: row.get(9)?,
                edited: row.get::<_, Option<i64>>(10)?.unwrap_or_default(),
                chat: row.get::<_, Option<String>>(11)?.unwrap_or_default(),
                chat_name: row.get(12)?,
                chat_identifier: row.get(13)?,
            })
        })
        .map_err(|error| io(format!("chat.db: {error}")))?
        .collect::<Result<Vec<Row>, _>>()
        .map_err(|error| io(format!("chat.db: {error}")))?;
    let more = rows.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    let rows: Vec<Row> =
        rows.into_iter().take(usize::try_from(limit).unwrap_or(usize::MAX)).collect();
    let last_rowid = rows.last().map_or(after_rowid, |row| row.rowid);
    let mut messages: Vec<StoreMessage> = Vec::new();
    let mut reactions: Vec<(String, &'static str, i64)> = Vec::new();
    let mut attachment_query = connection
        .prepare(
            "SELECT a.filename, a.mime_type, a.transfer_name FROM attachment a \
             JOIN message_attachment_join maj ON maj.attachment_id = a.ROWID \
             WHERE maj.message_id = ?1",
        )
        .map_err(|error| io(format!("chat.db: {error}")))?;
    for row in rows {
        if let Some((label, delta)) = tapback(row.kind) {
            if let Some(target) = row.target.as_deref() {
                // `p:<part>/<guid>` or `bp:<guid>`.
                let guid = target.rsplit('/').next().unwrap_or(target);
                let guid = guid.strip_prefix("bp:").unwrap_or(guid).to_string();
                reactions.push((guid, label, delta));
            }
            continue;
        }
        let text = row
            .text
            .filter(|t| !t.trim().is_empty())
            .or_else(|| row.body.as_deref().and_then(attributed_body_text))
            .unwrap_or_default()
            .replace('\u{fffc}', "");
        let mut attachments = Vec::new();
        let found = attachment_query
            .query_map([row.rowid], |a| {
                Ok((
                    a.get::<_, Option<String>>(0)?,
                    a.get::<_, Option<String>>(1)?,
                    a.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(|error| io(format!("chat.db: {error}")))?;
        for item in found {
            let (filename, media_type, transfer) =
                item.map_err(|error| io(format!("chat.db: {error}")))?;
            let name = transfer
                .clone()
                .or_else(|| {
                    filename.as_deref().and_then(|f| f.rsplit('/').next()).map(str::to_string)
                })
                .unwrap_or_else(|| "attachment".to_string());
            let text = match (&attachments_root, filename.as_deref()) {
                (Some(root), Some(filename)) if is_text(&name, media_type.as_deref()) => {
                    read_attachment(root, filename)
                        .and_then(|bytes| extract_text(&name, media_type.as_deref(), &bytes))
                }
                _ => None,
            };
            attachments.push(StoreAttachment {
                name,
                media_type,
                text,
            });
        }
        messages.push(StoreMessage {
            rowid: row.rowid,
            guid: row.guid,
            text,
            at: apple_time(row.date),
            from_me: row.from_me,
            handle: (!row.from_me).then_some(row.handle).flatten(),
            chat_name: row
                .chat_name
                .filter(|n| !n.trim().is_empty())
                .or(row.chat_identifier)
                .unwrap_or_else(|| row.chat.clone()),
            chat: row.chat,
            reply_to: row.originator.filter(|o| !o.is_empty()),
            edited_at: (row.edited != 0).then(|| apple_time(row.edited)),
            attachments,
            reactions: BTreeMap::new(),
        });
    }
    for (guid, label, delta) in reactions {
        if let Some(message) = messages.iter_mut().find(|m| m.guid == guid) {
            let count = message.reactions.entry(label.to_string()).or_default();
            *count = (*count + delta).max(0);
        }
    }
    for message in &mut messages {
        message.reactions.retain(|_, count| *count > 0);
    }
    Ok(StorePage {
        messages,
        last_rowid,
        more,
    })
}

/// The start of an attachment, its first [`MAX_ATTACHMENT_BYTES`] bytes at
/// most, when `filename` (as the store records it, often
/// `~/Library/Messages/Attachments/…`) is a regular file inside `root`.
///
/// The text is decided and extracted from that prefix (SDS9: "at most 1 MiB
/// read"), so the rest of the file is never read: the read itself is
/// bounded, not a size checked before it, which the file could outgrow
/// before the read.
fn read_attachment(root: &Path, filename: &str) -> Option<Vec<u8>> {
    let home_relative = filename.strip_prefix("~/");
    let path = match (home_relative, std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(filename),
    };
    let root = std::fs::canonicalize(root).ok()?;
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let resolved = std::fs::canonicalize(&path).ok()?;
    if !resolved.starts_with(&root) {
        return None;
    }
    let file = std::fs::File::open(resolved).ok()?;
    // What is read is the file opened, so its own metadata decides.
    let opened = file.metadata().ok()?;
    if !opened.is_file() {
        return None;
    }
    read_prefix(file, MAX_ATTACHMENT_BYTES as u64, opened.len()).ok()
}

/// The helper program and the arguments before `--path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperCommand {
    /// The program (the `ah` binary).
    pub program: PathBuf,
    /// The arguments that select the reader (`history read-apple-messages`).
    pub args: Vec<OsString>,
}

impl HelperCommand {
    /// The running `ah` binary's reader.
    ///
    /// # Errors
    ///
    /// When the running binary's path is unknown.
    pub fn current_ah() -> Result<Self, AdapterError> {
        Ok(Self {
            program: std::env::current_exe()
                .map_err(|error| AdapterError::Config(format!("the ah binary: {error}")))?,
            args: vec!["history".into(), "read-apple-messages".into()],
        })
    }
}

/// The helper's page: its standard output, at most [`MAX_HELPER_OUTPUT`]
/// bytes.
async fn read_helper_page(
    mut stdout: impl tokio::io::AsyncRead + Unpin,
) -> Result<Vec<u8>, AdapterError> {
    use tokio::io::AsyncReadExt as _;
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = stdout.read(&mut chunk).await.map_err(|error| AdapterError::Io {
            platform: PLATFORM,
            detail: format!("the reader's output: {error}"),
        })?;
        if n == 0 {
            return Ok(out);
        }
        if out.len() + n > MAX_HELPER_OUTPUT {
            return Err(AdapterError::malformed(
                PLATFORM,
                format!("the reader's page is larger than {MAX_HELPER_OUTPUT} bytes"),
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

/// The helper's error output, read to its end so the helper never blocks on
/// it: the first [`MAX_HELPER_ERRORS`] bytes are kept, the rest dropped. It
/// only explains a failure, so a pipe that cannot be read ends the draining
/// with what was kept.
async fn drain_helper_errors(mut stderr: impl tokio::io::AsyncRead + Unpin) -> Vec<u8> {
    use tokio::io::AsyncReadExt as _;
    let mut kept = Vec::new();
    if (&mut stderr).take(MAX_HELPER_ERRORS).read_to_end(&mut kept).await.is_ok() {
        let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
    }
    kept
}

/// Run the helper for one page.
async fn run_helper(
    helper: &HelperCommand,
    path: &Path,
    after: i64,
    limit: usize,
) -> Result<StorePage, AdapterError> {
    let mut command = tokio::process::Command::new(&helper.program);
    command
        .args(&helper.args)
        .arg("--path")
        .arg(path)
        .arg("--after")
        .arg(after.to_string())
        .arg("--limit")
        .arg(limit.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|error| AdapterError::Config(format!("the Apple Messages reader: {error}")))?;
    let missing =
        |pipe: &str| AdapterError::Config(format!("the Apple Messages reader has no {pipe} pipe"));
    let stdout = child.stdout.take().ok_or_else(|| missing("output"))?;
    let stderr = child.stderr.take().ok_or_else(|| missing("error"))?;
    let read = async {
        // Both pipes are drained at once. A pipe holds only so much (64 KiB
        // on Linux, pipe(7)): a helper that fills its error output while the
        // daemon waits for the end of its page blocks on that write and
        // never ends the page, so reading one pipe to its end before the
        // other would hang the sync until the timeout. A failure to read the
        // page ends the run at once (the child is killed on drop).
        let (out, errors) = tokio::try_join!(read_helper_page(stdout), async {
            Ok(drain_helper_errors(stderr).await)
        })?;
        let status = child.wait().await.map_err(|error| AdapterError::Io {
            platform: PLATFORM,
            detail: format!("the reader: {error}"),
        })?;
        Ok::<_, AdapterError>((out, status, errors))
    };
    let (out, status, errors) =
        tokio::time::timeout(HELPER_TIMEOUT, read)
            .await
            .map_err(|_| AdapterError::Io {
                platform: PLATFORM,
                detail: "the reader timed out".to_string(),
            })??;
    if !status.success() {
        return Err(AdapterError::Io {
            platform: PLATFORM,
            detail: scrub(&format!(
                "the reader failed ({status}): {}",
                String::from_utf8_lossy(&errors).trim()
            )),
        });
    }
    serde_json::from_slice(&out).map_err(|error| AdapterError::malformed(PLATFORM, error))
}

/// Where an Apple Messages sync stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppleMessagesPosition {
    /// The highest `ROWID` read.
    #[serde(default)]
    pub after_rowid: i64,
}

/// The Apple Messages adapter (see the module documentation).
#[derive(Debug)]
pub struct AppleMessagesAdapter {
    helper: HelperCommand,
    path: PathBuf,
    account: SyncAccount,
    partition: String,
    per_page: usize,
}

impl AppleMessagesAdapter {
    /// The store at `path` of account `account_id`, read by `helper`.
    pub fn new(helper: HelperCommand, path: PathBuf, account_id: &str) -> Self {
        let account = SyncAccount {
            platform: PLATFORM.to_string(),
            account_id: account_id.to_string(),
            label: Some(account_id.to_string()),
        };
        Self {
            helper,
            path,
            partition: account.partition(),
            account,
            per_page: MESSAGES_PER_PAGE,
        }
    }

    /// The same adapter with another page size (tests).
    pub fn with_per_page(mut self, per_page: usize) -> Self {
        self.per_page = per_page.max(1);
        self
    }

    /// The conversations of a page.
    pub fn conversations_of(
        &self,
        page: StorePage,
    ) -> Vec<ah_domain_types::conversation::ConversationTranscript> {
        let mut chats: HashMap<String, (String, Vec<DraftMessage>)> = HashMap::new();
        for message in page.messages {
            let Some(at) = instant_of(message.at, 0) else {
                continue;
            };
            let author_id = if message.from_me {
                self.account.account_id.clone()
            } else {
                message.handle.clone().unwrap_or_else(|| "unknown".to_string())
            };
            let draft = DraftMessage {
                id: message.guid.clone(),
                author_name: Some(author_id.clone()),
                author_id,
                role: if message.from_me {
                    HistoryAuthorRole::SelfUser
                } else {
                    HistoryAuthorRole::OtherHuman
                },
                body: message.text,
                at,
                reply_to: message.reply_to.clone(),
                thread: message.reply_to,
                edited_at: message.edited_at.and_then(|s| instant_of(s, 0)),
                reactions: message
                    .reactions
                    .into_iter()
                    .map(|(label, count)| HistoryReaction {
                        label,
                        count: u32::try_from(count).unwrap_or(0),
                    })
                    .collect(),
                attachments: message
                    .attachments
                    .into_iter()
                    .map(|a| attachment(&a.name, a.media_type.as_deref(), None, a.text))
                    .collect(),
            };
            chats
                .entry(message.chat.clone())
                .or_insert_with(|| (message.chat_name.clone(), Vec::new()))
                .1
                .push(draft);
        }
        let mut chats: Vec<(String, (String, Vec<DraftMessage>))> = chats.into_iter().collect();
        chats.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = Vec::new();
        for (chat, (name, drafts)) in chats {
            for (day, messages) in by_day(drafts) {
                out.push(assemble(
                    MESSAGES_SOURCE,
                    &self.account,
                    ConversationHead {
                        platform_id: format!("{chat}/{day}"),
                        title: format!("{name} · {day}"),
                        unit: ConversationUnit::SlidingWindow,
                        url: None,
                        participants: Vec::new(),
                    },
                    &chat,
                    messages,
                ));
            }
        }
        out
    }

    /// One page (see the module documentation).
    ///
    /// # Errors
    ///
    /// The helper's, or a foreign position.
    pub async fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        let position: AppleMessagesPosition = decode_position(PLATFORM, position)?;
        let page = run_helper(
            &self.helper,
            &self.path,
            position.after_rowid,
            self.per_page,
        )
        .await?;
        let last = page.last_rowid.max(position.after_rowid);
        let complete = !page.more;
        Ok(AdapterPage {
            conversations: self.conversations_of(page),
            next_position: Some(encode_position(
                PLATFORM,
                &AppleMessagesPosition { after_rowid: last },
            )?),
            complete,
        })
    }
}

#[async_trait::async_trait]
impl HistoryAdapter for AppleMessagesAdapter {
    fn source(&self) -> &str {
        MESSAGES_SOURCE
    }

    fn partition(&self) -> Option<&str> {
        Some(&self.partition)
    }

    fn account(&self) -> Option<SyncAccount> {
        Some(self.account.clone())
    }

    async fn fetch_page(&self, position: Option<&str>) -> Result<AdapterPage, String> {
        self.page(position).await.map_err(AdapterError::into_seam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The typedstream string forms and Apple's two time scales.
    #[test]
    fn attributed_bodies_and_apple_times_decode() {
        let mut blob = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
        blob.push(5);
        blob.extend_from_slice(b"hello\x86\x84");
        assert_eq!(attributed_body_text(&blob).as_deref(), Some("hello"));
        let long = "x".repeat(300);
        let mut blob = b"..NSString\x01\x94\x84\x01+\x81".to_vec();
        blob.extend_from_slice(&300u16.to_le_bytes());
        blob.extend_from_slice(long.as_bytes());
        assert_eq!(attributed_body_text(&blob), Some(long));
        assert_eq!(attributed_body_text(b"no string here"), None);
        assert_eq!(
            attributed_body_text(b"NSString\x01+\x09short"),
            None,
            "a length past the end"
        );
        // 2026-10-20T08:00:00Z in seconds and in nanoseconds since 2001.
        let seconds = 1_792_483_200 - APPLE_EPOCH_OFFSET;
        assert_eq!(apple_time(seconds), 1_792_483_200);
        assert_eq!(apple_time(seconds * 1_000_000_000), 1_792_483_200);
        for hostile in [i64::MIN, i64::MAX, -1_000_000_000_001] {
            let _ = apple_time(hostile);
        }
        assert_eq!(tapback(2001), Some(("liked", 1)));
        assert_eq!(tapback(3001), Some(("liked", -1)));
        assert_eq!(tapback(0), None);
    }
}
