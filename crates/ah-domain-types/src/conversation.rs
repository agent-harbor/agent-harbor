// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Normalized conversation shapes shared by the live channels and the
//! history store.
//!
//! The live side is `ConversationalChannel`
//! (`specs/External-Conversation-Routing.md` § "ConversationalChannel
//! abstraction", § "ConversationUnit"): every network is normalized to an
//! [`InboundMessage`], and a bounded container (an issue, a page, an e-mail
//! thread) to a [`BoundedThread`]. These types moved here from
//! `ah-bot-manager`, which re-exports them unchanged, so the history store in
//! `ah-local-db` (which `ah-bot-manager` depends on) can extend them.
//!
//! The history side is the read-only, historical view of the same model
//! (`specs/Sensitive-Data-Sources.md` § "History adapters on the conversation
//! model", SDS8): a [`Conversation`] and its [`HistoryMessage`]s, each an
//! [`InboundMessage`] plus what history needs (author role, platform time,
//! edits, reply parent, reactions, attachments with extracted text), and a
//! per-source [`SyncCursor`].
//!
//! These are also the wire shapes of `/api/v1/history/*`, `ah history --json`
//! and the `ah mcp history` tools, so their JSON field names are a stable
//! contract (`tests::the_history_json_shapes_are_stable`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// The `llm-chat-history` data source: web LLM conversations and `ah ask`
/// consultations (`specs/Sensitive-Data-Sources.md` § "Data sources").
pub const LLM_CHAT_HISTORY_SOURCE: &str = "llm-chat-history";
/// The `session-history` data source: coding-session transcripts.
pub const SESSION_HISTORY_SOURCE: &str = "session-history";
/// The `messages` data source: team chat and personal messaging read by the
/// history adapters (Slack, Discord, Telegram, WhatsApp, Apple Messages;
/// SDS9).
pub const MESSAGES_SOURCE: &str = "messages";
/// The `email` data source: mailboxes read by the history adapters (Gmail,
/// IMAP; SDS9).
pub const EMAIL_SOURCE: &str = "email";
/// The `forums` data source: forum, issue-tracker and code-review threads
/// read by the history adapters (GitHub issues, pull-request reviews and
/// discussions; SDS9).
pub const FORUMS_SOURCE: &str = "forums";
/// The sources the history adapters write (SDS9): one per family, one
/// partition per account (`specs/Sensitive-Data-Sources.md` § "History
/// adapters as implemented (SDS9)").
pub const ADAPTER_SOURCES: &[&str] = &[MESSAGES_SOURCE, EMAIL_SOURCE, FORUMS_SOURCE];
/// The sources the conversation model serves: the two Agent Harbor keeps
/// itself (SDS8) and the three the history adapters write (SDS9).
pub const HISTORY_MODEL_SOURCES: &[&str] = &[
    LLM_CHAT_HISTORY_SOURCE,
    SESSION_HISTORY_SOURCE,
    MESSAGES_SOURCE,
    EMAIL_SOURCE,
    FORUMS_SOURCE,
];

/// The conversation unit a network exposes: a sliding-window stream of
/// messages (Telegram/Slack/Discord/Zulip) versus a bounded thread
/// (GitHub/Jira/Linear issues).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConversationUnit {
    /// Recent messages in a room/channel form a sliding window the
    /// dispatcher tails and buffers.
    SlidingWindow,
    /// A discrete container (issue, PR, page) with a body + an
    /// append-only list of comments.
    BoundedThread,
}

/// Network-agnostic inbound message shape.  Mirrors the M0
/// `ah_core::communication::InboundMessage` but explicitly carries the
/// `channel_type` so cross-network dispatch is trivial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundMessage {
    /// Network identifier.
    pub channel_type: String,
    /// Platform-side message id (string form).
    pub platform_message_id: String,
    /// Where the message came from (chat id / room id).
    pub platform_chat_id: String,
    /// Who sent it.
    pub platform_user_id: String,
    /// Best-effort author handle / display name.
    pub author_display: Option<String>,
    /// Message body in the network's native body format.
    pub body: String,
    /// Unix-seconds timestamp.
    pub timestamp: i64,
    /// Optional thread / parent message id when the network threads.
    pub thread_ref: Option<String>,
}

/// Snapshot of a bounded thread (issue / PR / page).  Filled by
/// adapters whose [`ConversationUnit`] is [`ConversationUnit::BoundedThread`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoundedThread {
    /// Title / subject.
    pub title: String,
    /// Body of the thread.
    pub body: String,
    /// Append-only list of comments (most-recent last by convention).
    pub comments: Vec<InboundMessage>,
    /// Per-platform metadata (state, author, labels, URLs, ...).
    /// Adapter-defined string→string map; the agent treats values as
    /// opaque hints in its prompt.  GitHub populates `state`,
    /// `author`, `html_url`, `created_at`, plus the thread kind
    /// (`"issue"` | `"pull_request"` | `"discussion"`).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub metadata: HashMap<String, String>,
    /// Platform id of the comment that triggered the current
    /// invocation, when known.  The dispatcher uses this so the agent
    /// can resolve "which comment am I responding to" deterministically
    /// across truncation; in the M1 truncation policy this comment is
    /// preserved even when older comments are dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_message: Option<String>,
}

/// Who wrote a history message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryAuthorRole {
    /// The user whose history this is.
    #[serde(rename = "self")]
    SelfUser,
    /// Another person.
    OtherHuman,
    /// A bot, an integration or a system message.
    Bot,
    /// A language model (an assistant turn).
    Llm,
}

impl HistoryAuthorRole {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SelfUser => "self",
            Self::OtherHuman => "other-human",
            Self::Bot => "bot",
            Self::Llm => "llm",
        }
    }
}

/// One reaction on a message, summarized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryReaction {
    /// The reaction (an emoji or its name).
    pub label: String,
    /// How many people reacted so.
    pub count: u32,
}

/// A file or source a message carries or cites, with its extracted text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryAttachment {
    /// The file name or the source's title.
    pub name: String,
    /// The media type, or the kind of reference (`file`, `post`, `web`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// Where the attachment or source lives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The text extracted from it (or the cited span).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_text: Option<String>,
}

/// One message of a history conversation: an [`InboundMessage`] plus what
/// history needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryMessage {
    /// The normalized message. `platform_message_id` is unique within the
    /// conversation and is what `history_get_thread` anchors on.
    pub message: InboundMessage,
    /// Who wrote it.
    pub role: HistoryAuthorRole,
    /// The platform's own time for the message (RFC 3339), when it reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_time: Option<String>,
    /// When the message was last edited (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    /// The message this one replies to (`platform_message_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Reactions, summarized.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<HistoryReaction>,
    /// Attachments and cited sources, with extracted text.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<HistoryAttachment>,
    /// The model that wrote an LLM message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl HistoryMessage {
    /// The message's id within its conversation.
    pub fn id(&self) -> &str {
        &self.message.platform_message_id
    }
}

/// A conversation in a history source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    /// The conversation's id in the history store.
    pub id: String,
    /// The data source (one of [`HISTORY_MODEL_SOURCES`]).
    pub source: String,
    /// The account partition (`<platform>:<account>`), when the source is
    /// partitioned by account. An adapter source's partition names the
    /// provider's own account id (`slack:T0001.U0001`), never a label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<String>,
    /// The platform (`chatgpt`, `claude`, an agent's name for a coding
    /// session).
    pub platform: String,
    /// The platform's own id for the conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform_conversation_id: Option<String>,
    /// Whether the conversation is a sliding window or a bounded thread.
    pub unit: ConversationUnit,
    /// The title or subject.
    pub title: String,
    /// Who takes part.
    pub participants: Vec<String>,
    /// The first activity the platform reports (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_activity: Option<String>,
    /// The last activity the platform reports (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
    /// How many messages the conversation has.
    pub message_count: u32,
    /// The conversation's location on its platform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A whole conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTranscript {
    /// The conversation.
    pub conversation: Conversation,
    /// Its messages, oldest first.
    pub messages: Vec<HistoryMessage>,
}

impl ConversationTranscript {
    /// The conversation as the live side's [`BoundedThread`]: its first
    /// message is the body and the rest are the comments, as
    /// `ConversationalChannel::fetch_thread` returns an issue.
    pub fn to_bounded_thread(&self) -> BoundedThread {
        let mut messages = self.messages.iter();
        let body = messages.next().map(|first| first.message.body.clone()).unwrap_or_default();
        let mut metadata = HashMap::new();
        metadata.insert("source".to_string(), self.conversation.source.clone());
        metadata.insert("platform".to_string(), self.conversation.platform.clone());
        if let Some(url) = &self.conversation.url {
            metadata.insert("html_url".to_string(), url.clone());
        }
        if let Some(first) = &self.conversation.first_activity {
            metadata.insert("created_at".to_string(), first.clone());
        }
        BoundedThread {
            title: self.conversation.title.clone(),
            body,
            comments: messages.map(|message| message.message.clone()).collect(),
            metadata,
            latest_message: self.messages.last().map(|message| message.id().to_string()),
        }
    }
}

/// The most messages a thread shows on each side of its anchor.
pub const MAX_THREAD_CONTEXT: u32 = 50;
/// The most replies to the anchor a thread shows beyond its window.
pub const MAX_THREAD_REPLIES: usize = 50;
/// The messages a thread shows on each side of its anchor by default.
pub const DEFAULT_THREAD_CONTEXT: u32 = 5;

/// How much of a conversation a thread shows around its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadBounds {
    /// Messages before the anchor.
    pub before: u32,
    /// Messages after the anchor.
    pub after: u32,
}

impl Default for ThreadBounds {
    fn default() -> Self {
        Self {
            before: DEFAULT_THREAD_CONTEXT,
            after: DEFAULT_THREAD_CONTEXT,
        }
    }
}

impl ThreadBounds {
    /// Bounds of at most [`MAX_THREAD_CONTEXT`] on each side.
    pub fn clamped(before: Option<u32>, after: Option<u32>) -> Self {
        Self {
            before: before.unwrap_or(DEFAULT_THREAD_CONTEXT).min(MAX_THREAD_CONTEXT),
            after: after.unwrap_or(DEFAULT_THREAD_CONTEXT).min(MAX_THREAD_CONTEXT),
        }
    }
}

/// The part of a conversation around one message: the messages within its
/// [`ThreadBounds`] in conversation order, and the replies to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryThread {
    /// The conversation.
    pub conversation: Conversation,
    /// The anchor's id.
    pub anchor: String,
    /// The bounds that were applied.
    pub bounds: ThreadBounds,
    /// The messages, in conversation order.
    pub messages: Vec<HistoryMessage>,
    /// Whether the conversation has messages before the first one shown.
    pub more_before: bool,
    /// Whether the conversation has messages after the last one shown.
    pub more_after: bool,
}

impl HistoryThread {
    /// Cut the thread around `anchor` out of `transcript`; `None` when the
    /// conversation has no such message.
    pub fn around(
        transcript: ConversationTranscript,
        anchor: &str,
        bounds: ThreadBounds,
    ) -> Option<Self> {
        let bounds = ThreadBounds::clamped(Some(bounds.before), Some(bounds.after));
        let position = transcript.messages.iter().position(|message| message.id() == anchor)?;
        let start = position.saturating_sub(bounds.before as usize);
        let end = position
            .saturating_add(bounds.after as usize)
            .saturating_add(1)
            .min(transcript.messages.len());
        let replies: Vec<usize> = transcript
            .messages
            .iter()
            .enumerate()
            .filter(|(index, message)| {
                (*index < start || *index >= end)
                    && (message.reply_to.as_deref() == Some(anchor)
                        || message.message.thread_ref.as_deref() == Some(anchor))
            })
            .map(|(index, _)| index)
            .take(MAX_THREAD_REPLIES)
            .collect();
        let more_before = start > 0;
        let more_after = end < transcript.messages.len();
        let messages = transcript
            .messages
            .into_iter()
            .enumerate()
            .filter(|(index, _)| (start..end).contains(index) || replies.contains(index))
            .map(|(_, message)| message)
            .collect();
        Some(Self {
            conversation: transcript.conversation,
            anchor: anchor.to_string(),
            bounds,
            messages,
            more_before,
            more_after,
        })
    }
}

/// One conversation that matches a search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchHit {
    /// The conversation.
    pub conversation: Conversation,
    /// The message the snippet comes from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_message: Option<String>,
    /// Text around the match.
    pub snippet: String,
    /// Relevance and recency, higher first.
    pub score: f64,
}

/// A search's results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySearchResults {
    /// The query as given.
    pub query: String,
    /// The sources searched.
    pub sources: Vec<String>,
    /// The hits, best first.
    pub hits: Vec<HistorySearchHit>,
}

/// Conversations of one partition of a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPartitionSummary {
    /// The partition (`<platform>:<account>`).
    pub partition: String,
    /// How many conversations it holds.
    pub conversations: u64,
}

/// A source the caller may read, with what it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySourceSummary {
    /// The data source.
    pub source: String,
    /// How many conversations it holds.
    pub conversations: u64,
    /// Its account partitions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub partitions: Vec<HistoryPartitionSummary>,
    /// The latest activity in it (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
}

/// The sources listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySources {
    /// The sources, in name order.
    pub sources: Vec<HistorySourceSummary>,
}

/// A conversation listing (newest first).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryConversations {
    /// The conversations.
    pub conversations: Vec<Conversation>,
}

/// Where the incremental sync of one source partition stands (in the
/// e-mail-client style of `specs/Encrypted-Chat-History-Database.md` § 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCursor {
    /// The data source.
    pub source: String,
    /// The partition (`None` for a source without partitions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<String>,
    /// The adapter's opaque position: the next page starts after it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<String>,
    /// Whether the backfill has reached the oldest conversation.
    pub complete: bool,
    /// How many conversations the sync has written.
    pub synced_conversations: u64,
    /// When the cursor last moved (RFC 3339).
    pub updated_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(id: &str, body: &str, reply_to: Option<&str>) -> HistoryMessage {
        HistoryMessage {
            message: InboundMessage {
                channel_type: "chatgpt".to_string(),
                platform_message_id: id.to_string(),
                platform_chat_id: "conv-fixture".to_string(),
                platform_user_id: "self".to_string(),
                author_display: None,
                body: body.to_string(),
                timestamp: 0,
                thread_ref: None,
            },
            role: HistoryAuthorRole::SelfUser,
            platform_time: None,
            edited_at: None,
            reply_to: reply_to.map(str::to_string),
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        }
    }

    fn conversation(count: u32) -> Conversation {
        Conversation {
            id: "conv-fixture".to_string(),
            source: LLM_CHAT_HISTORY_SOURCE.to_string(),
            partition: Some("chatgpt:fixture@example.invalid".to_string()),
            platform: "chatgpt".to_string(),
            platform_conversation_id: Some("c-fixture".to_string()),
            unit: ConversationUnit::BoundedThread,
            title: "Fixture".to_string(),
            participants: vec!["fixture@example.invalid".to_string(), "chatgpt".to_string()],
            first_activity: Some("2026-10-25T08:00:00.000Z".to_string()),
            last_activity: Some("2026-10-25T08:05:00.000Z".to_string()),
            message_count: count,
            url: None,
        }
    }

    fn transcript(count: usize) -> ConversationTranscript {
        ConversationTranscript {
            conversation: conversation(count as u32),
            messages: (0..count).map(|i| message(&i.to_string(), &format!("m{i}"), None)).collect(),
        }
    }

    fn sorted_keys(value: &serde_json::Value) -> Option<Vec<String>> {
        let mut keys: Vec<String> = value.as_object()?.keys().cloned().collect();
        keys.sort();
        Some(keys)
    }

    fn ids(thread: &HistoryThread) -> Vec<&str> {
        thread.messages.iter().map(HistoryMessage::id).collect()
    }

    /// Thread bounds: the window is clamped to the conversation and to
    /// [`MAX_THREAD_CONTEXT`] per side, the flags say what was cut, an unknown
    /// anchor is no thread, and a reply outside the window is added.
    #[test]
    fn threads_are_bounded_around_their_anchor() {
        let thread =
            HistoryThread::around(transcript(10), "5", ThreadBounds::clamped(Some(2), Some(1)))
                .expect("anchor exists");
        assert_eq!(ids(&thread), ["3", "4", "5", "6"]);
        assert!(thread.more_before && thread.more_after);

        let thread =
            HistoryThread::around(transcript(10), "0", ThreadBounds::clamped(Some(3), Some(0)))
                .expect("anchor exists");
        assert_eq!(ids(&thread), ["0"]);
        assert!(!thread.more_before && thread.more_after);

        let thread =
            HistoryThread::around(transcript(10), "9", ThreadBounds::clamped(Some(0), Some(7)))
                .expect("anchor exists");
        assert_eq!(ids(&thread), ["9"]);
        assert!(thread.more_before && !thread.more_after);

        // Asking for more than the cap gets the cap: a 200-message
        // conversation shows at most 50 + 1 + 50 messages.
        let bounds = ThreadBounds::clamped(Some(10_000), Some(u32::MAX));
        assert_eq!(
            bounds,
            ThreadBounds {
                before: 50,
                after: 50
            }
        );
        let thread = HistoryThread::around(transcript(200), "100", bounds).expect("anchor");
        assert_eq!(thread.messages.len(), 101);
        assert_eq!(thread.messages.first().map(HistoryMessage::id), Some("50"));
        assert_eq!(thread.messages.last().map(HistoryMessage::id), Some("150"));
        // Bounds that were never clamped are clamped when applied.
        let thread = HistoryThread::around(
            transcript(200),
            "100",
            ThreadBounds {
                before: 1_000,
                after: 1_000,
            },
        )
        .expect("anchor");
        assert_eq!(thread.messages.len(), 101);

        assert!(HistoryThread::around(transcript(3), "missing", ThreadBounds::default()).is_none());

        let mut with_reply = transcript(10);
        with_reply.messages[9].reply_to = Some("1".to_string());
        let thread =
            HistoryThread::around(with_reply, "1", ThreadBounds::clamped(Some(0), Some(0)))
                .expect("anchor");
        assert_eq!(
            ids(&thread),
            ["1", "9"],
            "the reply outside the window is shown"
        );
    }

    /// A transcript maps onto the live side's `BoundedThread`: the first
    /// message is the body, the rest the comments.
    #[test]
    fn a_transcript_is_a_bounded_thread() {
        let thread = transcript(3).to_bounded_thread();
        assert_eq!(thread.title, "Fixture");
        assert_eq!(thread.body, "m0");
        assert_eq!(
            thread.comments.iter().map(|m| m.body.as_str()).collect::<Vec<_>>(),
            ["m1", "m2"]
        );
        assert_eq!(thread.latest_message.as_deref(), Some("2"));
        assert_eq!(
            thread.metadata.get("source").map(String::as_str),
            Some(LLM_CHAT_HISTORY_SOURCE)
        );
        let empty = ConversationTranscript {
            conversation: conversation(0),
            messages: Vec::new(),
        };
        assert_eq!(empty.to_bounded_thread().body, "");
    }

    /// JSON output stability: the wire shapes of `ah history --json`, the REST
    /// endpoints and the MCP tools. A renamed or dropped field fails here.
    #[test]
    fn the_history_json_shapes_are_stable() {
        let mut first = message("0", "hello", None);
        first.platform_time = Some("2026-10-25T08:00:00.000Z".to_string());
        first.attachments.push(HistoryAttachment {
            name: "Doc".to_string(),
            media_type: Some("web".to_string()),
            url: Some("https://example.invalid/doc".to_string()),
            extracted_text: None,
        });
        let mut second = message("1", "world", Some("0"));
        second.role = HistoryAuthorRole::Llm;
        second.model = Some("fixture-model".to_string());
        second.reactions.push(HistoryReaction {
            label: "+1".to_string(),
            count: 2,
        });
        let transcript = ConversationTranscript {
            conversation: conversation(2),
            messages: vec![first, second],
        };
        let json = serde_json::to_value(&transcript).expect("serialize");
        let expected = serde_json::json!({
            "conversation": {
                "id": "conv-fixture",
                "source": "llm-chat-history",
                "partition": "chatgpt:fixture@example.invalid",
                "platform": "chatgpt",
                "platformConversationId": "c-fixture",
                "unit": "BoundedThread",
                "title": "Fixture",
                "participants": ["fixture@example.invalid", "chatgpt"],
                "firstActivity": "2026-10-25T08:00:00.000Z",
                "lastActivity": "2026-10-25T08:05:00.000Z",
                "messageCount": 2
            },
            "messages": [
                {
                    "message": {
                        "channel_type": "chatgpt",
                        "platform_message_id": "0",
                        "platform_chat_id": "conv-fixture",
                        "platform_user_id": "self",
                        "author_display": null,
                        "body": "hello",
                        "timestamp": 0,
                        "thread_ref": null
                    },
                    "role": "self",
                    "platformTime": "2026-10-25T08:00:00.000Z",
                    "attachments": [
                        {"name": "Doc", "mediaType": "web", "url": "https://example.invalid/doc"}
                    ]
                },
                {
                    "message": {
                        "channel_type": "chatgpt",
                        "platform_message_id": "1",
                        "platform_chat_id": "conv-fixture",
                        "platform_user_id": "self",
                        "author_display": null,
                        "body": "world",
                        "timestamp": 0,
                        "thread_ref": null
                    },
                    "role": "llm",
                    "replyTo": "0",
                    "reactions": [{"label": "+1", "count": 2}],
                    "model": "fixture-model"
                }
            ]
        });
        assert_eq!(json, expected);
        let back: ConversationTranscript = serde_json::from_value(json).expect("round trip");
        assert_eq!(back, transcript);

        let hit = HistorySearchHit {
            conversation: conversation(2),
            matched_message: Some("1".to_string()),
            snippet: "…world…".to_string(),
            score: 1.5,
        };
        let json = serde_json::to_value(HistorySearchResults {
            query: "world".to_string(),
            sources: vec![LLM_CHAT_HISTORY_SOURCE.to_string()],
            hits: vec![hit],
        })
        .expect("serialize");
        assert_eq!(
            sorted_keys(&json),
            Some(vec![
                "hits".to_string(),
                "query".to_string(),
                "sources".to_string()
            ])
        );
        assert_eq!(
            sorted_keys(&json["hits"][0]),
            Some(vec![
                "conversation".to_string(),
                "matchedMessage".to_string(),
                "score".to_string(),
                "snippet".to_string()
            ])
        );
        let cursor = SyncCursor {
            source: LLM_CHAT_HISTORY_SOURCE.to_string(),
            partition: None,
            position: Some("p-2".to_string()),
            complete: false,
            synced_conversations: 4,
            updated_at: "2026-10-25T08:00:00.000Z".to_string(),
        };
        assert_eq!(
            serde_json::to_value(&cursor).expect("serialize"),
            serde_json::json!({
                "source": "llm-chat-history",
                "position": "p-2",
                "complete": false,
                "syncedConversations": 4,
                "updatedAt": "2026-10-25T08:00:00.000Z"
            })
        );
        let thread =
            HistoryThread::around(transcript, "1", ThreadBounds::default()).expect("thread");
        let json = serde_json::to_value(&thread).expect("serialize");
        assert_eq!(
            sorted_keys(&json),
            Some(vec![
                "anchor".to_string(),
                "bounds".to_string(),
                "conversation".to_string(),
                "messages".to_string(),
                "moreAfter".to_string(),
                "moreBefore".to_string()
            ])
        );
    }
}
