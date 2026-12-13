// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Building the normalized model (`ah_domain_types::conversation`) from what
//! the adapters read, the same way for every platform.
//!
//! **Sliding windows become channel days.** A team chat channel or a
//! personal chat is one endless stream; the adapters cut it into one
//! [`Conversation`] per channel and UTC day (`<channel>/<YYYY-MM-DD>`), with a
//! thread's replies kept in the day of the message they reply to. A day is a
//! unit a search hit can point at, a transcript an agent can read whole, and
//! the unit an incremental sync appends to (the store merges a conversation
//! written again).

use std::collections::{BTreeMap, HashMap};

use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage,
};
use ah_local_db::history::SyncAccount;
use chrono::{DateTime, TimeZone as _, Utc};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::AdapterError;

/// A time as the model writes it (RFC 3339, milliseconds, `Z`).
pub fn rfc3339(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// A Unix time (seconds and fractional microseconds) as an instant.
pub fn instant_of(seconds: i64, micros: u32) -> Option<DateTime<Utc>> {
    Utc.timestamp_opt(seconds, micros.saturating_mul(1000)).single()
}

/// The UTC day of an instant (`YYYY-MM-DD`).
pub fn day_of(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d").to_string()
}

/// Encode an adapter's position.
///
/// # Errors
///
/// Never in practice: the positions are plain serializable structs.
pub fn encode_position<T: Serialize>(
    platform: &'static str,
    position: &T,
) -> Result<String, AdapterError> {
    serde_json::to_string(position).map_err(|error| AdapterError::malformed(platform, error))
}

/// Decode an adapter's position (`None`: start from the beginning).
///
/// # Errors
///
/// [`AdapterError::Malformed`] for a position this adapter did not write:
/// the sync stops rather than restart a large account from scratch.
pub fn decode_position<T: DeserializeOwned + Default>(
    platform: &'static str,
    position: Option<&str>,
) -> Result<T, AdapterError> {
    match position {
        None => Ok(T::default()),
        Some(raw) => serde_json::from_str(raw).map_err(|_| {
            AdapterError::malformed(platform, "the stored sync position is not this adapter's")
        }),
    }
}

/// One message as an adapter read it, before it is placed in a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftMessage {
    /// The message's id within its channel.
    pub id: String,
    /// The author's platform id.
    pub author_id: String,
    /// The author's resolved name.
    pub author_name: Option<String>,
    /// Who wrote it.
    pub role: HistoryAuthorRole,
    /// The body, as Markdown.
    pub body: String,
    /// When it was written.
    pub at: DateTime<Utc>,
    /// The message it replies to (a thread's root, an e-mail's parent).
    pub reply_to: Option<String>,
    /// The thread it belongs to, when the platform threads.
    pub thread: Option<String>,
    /// When it was last edited.
    pub edited_at: Option<DateTime<Utc>>,
    /// Reactions.
    pub reactions: Vec<ah_domain_types::conversation::HistoryReaction>,
    /// Attachments.
    pub attachments: Vec<ah_domain_types::conversation::HistoryAttachment>,
}

/// The most characters of one message's body kept, whatever the platform:
/// an export file may hold a message of hundreds of megabytes, and the store
/// seals and every read decrypts a conversation whole.
pub const MAX_MESSAGE_BODY_CHARS: usize = 256 * 1024;
/// The most attachments of one message kept.
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 100;

impl DraftMessage {
    /// The model's message, in channel `chat` of `platform`, its body and
    /// attachments bounded ([`MAX_MESSAGE_BODY_CHARS`],
    /// [`MAX_ATTACHMENTS_PER_MESSAGE`]).
    pub fn into_history(mut self, platform: &str, chat: &str) -> HistoryMessage {
        let body = bounded(&self.body, MAX_MESSAGE_BODY_CHARS);
        self.attachments.truncate(MAX_ATTACHMENTS_PER_MESSAGE);
        HistoryMessage {
            message: InboundMessage {
                channel_type: platform.to_string(),
                platform_message_id: self.id,
                platform_chat_id: chat.to_string(),
                platform_user_id: self.author_id,
                author_display: self.author_name,
                body,
                timestamp: self.at.timestamp(),
                thread_ref: self.thread,
            },
            role: self.role,
            platform_time: Some(rfc3339(self.at)),
            edited_at: self.edited_at.map(rfc3339),
            reply_to: self.reply_to,
            reactions: self.reactions,
            attachments: self.attachments,
            model: None,
        }
    }
}

/// What a conversation is, before its messages are placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationHead {
    /// The platform's id for it (`C0123/2026-10-20`, a mail thread's root
    /// id, `owner/repo#12`).
    pub platform_id: String,
    /// Its title.
    pub title: String,
    /// Sliding window (a channel day) or bounded thread (an issue, a mail).
    pub unit: ConversationUnit,
    /// Where it is on the platform.
    pub url: Option<String>,
    /// Participants the platform lists even without a message in range.
    pub participants: Vec<String>,
}

/// Assemble a conversation of `account`'s partition of `source` from its
/// head and messages: oldest first, participants in order of appearance,
/// activity from the first and last message.
pub fn assemble(
    source: &str,
    account: &SyncAccount,
    head: ConversationHead,
    chat: &str,
    mut messages: Vec<DraftMessage>,
) -> ConversationTranscript {
    messages.sort_by(|a, b| a.at.cmp(&b.at).then_with(|| a.id.cmp(&b.id)));
    let mut participants = head.participants;
    // A set beside the ordered list, so a day of many distinct authors is
    // not quadratic.
    let mut seen: std::collections::HashSet<String> = participants.iter().cloned().collect();
    for message in &messages {
        let name = message.author_name.clone().unwrap_or_else(|| message.author_id.clone());
        if !name.is_empty() && seen.insert(name.clone()) {
            participants.push(name);
        }
    }
    let first = messages.first().map(|m| rfc3339(m.at));
    let last = messages.last().map(|m| rfc3339(m.at));
    let messages: Vec<HistoryMessage> = messages
        .into_iter()
        .map(|message| message.into_history(&account.platform, chat))
        .collect();
    ConversationTranscript {
        conversation: Conversation {
            // The store mints the id from the platform id (adapter sources).
            id: format!("{}:{}", account.platform, head.platform_id),
            source: source.to_string(),
            partition: Some(account.partition()),
            platform: account.platform.clone(),
            platform_conversation_id: Some(head.platform_id),
            unit: head.unit,
            title: head.title,
            participants,
            first_activity: first,
            last_activity: last,
            message_count: u32::try_from(messages.len()).unwrap_or(u32::MAX),
            url: head.url,
        },
        messages,
    }
}

/// Group a channel's messages into its days: each message goes to the day of
/// its thread's root when the root is in `messages` (replies stay with their
/// thread), else its own day. Returns `day → messages`, oldest day first.
pub fn by_day(messages: Vec<DraftMessage>) -> BTreeMap<String, Vec<DraftMessage>> {
    let root_day: HashMap<String, String> =
        messages.iter().map(|m| (m.id.clone(), day_of(m.at))).collect();
    let mut days: BTreeMap<String, Vec<DraftMessage>> = BTreeMap::new();
    for message in messages {
        let day = message
            .thread
            .as_ref()
            .and_then(|root| root_day.get(root))
            .cloned()
            .unwrap_or_else(|| day_of(message.at));
        days.entry(day).or_default().push(message);
    }
    days
}

/// A name directory that resolves each id once: platform ids to display
/// names, cached for the adapter's lifetime.
#[derive(Debug, Default)]
pub struct NameCache {
    names: std::sync::Mutex<HashMap<String, Option<String>>>,
}

impl NameCache {
    /// The cached name of `id`, if it was resolved before.
    pub fn get(&self, id: &str) -> Option<Option<String>> {
        self.names.lock().ok().and_then(|names| names.get(id).cloned())
    }

    /// Remember `id`'s name (`None`: the platform knows no such user).
    pub fn put(&self, id: &str, name: Option<String>) {
        if let Ok(mut names) = self.names.lock() {
            names.insert(id.to_string(), name);
        }
    }
}

/// Bound `text` to `max` characters, marking the cut.
pub fn bounded(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("\n\n[…]");
    out
}

/// At most `cap` bytes from the start of `reader`, and never a byte more
/// read: the bytes counterpart of [`bounded`].
///
/// [`Read::take`](std::io::Read::take) bounds the read itself. A length
/// learned before it (a file's metadata, which the file can outgrow between
/// that check and the read) only sizes the buffer (`size_hint`); it is never
/// trusted as the bound. A caller that must refuse a longer input asks for
/// one byte more than it accepts and refuses when that byte arrives.
///
/// # Errors
///
/// The reader's.
pub fn read_prefix(
    reader: impl std::io::Read,
    cap: u64,
    size_hint: u64,
) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut bytes = Vec::with_capacity(usize::try_from(size_hint.min(cap)).unwrap_or(0));
    reader.take(cap).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(id: &str, at: i64, thread: Option<&str>) -> DraftMessage {
        DraftMessage {
            id: id.to_string(),
            author_id: "U1".to_string(),
            author_name: Some("Fixture Ada".to_string()),
            role: HistoryAuthorRole::OtherHuman,
            body: id.to_string(),
            at: instant_of(at, 0).expect("instant"),
            reply_to: thread.map(str::to_string),
            thread: thread.map(str::to_string),
            edited_at: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
        }
    }

    /// A thread's late replies stay in their root's day; other messages go
    /// to their own day.
    #[test]
    fn replies_stay_with_their_thread_s_day() {
        // 2026-10-20T23:59:00Z and the next day.
        let root = 1_792_540_740;
        let days = by_day(vec![
            draft("root", root, None),
            draft("late-reply", root + 3_600, Some("root")),
            draft("next-day", root + 3_600, None),
        ]);
        let ids: Vec<(String, Vec<String>)> = days
            .into_iter()
            .map(|(day, messages)| (day, messages.into_iter().map(|m| m.id).collect()))
            .collect();
        assert_eq!(
            ids,
            [
                (
                    "2026-10-20".to_string(),
                    vec!["root".to_string(), "late-reply".to_string()]
                ),
                ("2026-10-21".to_string(), vec!["next-day".to_string()]),
            ]
        );
    }

    /// A position from another adapter stops the sync instead of restarting.
    #[test]
    fn a_foreign_position_is_malformed() {
        #[derive(Debug, Default, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Position {
            #[allow(dead_code)]
            cursor: Option<String>,
        }
        assert!(decode_position::<Position>("fixture", None).is_ok());
        assert!(decode_position::<Position>("fixture", Some("{\"cursor\":\"c\"}")).is_ok());
        assert!(matches!(
            decode_position::<Position>("fixture", Some("{\"other\":1}")),
            Err(AdapterError::Malformed { .. })
        ));
    }

    /// Whatever an export or a platform hands over, one message's body and
    /// attachment list are bounded before they reach the store, which seals
    /// and decrypts a conversation whole.
    #[test]
    fn a_message_is_bounded() {
        let mut message = draft("huge", 1_792_483_200, None);
        message.body = "x".repeat(MAX_MESSAGE_BODY_CHARS * 4);
        message.attachments = (0..MAX_ATTACHMENTS_PER_MESSAGE * 3)
            .map(|i| crate::attachments::attachment(&format!("f{i}.txt"), None, None, None))
            .collect();
        let history = message.into_history("slack", "C1");
        assert!(history.message.body.chars().count() <= MAX_MESSAGE_BODY_CHARS + 8);
        assert!(history.message.body.ends_with("[…]"));
        assert_eq!(history.attachments.len(), MAX_ATTACHMENTS_PER_MESSAGE);
    }
}
