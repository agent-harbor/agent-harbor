// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The conversations the history adapters write (Sensitive Data Sources
//! SDS9; `specs/Sensitive-Data-Sources.md` § "History adapters as
//! implemented (SDS9)"): the `messages`, `email` and `forums` sources.
//!
//! They live in their own tables of the history database, not among the
//! `chat_sessions` rows that hold the two sources Agent Harbor keeps itself:
//! every legacy reader of `chat_sessions` (the `/api/v1/chat-history` tree,
//! the WebUI's history sidebar, `ah chat-history`) serves that table to any
//! reader of `llm-chat-history` and `session-history`, so a Slack channel
//! stored there would reach a reader that was never granted `messages`.
//!
//! What reaches the disk, per conversation:
//!
//! - `conversation_id`: an opaque id the store mints as a keyed HMAC of the
//!   source, partition, platform and the platform's conversation id
//!   (`msg-…`, `mail-…`, `forum-…`), so neither an account name nor an
//!   e-mail address is ever part of the id a reader is handed;
//! - `source` and the activity times in the clear (the order a listing
//!   needs, as `chat_sessions` keeps them);
//! - `partition_tag`: a keyed HMAC of the partition, which filters and groups
//!   without the account id, and `sealed_partition`, the partition itself
//!   sealed, opened only to name a partition in the sources listing;
//! - `encrypted_payload`: the whole normalized [`ConversationTranscript`],
//!   compressed and sealed under its own conversation key with the id and
//!   source bound in as associated data;
//! - its blind-index tokens in `history_blind_index` (keyed HMACs of words
//!   and 3-grams of the title, the bodies and the attachments' extracted
//!   text), in the same scheme as `chat_blind_index`.
//!
//! **Writing a conversation again merges it** with the stored one: messages
//! are united by their id (the newer copy of a message wins), the activity
//! range widens and participants are united. An incremental sync can then
//! write only what is new (a new reply to a mail thread, a channel day's new
//! messages), and a page written twice stays harmless, as the cursor driver
//! requires ([`super::HistoryStore::write_sync_page`]). A conversation keeps
//! at most [`MAX_MESSAGES_PER_CONVERSATION`] messages, the newest.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ah_domain_types::conversation::{
    ConversationTranscript, EMAIL_SOURCE, FORUMS_SOURCE, HistoryMessage, MESSAGES_SOURCE,
};
use chrono::{DateTime, Utc};
use sqlx::Row as _;

use super::{HistoryError, HistoryResult};
use crate::chat_history::{
    BLIND_TOKEN_HMAC_LEN, BlindTokenKind, ChatAeadCipher, ChatHistoryError,
    EncryptedChatHistoryStore, ImmediateTx, build_blind_index_over, compress_and_encrypt_bytes,
    compute_blind_token, decrypt_and_decompress_bytes, extract_word_trigrams,
    format_chat_timestamp, hmac_sha256, parse_chat_timestamp,
};

/// The most messages one adapter conversation keeps (the newest). A channel
/// day or a mail thread stays far below it; a runaway source cannot grow one
/// payload past what a read decrypts comfortably.
pub const MAX_MESSAGES_PER_CONVERSATION: usize = 5_000;

/// The plaintext classification of one adapter conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AdapterRow {
    pub id: String,
    pub source: String,
    pub partition_tag: Vec<u8>,
    /// Canonical RFC 3339 (`format_chat_timestamp`), comparable as text.
    pub last_activity: String,
}

/// The adapter sources' tables over the history store's pool and keys.
pub(super) struct AdapterStore<'a> {
    store: &'a EncryptedChatHistoryStore,
}

/// The id prefix of a source's conversations.
fn id_prefix(source: &str) -> HistoryResult<&'static str> {
    match source {
        MESSAGES_SOURCE => Ok("msg"),
        EMAIL_SOURCE => Ok("mail"),
        FORUMS_SOURCE => Ok("forum"),
        other => Err(HistoryError::UnsupportedSource(other.to_string())),
    }
}

/// `raw` as a canonical instant, when it parses.
fn canonical(raw: Option<&str>) -> Option<String> {
    raw.and_then(parse_chat_timestamp).map(format_chat_timestamp)
}

fn instant(raw: Option<&str>) -> Option<DateTime<Utc>> {
    raw.and_then(parse_chat_timestamp)
}

impl<'a> AdapterStore<'a> {
    pub(super) fn new(store: &'a EncryptedChatHistoryStore) -> Self {
        Self { store }
    }

    fn keyed(&self, label: &str, parts: &[&str]) -> [u8; 32] {
        keyed_mac(self.store.keys().blind_index_key().as_bytes(), label, parts)
    }

    /// The keyed tag of a partition: equal partitions have equal tags, and
    /// the tag discloses nothing of the account without the history key.
    pub(super) fn partition_tag(&self, source: &str, partition: &str) -> Vec<u8> {
        self.keyed("AH/history/partition-tag/v1", &[source, partition])[..BLIND_TOKEN_HMAC_LEN]
            .to_vec()
    }

    /// The store's id for a platform conversation.
    fn conversation_id(
        &self,
        source: &str,
        partition: &str,
        platform: &str,
        platform_conversation_id: &str,
    ) -> HistoryResult<String> {
        mint_conversation_id(
            self.store.keys().blind_index_key().as_bytes(),
            source,
            partition,
            platform,
            platform_conversation_id,
        )
    }

    fn payload_seal(&self, id: &str, source: &str) -> (crate::SymmetricKey, Vec<u8>) {
        let key = self.store.keys().conversation_dek(&format!("history-conversation\0{id}"));
        let aad = format!("AH/history/conversation/v1\0{id}\0{source}").into_bytes();
        (key, aad)
    }

    fn partition_seal(&self, source: &str, tag: &[u8]) -> (crate::SymmetricKey, Vec<u8>) {
        let key = self.store.keys().conversation_dek(&format!("history-partition\0{source}"));
        let mut aad = format!("AH/history/partition/v1\0{source}\0").into_bytes();
        aad.extend_from_slice(tag);
        (key, aad)
    }

    /// Every adapter conversation's plaintext row, the most recently active
    /// first.
    pub(super) async fn index_rows(&self) -> HistoryResult<Vec<AdapterRow>> {
        let rows = sqlx::query(
            "SELECT conversation_id, source, partition_tag, last_activity \
             FROM history_conversations ORDER BY last_activity DESC, conversation_id ASC",
        )
        .fetch_all(self.store.pool())
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(AdapterRow {
                id: row.try_get("conversation_id")?,
                source: row.try_get("source")?,
                partition_tag: row.try_get("partition_tag")?,
                last_activity: row.try_get("last_activity")?,
            });
        }
        Ok(out)
    }

    /// The partition names behind `tags`, each opened once from one of its
    /// rows (`(source, tag)` → name).
    pub(super) async fn partition_names(
        &self,
        wanted: &BTreeSet<(String, Vec<u8>)>,
    ) -> HistoryResult<BTreeMap<(String, Vec<u8>), String>> {
        let mut names = BTreeMap::new();
        for (source, tag) in wanted {
            let row = sqlx::query(
                "SELECT sealed_partition FROM history_conversations \
                 WHERE source = ? AND partition_tag = ? LIMIT 1",
            )
            .bind(source)
            .bind(tag.clone())
            .fetch_optional(self.store.pool())
            .await?;
            let Some(row) = row else { continue };
            let sealed: Vec<u8> = row.try_get("sealed_partition")?;
            let (key, aad) = self.partition_seal(source, tag);
            let bytes = decrypt_and_decompress_bytes(&key, &sealed, &aad)?;
            let name = String::from_utf8(bytes).map_err(|_| {
                HistoryError::Store(ChatHistoryError::InvalidFraming(
                    "a sealed partition is not UTF-8".to_string(),
                ))
            })?;
            names.insert((source.clone(), tag.clone()), name);
        }
        Ok(names)
    }

    /// The conversation `id`, decrypted; `None` when there is none.
    pub(super) async fn get(&self, id: &str) -> HistoryResult<Option<ConversationTranscript>> {
        let row = sqlx::query(
            "SELECT source, encrypted_payload FROM history_conversations \
             WHERE conversation_id = ?",
        )
        .bind(id)
        .fetch_optional(self.store.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let source: String = row.try_get("source")?;
        let sealed: Vec<u8> = row.try_get("encrypted_payload")?;
        Ok(Some(self.open(id, &source, &sealed)?))
    }

    fn open(&self, id: &str, source: &str, sealed: &[u8]) -> HistoryResult<ConversationTranscript> {
        let (key, aad) = self.payload_seal(id, source);
        let bytes = decrypt_and_decompress_bytes(&key, sealed, &aad)?;
        let transcript: ConversationTranscript =
            serde_json::from_slice(&bytes).map_err(ChatHistoryError::from)?;
        if transcript.conversation.id != id || transcript.conversation.source != source {
            // The AAD binds both, so this is a defect, never served.
            return Err(HistoryError::Store(ChatHistoryError::InvalidFraming(
                "a history conversation does not match its row".to_string(),
            )));
        }
        Ok(transcript)
    }

    /// Write `transcript` (an adapter page's conversation, already checked
    /// against its page), merged with the stored conversation of the same
    /// platform id. Returns the store's id.
    pub(super) async fn upsert(
        &self,
        transcript: &ConversationTranscript,
    ) -> HistoryResult<String> {
        let conversation = &transcript.conversation;
        let (partition, platform_id) = adapter_identity(transcript)?;
        let source = conversation.source.clone();
        let id = self.conversation_id(&source, partition, &conversation.platform, platform_id)?;
        let tag = self.partition_tag(&source, partition);

        let mut tx = ImmediateTx::begin(self.store.pool()).await?;
        let result = self.upsert_in(tx.conn(), &id, &tag, transcript).await;
        tx.finish(result.map_err(|error| match error {
            HistoryError::Store(inner) => inner,
            other => ChatHistoryError::InvalidArgument(other.to_string()),
        }))
        .await?;
        Ok(id)
    }

    async fn upsert_in(
        &self,
        conn: &mut sqlx::AnyConnection,
        id: &str,
        tag: &[u8],
        incoming: &ConversationTranscript,
    ) -> HistoryResult<()> {
        let source = incoming.conversation.source.as_str();
        let stored = sqlx::query(
            "SELECT encrypted_payload FROM history_conversations WHERE conversation_id = ?",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?;
        let mut incoming = incoming.clone();
        incoming.conversation.id = id.to_string();
        let merged = match stored {
            Some(row) => {
                let sealed: Vec<u8> = row.try_get("encrypted_payload")?;
                merge(self.open(id, source, &sealed)?, incoming)
            }
            None => normalize(incoming),
        };
        let partition = merged.conversation.partition.clone().unwrap_or_default();
        let payload = serde_json::to_vec(&merged).map_err(ChatHistoryError::from)?;
        let (key, aad) = self.payload_seal(id, source);
        let (sealed, _) =
            compress_and_encrypt_bytes(ChatAeadCipher::Aes256Gcm, &key, &payload, &aad)?;
        let (key, aad) = self.partition_seal(source, tag);
        let (sealed_partition, _) = compress_and_encrypt_bytes(
            ChatAeadCipher::Aes256Gcm,
            &key,
            partition.as_bytes(),
            &aad,
        )?;
        let now = format_chat_timestamp(Utc::now());
        let first = canonical(merged.conversation.first_activity.as_deref());
        let last = activity_key(&merged);
        sqlx::query(
            "INSERT INTO history_conversations \
               (conversation_id, source, partition_tag, sealed_partition, first_activity, \
                last_activity, updated_at, encrypted_payload) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (conversation_id) DO UPDATE SET \
               sealed_partition = excluded.sealed_partition, \
               first_activity = excluded.first_activity, \
               last_activity = excluded.last_activity, updated_at = excluded.updated_at, \
               encrypted_payload = excluded.encrypted_payload",
        )
        .bind(id)
        .bind(source)
        .bind(tag.to_vec())
        .bind(sealed_partition)
        .bind(first)
        .bind(last)
        .bind(now)
        .bind(sealed)
        .execute(&mut *conn)
        .await?;

        let mut texts: Vec<&str> = Vec::new();
        for message in &merged.messages {
            texts.push(message.message.body.as_str());
            for attachment in &message.attachments {
                if let Some(text) = &attachment.extracted_text {
                    texts.push(text.as_str());
                }
                texts.push(attachment.name.as_str());
            }
        }
        let tokens = build_blind_index_over(
            self.store.keys().blind_index_key(),
            &merged.conversation.title,
            texts,
        );
        sqlx::query("DELETE FROM history_blind_index WHERE conversation_id = ?")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        for (hmac, kind) in tokens {
            sqlx::query(
                "INSERT OR IGNORE INTO history_blind_index (token_hmac, token_kind, \
                 conversation_id) VALUES (?, ?, ?)",
            )
            .bind(hmac.to_vec())
            .bind(kind.as_i32())
            .bind(id)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    /// The conversations whose blind index holds every 3-gram of every word
    /// in `words`; `None` when no word has one (see
    /// `EncryptedChatHistoryStore::trigram_candidates`).
    pub(super) async fn trigram_candidates(
        &self,
        words: &[String],
    ) -> HistoryResult<Option<BTreeSet<String>>> {
        let hmacs: BTreeSet<[u8; BLIND_TOKEN_HMAC_LEN]> = words
            .iter()
            .flat_map(|word| extract_word_trigrams(word))
            .map(|tri| {
                compute_blind_token(
                    self.store.keys().blind_index_key(),
                    BlindTokenKind::Trigram,
                    &tri,
                )
            })
            .collect();
        if hmacs.is_empty() {
            return Ok(None);
        }
        let mut intersection: Option<BTreeSet<String>> = None;
        for hmac in hmacs {
            let rows = sqlx::query(
                "SELECT conversation_id FROM history_blind_index \
                 WHERE token_hmac = ? AND token_kind = ?",
            )
            .bind(hmac.to_vec())
            .bind(BlindTokenKind::Trigram.as_i32())
            .fetch_all(self.store.pool())
            .await?;
            let set: BTreeSet<String> = rows
                .into_iter()
                .filter_map(|row| row.try_get::<String, _>("conversation_id").ok())
                .collect();
            let next = match intersection {
                None => set,
                Some(previous) => previous.intersection(&set).cloned().collect(),
            };
            let empty = next.is_empty();
            intersection = Some(next);
            if empty {
                break;
            }
        }
        Ok(Some(intersection.unwrap_or_default()))
    }
}

/// `HMAC-SHA-256(key, label ‖ 0 ‖ part₁ ‖ 0 ‖ part₂ …)`, the keyed value the
/// adapter store derives its ids and partition tags from.
fn keyed_mac(key: &[u8], label: &str, parts: &[&str]) -> [u8; 32] {
    let mut message = label.as_bytes().to_vec();
    for part in parts {
        message.push(0);
        message.extend_from_slice(part.as_bytes());
    }
    hmac_sha256(key, &message)
}

/// The store id of an adapter source's platform conversation (`msg-…`,
/// `mail-…`, `forum-…`): a keyed HMAC of the source, the partition, the
/// platform and the platform's conversation id under `key`.
///
/// The SDS8 store keys it with its blind-index key; the SDS3 store
/// (`super::fts_store`) keys it with the same key, carried over by the
/// migration, so a conversation keeps its id across the move and a later sync
/// of the same platform conversation merges into it.
pub(super) fn mint_conversation_id(
    key: &[u8],
    source: &str,
    partition: &str,
    platform: &str,
    platform_conversation_id: &str,
) -> HistoryResult<String> {
    let prefix = id_prefix(source)?;
    let mac = keyed_mac(
        key,
        "AH/history/conversation-id/v1",
        &[source, partition, platform, platform_conversation_id],
    );
    Ok(format!(
        "{prefix}-{}",
        hex::encode(&mac[..BLIND_TOKEN_HMAC_LEN])
    ))
}

/// The partition and the platform's conversation id an adapter source's
/// conversation must carry to be stored.
pub(super) fn adapter_identity(transcript: &ConversationTranscript) -> HistoryResult<(&str, &str)> {
    let conversation = &transcript.conversation;
    let partition = conversation.partition.as_deref().ok_or_else(|| {
        HistoryError::InvalidPage(format!(
            "a {} conversation needs its account partition",
            conversation.source
        ))
    })?;
    let platform_id = conversation
        .platform_conversation_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            HistoryError::InvalidPage(format!(
                "a {} conversation needs the platform's conversation id",
                conversation.source
            ))
        })?;
    Ok((partition, platform_id))
}

/// The canonical activity of an adapter conversation, by which listings order
/// it: its last activity, else its first, else the epoch.
pub(super) fn activity_key(transcript: &ConversationTranscript) -> String {
    let conversation = &transcript.conversation;
    let first = canonical(conversation.first_activity.as_deref());
    canonical(conversation.last_activity.as_deref())
        .or(first)
        .unwrap_or_else(|| format_chat_timestamp(DateTime::<Utc>::UNIX_EPOCH))
}

/// A message's position in time, for ordering.
fn message_time(message: &HistoryMessage) -> (i64, Option<DateTime<Utc>>) {
    (
        message.message.timestamp,
        instant(message.platform_time.as_deref()),
    )
}

/// Order messages by time (stably, so equal times keep the platform's order)
/// and keep at most [`MAX_MESSAGES_PER_CONVERSATION`], the newest; set the
/// count.
pub(super) fn normalize(mut transcript: ConversationTranscript) -> ConversationTranscript {
    transcript.messages.sort_by_key(message_time);
    if transcript.messages.len() > MAX_MESSAGES_PER_CONVERSATION {
        let excess = transcript.messages.len() - MAX_MESSAGES_PER_CONVERSATION;
        transcript.messages.drain(..excess);
    }
    transcript.conversation.message_count =
        u32::try_from(transcript.messages.len()).unwrap_or(u32::MAX);
    transcript
}

/// `stored` and `incoming` united (see the module documentation).
pub(super) fn merge(
    stored: ConversationTranscript,
    incoming: ConversationTranscript,
) -> ConversationTranscript {
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut messages: Vec<HistoryMessage> = Vec::new();
    for message in stored.messages.into_iter().chain(incoming.messages) {
        match by_id.get(message.id()) {
            Some(&index) => messages[index] = message,
            None => {
                by_id.insert(message.id().to_string(), messages.len());
                messages.push(message);
            }
        }
    }
    let mut conversation = incoming.conversation;
    let earliest =
        |a: Option<String>, b: Option<String>| match (instant(a.as_deref()), instant(b.as_deref()))
        {
            (Some(x), Some(y)) if y < x => b,
            (Some(_), _) => a,
            (None, _) => b,
        };
    let latest =
        |a: Option<String>, b: Option<String>| match (instant(a.as_deref()), instant(b.as_deref()))
        {
            (Some(x), Some(y)) if y > x => b,
            (Some(_), _) => a,
            (None, _) => b,
        };
    conversation.first_activity = earliest(
        conversation.first_activity,
        stored.conversation.first_activity,
    );
    conversation.last_activity = latest(
        conversation.last_activity,
        stored.conversation.last_activity,
    );
    for participant in stored.conversation.participants {
        if !conversation.participants.contains(&participant) {
            conversation.participants.push(participant);
        }
    }
    if conversation.title.is_empty() {
        conversation.title = stored.conversation.title;
    }
    if conversation.url.is_none() {
        conversation.url = stored.conversation.url;
    }
    normalize(ConversationTranscript {
        conversation,
        messages,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::conversation::{
        Conversation, ConversationUnit, HistoryAuthorRole, InboundMessage,
    };

    fn message(id: &str, at: i64, body: &str) -> HistoryMessage {
        HistoryMessage {
            message: InboundMessage {
                channel_type: "slack".to_string(),
                platform_message_id: id.to_string(),
                platform_chat_id: "C1".to_string(),
                platform_user_id: "U1".to_string(),
                author_display: None,
                body: body.to_string(),
                timestamp: at,
                thread_ref: None,
            },
            role: HistoryAuthorRole::OtherHuman,
            platform_time: None,
            edited_at: None,
            reply_to: None,
            reactions: Vec::new(),
            attachments: Vec::new(),
            model: None,
        }
    }

    fn transcript(
        messages: Vec<HistoryMessage>,
        first: &str,
        last: &str,
    ) -> ConversationTranscript {
        ConversationTranscript {
            conversation: Conversation {
                id: "x".to_string(),
                source: MESSAGES_SOURCE.to_string(),
                partition: Some("slack:T1.U1".to_string()),
                platform: "slack".to_string(),
                platform_conversation_id: Some("C1/2026-10-20".to_string()),
                unit: ConversationUnit::SlidingWindow,
                title: "#general".to_string(),
                participants: vec!["Ada".to_string()],
                first_activity: Some(first.to_string()),
                last_activity: Some(last.to_string()),
                message_count: 0,
                url: None,
            },
            messages,
        }
    }

    /// A merge unites messages by id (the newer copy wins), orders them by
    /// time, widens the activity range and unites participants; merging the
    /// same page twice changes nothing.
    #[test]
    fn writing_again_merges_by_message_id() {
        let stored = transcript(
            vec![message("1", 10, "first"), message("2", 20, "second")],
            "2026-10-20T08:00:00Z",
            "2026-10-20T09:00:00Z",
        );
        let mut incoming = transcript(
            vec![
                message("2", 20, "second, edited"),
                message("3", 15, "late reply"),
            ],
            "2026-10-20T08:30:00Z",
            "2026-10-20T10:00:00Z",
        );
        incoming.conversation.participants = vec!["Bea".to_string()];
        let merged = merge(stored, incoming.clone());
        let bodies: Vec<&str> = merged.messages.iter().map(|m| m.message.body.as_str()).collect();
        assert_eq!(bodies, ["first", "late reply", "second, edited"]);
        assert_eq!(merged.conversation.message_count, 3);
        assert_eq!(
            merged.conversation.first_activity.as_deref(),
            Some("2026-10-20T08:00:00Z")
        );
        assert_eq!(
            merged.conversation.last_activity.as_deref(),
            Some("2026-10-20T10:00:00Z")
        );
        assert_eq!(merged.conversation.participants, ["Bea", "Ada"]);
        let again = merge(merged.clone(), incoming);
        assert_eq!(again.messages, merged.messages);
    }

    /// A conversation keeps only its newest messages past the cap.
    #[test]
    fn a_conversation_keeps_its_newest_messages() {
        let messages: Vec<HistoryMessage> = (0..MAX_MESSAGES_PER_CONVERSATION + 3)
            .map(|i| message(&i.to_string(), i as i64, "m"))
            .collect();
        let kept = normalize(transcript(
            messages,
            "2026-10-20T08:00:00Z",
            "2026-10-20T09:00:00Z",
        ));
        assert_eq!(kept.messages.len(), MAX_MESSAGES_PER_CONVERSATION);
        assert_eq!(kept.messages[0].id(), "3");
    }
}
