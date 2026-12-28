// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `AHH1` chat history bundles: moving history between devices of one vault.
//!
//! Each device seals its history under its own history key, which never leaves
//! its OS store, so rows cannot be copied between databases. `ah chat-history
//! export` writes the selected sessions in the clear form `upsert_session`
//! takes ([`BundleEntry`]), each entry zstd-compressed and sealed under a
//! fresh data key; the data key is wrapped to the vault's **identity X25519
//! key**, and the whole file is signed with the vault's **identity Ed25519
//! key** (`specs/Platform-Login-and-Credential-Sync.md` § "Key hierarchy",
//! item 3). Any device unlocked into the same vault can import it; a bundle of
//! another vault is rejected. The design, the byte layout and the import
//! precedence rules are specified in `specs/Encrypted-Chat-History-Database.md`
//! § "Moving history between devices".
//!
//! This module adds no cryptography. It composes the existing primitives:
//! [`ah_vault_crypto::wrap::wrap_to_recipient`] (X25519 sealed-box wrap),
//! [`compress_and_encrypt_bytes`] (`AHZ1` zstd framing in the key-committing
//! `AV\x01` AEAD), SHA-256 and the domain-separated Ed25519 bundle signature
//! ([`ah_vault_crypto::sign::ProvenanceSigner::sign_chat_history_bundle`]).
//!
//! The identity private keys never enter this module: signing and unwrapping
//! are passed in as closures, so the CLI keeps them inside the vault session
//! and tests can forge bundles with keys of their own.
//!
//! Import is fail-closed. [`ParsedBundle::parse`] checks the whole structure,
//! [`ParsedBundle::verify`] checks the recipient key, the signer key, the
//! signature over every preceding byte, the key unwrap and every entry (AEAD,
//! schema, duplicates), and only a [`VerifiedBundle`] can be imported. Nothing
//! is written to the store before all of that has succeeded.

use std::collections::BTreeSet;
use std::ops::Range;

use ah_vault_crypto::sign::ProvenanceVerifier;
use ah_vault_crypto::wrap::{RecipientPublicKey, wrap_to_recipient};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::history::ChatSessionStore;

use super::sync::{
    is_archived_account_key, is_sync_provider, is_valid_account_key, sync_conversation_id,
};
use super::{
    ChatAeadCipher, ChatConversationPayload, ChatHistoryError, ChatHistoryResult, ChatOrigin,
    ChatSessionAccount, ChatSourceCapture, EncryptedChatHistoryStore, SessionKind, SymmetricKey,
    UpsertChatSessionRequest, compress_and_encrypt_bytes, decrypt_and_decompress_bytes,
    hmac_sha256, normalize_chat_timestamp, parse_chat_timestamp,
};

/// The bundle magic, the first four bytes of every `.ahh` file.
pub const BUNDLE_MAGIC: &[u8; 4] = b"AHH1";

/// The only format version this code reads and writes: 2, whose entries carry
/// their account (`specs/Encrypted-Chat-History-Database.md` § "Moving
/// history between devices", format version 2). A version 1 bundle carries
/// no account key and is refused (`unsupported-version`): there is no
/// compatibility path (`specs/Chat-History-Sync-State.md` §4.1.4).
pub const BUNDLE_FORMAT_VERSION: u8 = 2;

/// Largest bundle export writes and import reads (2 GiB). Import refuses a
/// larger file before reading it.
pub const MAX_BUNDLE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Longest source or recipient device label, in bytes of UTF-8.
pub const MAX_DEVICE_LABEL_BYTES: usize = 128;

/// AEAD Additional Authenticated Data prefix of a bundle entry. Each entry's
/// AAD is this prefix, the SHA-256 of the header bytes and the entry's index,
/// so a frame cannot be moved to another position or another bundle.
const ENTRY_AAD_DOMAIN: &[u8] = b"AH/chat-history/bundle-entry/v1";

/// Bounds on the wrapped data key (`E(32) ‖ AV blob`, 140 bytes today).
const MIN_WRAPPED_KEY_BYTES: usize = 32;
const MAX_WRAPPED_KEY_BYTES: usize = 1024;

/// Length of the trailing Ed25519 signature.
const SIGNATURE_LEN: usize = 64;

/// Bytes of the fixed part of the header that precede the source label.
const FIXED_PREFIX_LEN: usize = 8;

/// The AEAD every bundle entry is sealed with. XChaCha20-Poly1305's 192-bit
/// random nonce makes thousands of entries under one data key safe.
const BUNDLE_CIPHER: ChatAeadCipher = ChatAeadCipher::XChaCha20Poly1305;

/// The most bytes a bundle holds besides its entry frames: the header at its
/// largest (the fixed prefix, two labels of [`MAX_DEVICE_LABEL_BYTES`] with
/// their length bytes, the two identity keys, the creation time, the entry
/// count, the wrapped data key at its largest with its length), the body
/// length and the signature. A bundle whose entry frames
/// ([`sealed_entry_len`]) sum to `n` bytes is at most `n` plus this.
pub const MAX_BUNDLE_FRAMING_BYTES: u64 = (FIXED_PREFIX_LEN
    + 2 * (1 + MAX_DEVICE_LABEL_BYTES)
    + 32
    + 32
    + 8
    + 4
    + 2
    + MAX_WRAPPED_KEY_BYTES
    + 8
    + SIGNATURE_LEN) as u64;

/// One session as it travels in a bundle: exactly the fields of
/// [`UpsertChatSessionRequest`], so import writes it through the same upsert
/// as a backfill. The summary is not carried: the upsert derives it from the
/// payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleEntry {
    pub session_id: String,
    pub provider: String,
    pub profile_name: String,
    pub provider_conversation_id: Option<String>,
    pub origin: ChatOrigin,
    pub cipher: ChatAeadCipher,
    pub created_at: String,
    pub updated_at: String,
    pub payload: ChatConversationPayload,
    pub source: Option<ChatSourceCapture>,
    /// The session's account (format 2; `specs/Chat-History-Sync-State.md`
    /// §4.1): `id:<provider account id>`, or `archived:<n>` for an archive
    /// account (§4.1.4). Required for a chat session of a backfill provider,
    /// absent for any other.
    pub account_key: Option<String>,
    /// The account's label on the exporting device (§4.1.3), or null. The
    /// importing store records it only for an account it has no row for.
    pub account_email: Option<String>,
    /// Whether the account is an archive account; agrees with the key's form.
    pub account_archived: bool,
}

impl BundleEntry {
    /// The upsert request that writes this entry.
    pub fn into_upsert_request(self) -> UpsertChatSessionRequest {
        UpsertChatSessionRequest {
            session_id: self.session_id,
            provider: self.provider,
            profile_name: self.profile_name,
            provider_conversation_id: self.provider_conversation_id,
            origin: self.origin,
            cipher: self.cipher,
            created_at: self.created_at,
            updated_at: self.updated_at,
            payload: self.payload,
            source: self.source,
            account: self.account_key.map(|account_key| ChatSessionAccount {
                account_key,
                label: self.account_email,
            }),
        }
    }

    /// Check that the entry is a chat session a bundle may carry, with usable
    /// routing fields (`specs/Encrypted-Chat-History-Database.md` § "Moving
    /// history between devices", import step 6):
    ///
    /// - a human chat session, the sessions export selects;
    /// - or a chat Agent Harbor's browser automation created (origin
    ///   `agent_ask`, HSS6), when it carries a provider conversation id and no
    ///   `ahrPath`: the path of a recording on the device that made it means
    ///   nothing elsewhere. Export never selects one; the hub sync and the
    ///   creation-time send write them
    ///   (`specs/Hub-Synced-Session-Search.md` § "Browser-automation chats are
    ///   indexed when they are created").
    ///
    /// Import refuses anything else, so a bundle can never write an `ah ask`
    /// consultation without a provider conversation (nor one tied to a local
    /// recording) or a coding session.
    fn validate(&self) -> Result<(), String> {
        for (name, value) in [
            ("sessionId", &self.session_id),
            ("provider", &self.provider),
            ("profileName", &self.profile_name),
        ] {
            if value.trim().is_empty() {
                return Err(format!("{name} is empty"));
            }
        }
        if matches!(self.provider_conversation_id.as_deref(), Some(id) if id.trim().is_empty()) {
            return Err("providerConversationId is empty".to_string());
        }
        match &self.origin {
            ChatOrigin::Human { .. } => {}
            ChatOrigin::AgentAsk { ahr_path, .. } => {
                if self.provider_conversation_id.is_none() {
                    return Err(
                        "an agent_ask chat travels in a bundle only with its provider \
                         conversation id"
                            .to_string(),
                    );
                }
                if ahr_path.is_some() {
                    return Err(
                        "an agent_ask chat travels in a bundle without an ahrPath".to_string()
                    );
                }
            }
        }
        if self.provider == "coding"
            || self.payload.extra_metadata.contains_key("task_id")
            || self
                .payload
                .extra_metadata
                .get("session_kind")
                .is_some_and(|kind| SessionKind::parse(kind) != SessionKind::Chat)
        {
            return Err("only chat sessions travel in a bundle".to_string());
        }
        for (name, value) in [
            ("createdAt", &self.created_at),
            ("updatedAt", &self.updated_at),
        ] {
            if parse_chat_timestamp(value).is_none() {
                return Err(format!("{name} is not an RFC 3339 time"));
            }
        }
        if let Some(source) = &self.source {
            if source.provider != self.provider {
                return Err("the source capture names another provider".to_string());
            }
        }
        // Format 2: a backfill provider's session carries its account key, of
        // its provider's shape (`specs/Chat-History-Sync-State.md` §4.1.2),
        // and `accountArchived` agrees with the key's form.
        match (&self.account_key, is_sync_provider(&self.provider)) {
            (None, true) => return Err("accountKey is missing".to_string()),
            (Some(key), true) => {
                if !is_valid_account_key(&self.provider, key) {
                    return Err(format!(
                        "accountKey is not an account key of {}",
                        self.provider
                    ));
                }
                if self.account_archived != is_archived_account_key(key) {
                    return Err("accountArchived does not agree with accountKey".to_string());
                }
            }
            (Some(_), false) => {
                return Err("only a backfill provider's session carries an accountKey".to_string());
            }
            (None, false) if self.account_archived => {
                return Err("accountArchived is set without an accountKey".to_string());
            }
            (None, false) => {}
        }
        Ok(())
    }

    /// The conversation an entry is about, for the duplicate check: the
    /// provider, the account key and the bare conversation id of a backfill
    /// provider's session (two accounts' sessions of one id are two
    /// conversations, whatever the profile); the profile and the id as stored
    /// for any other session.
    fn conversation_key(&self) -> Option<(String, String, String)> {
        let conversation = self.provider_conversation_id.as_deref()?;
        Some(match &self.account_key {
            Some(key) if is_sync_provider(&self.provider) => (
                self.provider.clone(),
                key.clone(),
                sync_conversation_id(&self.provider, conversation),
            ),
            _ => (
                self.provider.clone(),
                format!("profile:{}", self.profile_name),
                conversation.to_string(),
            ),
        })
    }
}

/// The bundle header. The device labels are informational: trust comes from
/// the vault identity keys, not from these names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleHeader {
    /// The exporting device's id (its `this-device.json`), or empty.
    pub source_device: String,
    /// The label the exporter gave the intended device (`--to-device`), or empty.
    pub recipient_device: String,
    /// The vault identity X25519 public key the data key is wrapped to.
    pub recipient_x25519_public: [u8; 32],
    /// The vault identity Ed25519 public key that signed the bundle.
    pub signer_ed25519_public: [u8; 32],
    /// When the bundle was written, in Unix milliseconds.
    pub created_at_ms: i64,
    /// The number of entries.
    pub session_count: u32,
}

/// The identity public keys of the vault importing a bundle (from `umk.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleTrust {
    pub x25519_public: [u8; 32],
    pub ed25519_public: [u8; 32],
}

/// Why a bundle could not be written or imported. [`BundleError::code`] is the
/// stable machine-readable code the CLI reports.
#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("the bundle is {size} bytes, more than the {limit}-byte limit")]
    TooLarge { size: u64, limit: u64 },
    #[error("not a chat history bundle (no AHH1 magic)")]
    NotABundle,
    #[error("unsupported bundle format version {0}")]
    UnsupportedVersion(u8),
    #[error("the bundle is truncated: {0}")]
    Truncated(String),
    #[error("the bundle is malformed: {0}")]
    Malformed(String),
    #[error("the bundle was sealed to another vault's identity key, not this vault's")]
    WrongRecipient,
    #[error("the bundle was not signed by this vault's identity key")]
    UnknownSource,
    #[error("the bundle signature does not verify under this vault's identity key")]
    BadSignature,
    #[error("the bundle's data key could not be unwrapped: {0}")]
    KeyUnwrap(String),
    #[error("bundle entry {index} is invalid: {reason}")]
    BadEntry { index: u32, reason: String },
    #[error("no session matches the export selection")]
    NoSessions,
    #[error("the bundle could not be signed: {0}")]
    Sign(String),
    #[error("chat history store error: {0}")]
    Store(#[from] ChatHistoryError),
    #[error("writing session {session_id} failed after {written} sessions were written: {source}")]
    WriteFailed {
        session_id: String,
        written: usize,
        #[source]
        source: ChatHistoryError,
    },
}

impl BundleError {
    /// The stable error code (`specs/CLI/chat-history.md`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge { .. } => "too-large",
            Self::NotABundle => "not-a-bundle",
            Self::UnsupportedVersion(_) => "unsupported-version",
            Self::Truncated(_) => "truncated",
            Self::Malformed(_) => "malformed",
            Self::WrongRecipient => "wrong-recipient",
            Self::UnknownSource => "unknown-source",
            Self::BadSignature => "bad-signature",
            Self::KeyUnwrap(_) => "key-unwrap-failed",
            Self::BadEntry { .. } => "bad-entry",
            Self::NoSessions => "no-sessions",
            Self::Sign(_) => "sign-failed",
            Self::Store(_) => "store-error",
            Self::WriteFailed { .. } => "write-failed",
        }
    }
}

fn header_digest(header_bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(header_bytes).into()
}

/// AAD of entry `index`: binds it to this bundle's header (and so to its
/// wrapped data key) and to its position.
fn entry_aad(header_digest: &[u8; 32], index: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(ENTRY_AAD_DOMAIN.len() + 32 + 4);
    aad.extend_from_slice(ENTRY_AAD_DOMAIN);
    aad.extend_from_slice(header_digest);
    aad.extend_from_slice(&index.to_be_bytes());
    aad
}

fn check_label(label: &str, what: &str) -> Result<(), String> {
    if label.len() > MAX_DEVICE_LABEL_BYTES {
        return Err(format!(
            "the {what} label is longer than {MAX_DEVICE_LABEL_BYTES} bytes"
        ));
    }
    if label.chars().any(char::is_control) {
        return Err(format!("the {what} label contains a control character"));
    }
    Ok(())
}

/// Writes a bundle incrementally: the header first, then one entry at a time,
/// then the signature. The whole file is held in memory (it is capped at
/// [`MAX_BUNDLE_BYTES`]), plus one entry.
pub struct BundleBuilder {
    buf: Vec<u8>,
    header_digest: [u8; 32],
    body_len_offset: usize,
    data_key: SymmetricKey,
    session_count: u32,
    written: u32,
}

impl BundleBuilder {
    /// Start a bundle: generate the data key, wrap it to
    /// `header.recipient_x25519_public` and write the header.
    pub fn new(header: &BundleHeader) -> Result<Self, BundleError> {
        check_label(&header.source_device, "source device").map_err(BundleError::Malformed)?;
        check_label(&header.recipient_device, "recipient device")
            .map_err(BundleError::Malformed)?;
        if header.session_count == 0 {
            return Err(BundleError::NoSessions);
        }
        let data_key = SymmetricKey::generate();
        let wrapped = wrap_to_recipient(
            &RecipientPublicKey::from_bytes(header.recipient_x25519_public),
            &data_key,
        )
        .map_err(ChatHistoryError::from)?;
        if !(MIN_WRAPPED_KEY_BYTES..=MAX_WRAPPED_KEY_BYTES).contains(&wrapped.len()) {
            return Err(BundleError::Malformed(format!(
                "the wrapped data key is {} bytes",
                wrapped.len()
            )));
        }

        let mut buf = Vec::new();
        buf.extend_from_slice(BUNDLE_MAGIC);
        buf.push(BUNDLE_FORMAT_VERSION);
        buf.extend_from_slice(&[0, 0, 0]);
        for label in [&header.source_device, &header.recipient_device] {
            // `check_label` bounds the length to 128, so it fits in a byte.
            buf.push(label.len() as u8);
            buf.extend_from_slice(label.as_bytes());
        }
        buf.extend_from_slice(&header.recipient_x25519_public);
        buf.extend_from_slice(&header.signer_ed25519_public);
        buf.extend_from_slice(&header.created_at_ms.to_be_bytes());
        buf.extend_from_slice(&header.session_count.to_be_bytes());
        buf.extend_from_slice(&(wrapped.len() as u16).to_be_bytes());
        buf.extend_from_slice(&wrapped);
        let header_digest = header_digest(&buf);
        let body_len_offset = buf.len();
        buf.extend_from_slice(&0u64.to_be_bytes());
        Ok(Self {
            buf,
            header_digest,
            body_len_offset,
            data_key,
            session_count: header.session_count,
            written: 0,
        })
    }

    /// Seal and append the next entry.
    pub fn push(&mut self, entry: &BundleEntry) -> Result<(), BundleError> {
        if self.written >= self.session_count {
            return Err(BundleError::Malformed(format!(
                "more entries than the {} the header announces",
                self.session_count
            )));
        }
        entry.validate().map_err(|reason| BundleError::BadEntry {
            index: self.written,
            reason,
        })?;
        let json = serde_json::to_vec(entry).map_err(ChatHistoryError::from)?;
        let aad = entry_aad(&self.header_digest, self.written);
        let (blob, _) = compress_and_encrypt_bytes(BUNDLE_CIPHER, &self.data_key, &json, &aad)?;
        let frame_len = u32::try_from(blob.len()).map_err(|_| BundleError::BadEntry {
            index: self.written,
            reason: "the sealed entry exceeds 4 GiB".to_string(),
        })?;
        self.buf.extend_from_slice(&frame_len.to_be_bytes());
        self.buf.extend_from_slice(&blob);
        self.written += 1;
        if self.buf.len() as u64 + SIGNATURE_LEN as u64 > MAX_BUNDLE_BYTES {
            return Err(BundleError::TooLarge {
                size: self.buf.len() as u64 + SIGNATURE_LEN as u64,
                limit: MAX_BUNDLE_BYTES,
            });
        }
        Ok(())
    }

    /// Fill in the body length, sign everything written so far with `sign`
    /// (given the SHA-256 digest) and return the finished bundle.
    pub fn finish(
        mut self,
        sign: impl FnOnce(&[u8; 32]) -> Result<[u8; 64], String>,
    ) -> Result<Vec<u8>, BundleError> {
        if self.written != self.session_count {
            return Err(BundleError::Malformed(format!(
                "{} entries written, the header announces {}",
                self.written, self.session_count
            )));
        }
        let body_len = (self.buf.len() - self.body_len_offset - 8) as u64;
        self.buf[self.body_len_offset..self.body_len_offset + 8]
            .copy_from_slice(&body_len.to_be_bytes());
        let digest: [u8; 32] = Sha256::digest(&self.buf).into();
        let signature = sign(&digest).map_err(BundleError::Sign)?;
        self.buf.extend_from_slice(&signature);
        Ok(self.buf)
    }
}

/// The bytes `entry` takes in a bundle: its frame, the 4-byte length and
/// the sealed entry, exactly as [`BundleBuilder::push`] writes it. The sealed
/// length depends on the entry's compressed size and the cipher, not on the
/// data key or the AAD, so it is measured by sealing the entry once under a
/// throwaway key. `ah chat-history sync` splits its chats into bundles by it
/// (`specs/Hub-Synced-Session-Search.md` § "`ah chat-history sync`",
/// "Batches"); the entry is compressed twice, once here and once by the
/// builder.
///
/// # Errors
///
/// [`BundleError::BadEntry`] (index 0) for an entry a bundle cannot carry,
/// as [`BundleBuilder::push`] refuses it; [`BundleError::Store`] when the
/// entry exceeds the store's 64 MiB uncompressed limit or does not seal.
pub fn sealed_entry_len(entry: &BundleEntry) -> Result<u64, BundleError> {
    entry.validate().map_err(|reason| BundleError::BadEntry { index: 0, reason })?;
    let json = serde_json::to_vec(entry).map_err(ChatHistoryError::from)?;
    let (blob, _) =
        compress_and_encrypt_bytes(BUNDLE_CIPHER, &SymmetricKey::generate(), &json, &[])?;
    Ok(4 + blob.len() as u64)
}

/// Byte ranges of every field of a parsed bundle. Tests use it to tamper with
/// one field class at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleLayout {
    pub magic: Range<usize>,
    pub version: Range<usize>,
    pub reserved: Range<usize>,
    pub source_label_len: Range<usize>,
    pub source_label: Range<usize>,
    pub recipient_label_len: Range<usize>,
    pub recipient_label: Range<usize>,
    pub recipient_key: Range<usize>,
    pub signer_key: Range<usize>,
    pub created_at: Range<usize>,
    pub session_count: Range<usize>,
    pub wrapped_key_len: Range<usize>,
    pub wrapped_key: Range<usize>,
    pub body_len: Range<usize>,
    /// Per entry: its `u32` length field and its sealed blob.
    pub frames: Vec<(Range<usize>, Range<usize>)>,
    pub signature: Range<usize>,
}

/// A bundle whose structure has been checked, but not its keys, signature or
/// entries. Produced by [`ParsedBundle::parse`]; only
/// [`ParsedBundle::verify`] turns it into something importable.
#[derive(Debug)]
pub struct ParsedBundle<'a> {
    bytes: &'a [u8],
    header: BundleHeader,
    layout: BundleLayout,
}

/// A cursor over the bundle bytes that reports a short read as truncation.
struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize, what: &str) -> Result<Range<usize>, BundleError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| BundleError::Truncated(format!("it ends inside the {what}")))?;
        let range = self.pos..end;
        self.pos = end;
        Ok(range)
    }

    fn slice(&self, range: &Range<usize>) -> &'a [u8] {
        &self.bytes[range.clone()]
    }
}

impl<'a> ParsedBundle<'a> {
    /// Check the structure of `bytes`: magic, version, reserved bytes, every
    /// length field against the bytes that remain, the label grammar, frames
    /// that tile the body exactly and match the session count, and an exact
    /// total length. No key is needed.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, BundleError> {
        if bytes.len() as u64 > MAX_BUNDLE_BYTES {
            return Err(BundleError::TooLarge {
                size: bytes.len() as u64,
                limit: MAX_BUNDLE_BYTES,
            });
        }
        let magic_prefix = bytes.len().min(BUNDLE_MAGIC.len());
        if bytes[..magic_prefix] != BUNDLE_MAGIC[..magic_prefix] {
            return Err(BundleError::NotABundle);
        }
        let mut cur = Cursor { bytes, pos: 0 };
        let magic = cur.take(4, "magic")?;
        let version = cur.take(1, "format version")?;
        if bytes[version.start] != BUNDLE_FORMAT_VERSION {
            return Err(BundleError::UnsupportedVersion(bytes[version.start]));
        }
        let reserved = cur.take(3, "reserved bytes")?;
        if cur.slice(&reserved).iter().any(|b| *b != 0) {
            return Err(BundleError::Malformed(
                "the reserved bytes are not zero".to_string(),
            ));
        }
        debug_assert_eq!(cur.pos, FIXED_PREFIX_LEN);

        let mut read_label =
            |what: &str| -> Result<(Range<usize>, Range<usize>, String), BundleError> {
                let len_range = cur.take(1, &format!("{what} label length"))?;
                let len = usize::from(bytes[len_range.start]);
                let label_range = cur.take(len, &format!("{what} label"))?;
                let label = std::str::from_utf8(cur.slice(&label_range))
                    .map_err(|_| BundleError::Malformed(format!("the {what} label is not UTF-8")))?
                    .to_string();
                check_label(&label, what).map_err(BundleError::Malformed)?;
                Ok((len_range, label_range, label))
            };
        let (source_label_len, source_label, source_device) = read_label("source device")?;
        let (recipient_label_len, recipient_label, recipient_device) =
            read_label("recipient device")?;

        let recipient_key = cur.take(32, "recipient key")?;
        let signer_key = cur.take(32, "signer key")?;
        let created_at = cur.take(8, "creation time")?;
        let session_count_range = cur.take(4, "session count")?;
        let wrapped_key_len = cur.take(2, "wrapped key length")?;
        let wrapped_len = usize::from(u16::from_be_bytes(
            cur.slice(&wrapped_key_len).try_into().expect("2 bytes"),
        ));
        if !(MIN_WRAPPED_KEY_BYTES..=MAX_WRAPPED_KEY_BYTES).contains(&wrapped_len) {
            return Err(BundleError::Malformed(format!(
                "the wrapped data key length {wrapped_len} is out of range"
            )));
        }
        let wrapped_key = cur.take(wrapped_len, "wrapped data key")?;

        let body_len_range = cur.take(8, "body length")?;
        let body_len = u64::from_be_bytes(cur.slice(&body_len_range).try_into().expect("8 bytes"));
        let remaining = (bytes.len() - cur.pos) as u64;
        let needed = body_len
            .checked_add(SIGNATURE_LEN as u64)
            .ok_or_else(|| BundleError::Malformed("the body length overflows".to_string()))?;
        if remaining < needed {
            return Err(BundleError::Truncated(format!(
                "{remaining} bytes follow the header, the body and signature need {needed}"
            )));
        }
        if remaining > needed {
            return Err(BundleError::Malformed(format!(
                "{} bytes follow the signature",
                remaining - needed
            )));
        }
        // `body_len` fits: it is smaller than the slice length.
        let body_end = cur.pos + body_len as usize;

        let session_count =
            u32::from_be_bytes(cur.slice(&session_count_range).try_into().expect("4 bytes"));
        if session_count == 0 {
            return Err(BundleError::Malformed(
                "the bundle has no sessions".to_string(),
            ));
        }
        let mut frames = Vec::new();
        while cur.pos < body_end {
            if body_end - cur.pos < 4 {
                return Err(BundleError::Malformed(
                    "the body ends inside an entry length".to_string(),
                ));
            }
            let len_range = cur.take(4, "entry length")?;
            let frame_len =
                u32::from_be_bytes(cur.slice(&len_range).try_into().expect("4 bytes")) as usize;
            if frame_len == 0 || frame_len > body_end - cur.pos {
                return Err(BundleError::Malformed(format!(
                    "entry {} has length {frame_len}, which does not fit the body",
                    frames.len()
                )));
            }
            let blob_range = cur.take(frame_len, "entry")?;
            frames.push((len_range, blob_range));
            if frames.len() as u64 > u64::from(session_count) {
                return Err(BundleError::Malformed(format!(
                    "the body holds more than the {session_count} entries the header announces"
                )));
            }
        }
        if frames.len() as u64 != u64::from(session_count) {
            return Err(BundleError::Malformed(format!(
                "the body holds {} entries, the header announces {session_count}",
                frames.len()
            )));
        }
        let signature = cur.take(SIGNATURE_LEN, "signature")?;
        debug_assert_eq!(cur.pos, bytes.len());

        let header = BundleHeader {
            source_device,
            recipient_device,
            recipient_x25519_public: cur.slice(&recipient_key).try_into().expect("32 bytes"),
            signer_ed25519_public: cur.slice(&signer_key).try_into().expect("32 bytes"),
            created_at_ms: i64::from_be_bytes(cur.slice(&created_at).try_into().expect("8 bytes")),
            session_count,
        };
        let layout = BundleLayout {
            magic,
            version,
            reserved,
            source_label_len,
            source_label,
            recipient_label_len,
            recipient_label,
            recipient_key,
            signer_key,
            created_at,
            session_count: session_count_range,
            wrapped_key_len,
            wrapped_key,
            body_len: body_len_range,
            frames,
            signature,
        };
        Ok(Self {
            bytes,
            header,
            layout,
        })
    }

    /// The header, unauthenticated until [`Self::verify`] succeeds.
    pub fn header(&self) -> &BundleHeader {
        &self.header
    }

    /// The byte ranges of every field.
    pub fn layout(&self) -> &BundleLayout {
        &self.layout
    }

    /// Verify the bundle for the vault whose identity public keys are `trust`,
    /// in this order: the data key is wrapped to this vault's X25519 key; the
    /// header names this vault's Ed25519 key as signer; the signature over
    /// every preceding byte verifies under it; `unwrap` (this vault's identity
    /// X25519 private key) recovers the data key; and every entry opens under
    /// its AAD, parses, is a chat session a bundle may carry (a human chat,
    /// or a browser-automation chat with its provider conversation id; see
    /// `BundleEntry::validate`) and is not a duplicate. The first failure is
    /// returned.
    pub fn verify(
        self,
        trust: &BundleTrust,
        unwrap: impl FnOnce(&[u8]) -> Result<SymmetricKey, String>,
    ) -> Result<VerifiedBundle<'a>, BundleError> {
        // The two key comparisons read unauthenticated header fields, which
        // is sound because they can only reject: acceptance needs the
        // signature below to verify under this vault's own key.
        if self.header.recipient_x25519_public != trust.x25519_public {
            return Err(BundleError::WrongRecipient);
        }
        if self.header.signer_ed25519_public != trust.ed25519_public {
            return Err(BundleError::UnknownSource);
        }
        let verifier = ProvenanceVerifier::from_bytes(trust.ed25519_public)
            .map_err(|_| BundleError::UnknownSource)?;
        let signed = &self.bytes[..self.layout.signature.start];
        let digest: [u8; 32] = Sha256::digest(signed).into();
        let signature: [u8; 64] =
            self.bytes[self.layout.signature.clone()].try_into().expect("64 bytes");
        verifier
            .verify_chat_history_bundle(&digest, &signature)
            .map_err(|_| BundleError::BadSignature)?;

        let data_key =
            unwrap(&self.bytes[self.layout.wrapped_key.clone()]).map_err(BundleError::KeyUnwrap)?;
        let verified = VerifiedBundle {
            bytes: self.bytes,
            header_digest: header_digest(&self.bytes[..self.layout.body_len.start]),
            header: self.header,
            frames: self.layout.frames.into_iter().map(|(_, blob)| blob).collect(),
            data_key,
        };

        // Open and check every entry now, so that a bad entry is found before
        // import writes the ones before it. Entries are decoded again when
        // they are imported; only their keys are kept here.
        let mut session_ids = BTreeSet::new();
        let mut conversations = BTreeSet::new();
        for index in 0..verified.len() {
            let entry = verified.entry(index)?;
            let duplicate = |what: &str| BundleError::BadEntry {
                index,
                reason: format!("a second entry for the same {what}"),
            };
            if !session_ids.insert(entry.session_id.clone()) {
                return Err(duplicate("session id"));
            }
            if let Some(conversation) = entry.conversation_key() {
                if !conversations.insert(conversation) {
                    return Err(duplicate("provider conversation"));
                }
            }
        }
        Ok(verified)
    }
}

/// A bundle whose signature, data key and entries have all been verified.
pub struct VerifiedBundle<'a> {
    bytes: &'a [u8],
    header: BundleHeader,
    header_digest: [u8; 32],
    frames: Vec<Range<usize>>,
    data_key: SymmetricKey,
}

impl core::fmt::Debug for VerifiedBundle<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VerifiedBundle")
            .field("header", &self.header)
            .field("entries", &self.frames.len())
            .finish_non_exhaustive()
    }
}

impl VerifiedBundle<'_> {
    /// The authenticated header.
    pub fn header(&self) -> &BundleHeader {
        &self.header
    }

    /// The number of entries.
    pub fn len(&self) -> u32 {
        self.frames.len() as u32
    }

    /// Whether the bundle has no entries (never true for a parsed bundle).
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Decrypt, decompress, parse and validate entry `index`.
    pub fn entry(&self, index: u32) -> Result<BundleEntry, BundleError> {
        let bad = |reason: String| BundleError::BadEntry { index, reason };
        let frame = self
            .frames
            .get(index as usize)
            .ok_or_else(|| bad("no such entry".to_string()))?;
        let aad = entry_aad(&self.header_digest, index);
        let json = decrypt_and_decompress_bytes(&self.data_key, &self.bytes[frame.clone()], &aad)
            .map_err(|e| bad(e.to_string()))?;
        // Report only the error class and position: a serde message can quote
        // the offending value, which here is decrypted conversation content.
        let entry: BundleEntry = serde_json::from_slice(&json).map_err(|e| {
            bad(format!(
                "not a bundle entry ({:?} error at line {}, column {})",
                e.classify(),
                e.line(),
                e.column()
            ))
        })?;
        entry.validate().map_err(bad)?;
        Ok(entry)
    }
}

/// Which sessions `ah chat-history export` selects. Only human chat sessions
/// are ever selected; the filters narrow that set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundleExportFilter {
    /// Providers to include (`chatgpt`, `claude`, …); `None` includes all.
    pub providers: Option<Vec<String>>,
    /// A profile name or account email; `None` includes all.
    pub profile: Option<String>,
    /// Sessions whose `updated_at` is at or after this time; `None` includes all.
    pub since: Option<DateTime<Utc>>,
}

/// What export wrote.
#[derive(Debug, Clone)]
pub struct ExportedBundle {
    pub bytes: Vec<u8>,
    pub session_count: u32,
    pub with_source_count: u32,
}

/// What import does with one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportAction {
    /// No stored session matches: insert it.
    Inserted,
    /// The entry replaces the stored session.
    Updated,
    /// The stored session is kept.
    Skipped(SkipReason),
}

/// Why import keeps the stored session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The stored session has the entry's content and times.
    Unchanged,
    /// The stored session is as new as the entry or newer.
    Older,
    /// The stored session was captured through the provider's endpoint and
    /// the entry is a page-scraped copy without a source capture.
    KeptCaptured,
    /// No stored session matches (the account rule of
    /// `specs/Chat-History-Sync-State.md` §6.4 refused every candidate), but
    /// a stored session of another account holds the entry's session id.
    /// Inserting would overwrite that session, so it is not touched.
    AccountConflict,
}

impl SkipReason {
    /// The reason as reported (`unchanged`, `older`, `kept-captured`,
    /// `account-conflict`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unchanged => "unchanged",
            Self::Older => "older",
            Self::KeptCaptured => "kept-captured",
            Self::AccountConflict => "account-conflict",
        }
    }
}

/// One entry's outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedSession {
    /// The entry's session id.
    pub session_id: String,
    pub action: ImportAction,
}

/// The outcome of an import (or of a dry run).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub dry_run: bool,
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub older: usize,
    pub kept_captured: usize,
    pub account_conflict: usize,
    pub sessions: Vec<ImportedSession>,
}

impl ImportReport {
    /// The report in the JSON form `ah chat-history import --json` prints,
    /// without its `file` (`specs/CLI/chat-history.md` § "ah chat-history
    /// import", OUTPUT): the body of a `200` from the hub's
    /// `POST /api/v1/chat-history/import`
    /// (`specs/Hub-Synced-Session-Search.md` § "The ingestion route"), and
    /// what the command adds `file` to. `header` is the imported bundle's.
    pub fn to_json(&self, header: &BundleHeader) -> serde_json::Value {
        let skipped = self.unchanged + self.older + self.kept_captured + self.account_conflict;
        let sessions: Vec<serde_json::Value> = self
            .sessions
            .iter()
            .map(|s| match s.action {
                ImportAction::Inserted => {
                    serde_json::json!({ "sessionId": s.session_id, "action": "inserted" })
                }
                ImportAction::Updated => {
                    serde_json::json!({ "sessionId": s.session_id, "action": "updated" })
                }
                ImportAction::Skipped(reason) => serde_json::json!({
                    "sessionId": s.session_id,
                    "action": "skipped",
                    "reason": reason.as_str(),
                }),
            })
            .collect();
        serde_json::json!({
            "dryRun": self.dry_run,
            "sourceDevice": header.source_device,
            "recipientDevice": header.recipient_device,
            "createdAt": format_created_at(header.created_at_ms),
            "sessionCount": header.session_count,
            "inserted": self.inserted,
            "updated": self.updated,
            "skipped": {
                "total": skipped,
                "unchanged": self.unchanged,
                "older": self.older,
                "keptCaptured": self.kept_captured,
                "accountConflict": self.account_conflict,
            },
            "sessions": sessions,
        })
    }

    fn record(&mut self, session_id: String, action: ImportAction) {
        match action {
            ImportAction::Inserted => self.inserted += 1,
            ImportAction::Updated => self.updated += 1,
            ImportAction::Skipped(SkipReason::Unchanged) => self.unchanged += 1,
            ImportAction::Skipped(SkipReason::Older) => self.older += 1,
            ImportAction::Skipped(SkipReason::KeptCaptured) => self.kept_captured += 1,
            ImportAction::Skipped(SkipReason::AccountConflict) => self.account_conflict += 1,
        }
        self.sessions.push(ImportedSession { session_id, action });
    }
}

/// A bundle's creation time (Unix milliseconds) as the import report prints
/// it: RFC 3339 in UTC with milliseconds, or the number itself when it is out
/// of range.
pub fn format_created_at(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_else(|| ms.to_string())
}

/// Whether time `a` is after time `b` (both RFC 3339). An unparsable stored
/// time counts as older than any valid entry time, so a corrupt row can be
/// repaired; entry times were validated before.
fn is_after(a: &str, b: &str) -> bool {
    match (parse_chat_timestamp(a), parse_chat_timestamp(b)) {
        (Some(a), Some(b)) => a > b,
        (Some(_), None) => true,
        _ => false,
    }
}

/// The ids of the sessions export selects under `filter` from the
/// `chat_sessions` table of `pool`, in id order: human chat sessions
/// (`origin_kind = 'human'`, `session_kind = 'chat'`). Both chat-session
/// stores keep these columns (SDS3 cutover step 2).
pub(crate) async fn bundle_session_ids_in(
    pool: &sqlx::AnyPool,
    filter: &BundleExportFilter,
) -> Result<Vec<String>, BundleError> {
    let rows = sqlx::query(
        "SELECT session_id, provider, profile_name, account_email, updated_at \
         FROM chat_sessions \
         WHERE origin_kind = 'human' AND session_kind = 'chat' AND provider <> 'coding' \
         ORDER BY session_id",
    )
    .fetch_all(pool)
    .await
    .map_err(ChatHistoryError::from)?;
    let mut ids = Vec::new();
    for row in &rows {
        let session_id: String = row.try_get("session_id").map_err(ChatHistoryError::from)?;
        let provider: String = row.try_get("provider").map_err(ChatHistoryError::from)?;
        let profile_name: String = row.try_get("profile_name").map_err(ChatHistoryError::from)?;
        let account_email: Option<String> =
            row.try_get("account_email").map_err(ChatHistoryError::from)?;
        let updated_at: String = row.try_get("updated_at").map_err(ChatHistoryError::from)?;
        if bundle_selects(
            filter,
            &provider,
            &profile_name,
            account_email.as_deref(),
            &updated_at,
        ) {
            ids.push(session_id);
        }
    }
    Ok(ids)
}

/// Whether export selects a human chat session of `provider` and
/// `profile_name`, labelled `account_email` and updated at `updated_at`,
/// under `filter`: every store applies this one rule (a single-owner hub's
/// PostgreSQL content store to its decoded records, HSS6).
pub(crate) fn bundle_selects(
    filter: &BundleExportFilter,
    provider: &str,
    profile_name: &str,
    account_email: Option<&str>,
    updated_at: &str,
) -> bool {
    if let Some(providers) = &filter.providers {
        if !providers.iter().any(|selected| selected == provider) {
            return false;
        }
    }
    if let Some(profile) = &filter.profile {
        if profile_name != profile && account_email != Some(profile.as_str()) {
            return false;
        }
    }
    if let Some(since) = filter.since {
        if parse_chat_timestamp(updated_at).is_none_or(|t| t < since) {
            return false;
        }
    }
    true
}

/// The stored session an import of `entry` would write over, from the
/// `chat_sessions` table on `conn`, found as `upsert_session` finds it: the
/// resolved write target (`target_id` is the entry's session id, or the
/// session its alias names). `source_column` names the table's
/// source-capture column.
pub(crate) async fn import_target_in(
    conn: &mut sqlx::AnyConnection,
    entry: &BundleEntry,
    target_id: &str,
    source_column: &str,
) -> ChatHistoryResult<ImportTarget> {
    let identity = import_identity(entry);
    let target =
        super::sync::resolve_write_target_in(conn, &identity, target_id, source_column).await?;
    let Some(target) = target else {
        if super::sync::unmatched_write_collides(conn, &identity).await? {
            return Ok(ImportTarget::Collides);
        }
        return Ok(ImportTarget::Missing);
    };
    let row = sqlx::query(&format!(
        "SELECT session_id, created_at, updated_at, content_hash, \
         CASE WHEN {source_column} IS NULL THEN 0 ELSE 1 END AS has_source \
         FROM chat_sessions WHERE session_id = ?"
    ))
    .bind(&target.session_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(ImportTarget::Missing);
    };
    Ok(ImportTarget::Stored(StoredImportTarget {
        session_id: row.try_get("session_id")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        content_hash: row.try_get("content_hash")?,
        has_source: row.try_get::<i64, _>("has_source")? != 0,
    }))
}

/// The write identity of an import entry (`validate` admits chat sessions
/// only).
pub(crate) fn import_identity(entry: &BundleEntry) -> super::sync::WriteIdentity<'_> {
    super::sync::WriteIdentity {
        session_id: &entry.session_id,
        provider: &entry.provider,
        profile_name: &entry.profile_name,
        provider_conversation_id: entry.provider_conversation_id.as_deref(),
        is_chat: true,
        account_key: entry.account_key.as_deref(),
    }
}

/// What an import finds stored for an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportTarget {
    /// No stored session matches, and none holds the entry's id.
    Missing,
    /// No stored session matches, but one of another account holds the
    /// entry's session id (`specs/Chat-History-Sync-State.md` §6.4).
    Collides,
    /// The stored session the entry would replace.
    Stored(StoredImportTarget),
}

/// The stored session an import compares an entry with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredImportTarget {
    pub session_id: String,
    pub created_at: String,
    pub updated_at: String,
    /// The store's own `content_hash` of the stored payload; compared with
    /// [`crate::history::ChatSessionStore::content_hash_of`] of the entry's.
    pub content_hash: Vec<u8>,
    pub has_source: bool,
}

/// The bundle entry of a stored session: its routing columns, payload and
/// source capture. A row that cannot be read is an error, never silently
/// left out.
pub async fn bundle_entry_from(
    store: &dyn ChatSessionStore,
    session_id: &str,
) -> Result<Option<BundleEntry>, BundleError> {
    let Some(session) = store.get_session(session_id).await? else {
        return Ok(None);
    };
    let source = store.get_session_source(session_id).await?;
    let account_archived = session.account_key.as_deref().is_some_and(is_archived_account_key);
    Ok(Some(BundleEntry {
        account_key: session.account_key,
        account_email: session.account_label,
        account_archived,
        session_id: session.session_id,
        provider: session.provider,
        profile_name: session.profile_name,
        provider_conversation_id: session.provider_conversation_id,
        origin: session.origin,
        cipher: session.cipher,
        created_at: session.created_at,
        updated_at: session.updated_at,
        payload: session.payload,
        source,
    }))
}

/// Write a bundle of the sessions of `store` that `filter` selects (see
/// [`EncryptedChatHistoryStore::export_bundle`]).
pub async fn export_bundle_from(
    store: &dyn ChatSessionStore,
    filter: &BundleExportFilter,
    mut header: BundleHeader,
    sign: impl FnOnce(&[u8; 32]) -> Result<[u8; 64], String>,
) -> Result<ExportedBundle, BundleError> {
    let ids = store.bundle_session_ids(filter).await?;
    if ids.is_empty() {
        return Err(BundleError::NoSessions);
    }
    header.session_count = u32::try_from(ids.len())
        .map_err(|_| BundleError::Malformed("more than 2^32 sessions".to_string()))?;
    let mut builder = BundleBuilder::new(&header)?;
    let mut with_source_count = 0u32;
    for id in &ids {
        // The id came from the same table a moment ago; a row deleted
        // since then is an error rather than a short bundle.
        let entry = bundle_entry_from(store, id).await?.ok_or_else(|| {
            BundleError::Store(ChatHistoryError::InvalidArgument(format!(
                "session {id} disappeared during the export"
            )))
        })?;
        if entry.source.is_some() {
            with_source_count += 1;
        }
        builder.push(&entry)?;
    }
    let bytes = builder.finish(sign)?;
    Ok(ExportedBundle {
        bytes,
        session_count: header.session_count,
        with_source_count,
    })
}

/// Decide what importing `entry` into `store` does, without writing (see
/// [`EncryptedChatHistoryStore::import_decision`] for the rules).
pub async fn import_decision_in(
    store: &dyn ChatSessionStore,
    entry: &BundleEntry,
) -> Result<ImportAction, BundleError> {
    let target = match store.import_target(entry).await? {
        // Decided here, before any write, so the dry run reports it and
        // the real import never meets `upsert_session`'s refusal.
        ImportTarget::Collides => return Ok(ImportAction::Skipped(SkipReason::AccountConflict)),
        ImportTarget::Missing => return Ok(ImportAction::Inserted),
        ImportTarget::Stored(target) => target,
    };
    if target.has_source && entry.source.is_none() {
        return Ok(ImportAction::Skipped(SkipReason::KeptCaptured));
    }
    // The same expression `upsert_session` stores as `content_hash`.
    let payload_json = serde_json::to_vec(&entry.payload).map_err(ChatHistoryError::from)?;
    let entry_hash = store.content_hash_of(&payload_json);
    let same_times = normalize_chat_timestamp(&entry.created_at) == target.created_at
        && normalize_chat_timestamp(&entry.updated_at) == target.updated_at;
    if same_times
        && target.content_hash == entry_hash
        && target.has_source == entry.source.is_some()
    {
        let stored_source = store.get_session_source(&target.session_id).await?;
        if stored_source == entry.source {
            return Ok(ImportAction::Skipped(SkipReason::Unchanged));
        }
    }
    if entry.source.is_some() && !target.has_source {
        return Ok(ImportAction::Updated);
    }
    if !is_after(&entry.updated_at, &target.updated_at) {
        return Ok(ImportAction::Skipped(SkipReason::Older));
    }
    Ok(ImportAction::Updated)
}

/// Import a verified bundle into `store` (see
/// [`EncryptedChatHistoryStore::import_bundle`]).
pub async fn import_bundle_into(
    store: &dyn ChatSessionStore,
    bundle: &VerifiedBundle<'_>,
    dry_run: bool,
) -> Result<ImportReport, BundleError> {
    let mut report = ImportReport {
        dry_run,
        ..ImportReport::default()
    };
    for index in 0..bundle.len() {
        let entry = bundle.entry(index)?;
        let action = import_decision_in(store, &entry).await?;
        report.record(entry.session_id, action);
    }
    if dry_run {
        return Ok(report);
    }
    let mut written = 0usize;
    for index in 0..bundle.len() {
        if matches!(
            report.sessions[index as usize].action,
            ImportAction::Skipped(_)
        ) {
            continue;
        }
        let entry = bundle.entry(index)?;
        let session_id = entry.session_id.clone();
        store
            .upsert_imported_session(&entry.into_upsert_request())
            .await
            .map_err(|source| BundleError::WriteFailed {
                session_id,
                written,
                source,
            })?;
        written += 1;
    }
    Ok(report)
}

impl EncryptedChatHistoryStore {
    /// The ids of the sessions export selects under `filter`, in id order:
    /// human chat sessions (`origin_kind = 'human'`, `session_kind = 'chat'`).
    pub async fn bundle_session_ids(
        &self,
        filter: &BundleExportFilter,
    ) -> Result<Vec<String>, BundleError> {
        bundle_session_ids_in(&self.pool, filter).await
    }

    /// The bundle entry of a stored session: its routing columns, decrypted
    /// payload and decrypted source capture. A row that cannot be decrypted
    /// is an error, never silently left out.
    pub async fn bundle_entry(&self, session_id: &str) -> Result<Option<BundleEntry>, BundleError> {
        bundle_entry_from(self, session_id).await
    }

    /// Write a bundle of the sessions `filter` selects. `header` supplies the
    /// labels, keys and time; its `session_count` is replaced by the number
    /// of sessions selected. `sign` signs the digest with the vault identity
    /// Ed25519 key.
    pub async fn export_bundle(
        &self,
        filter: &BundleExportFilter,
        header: BundleHeader,
        sign: impl FnOnce(&[u8; 32]) -> Result<[u8; 64], String>,
    ) -> Result<ExportedBundle, BundleError> {
        export_bundle_from(self, filter, header, sign).await
    }

    /// Decide what importing `entry` does, without writing. The stored
    /// session is found as `upsert_session` finds it (an alias resolved, then
    /// the same provider, account key and conversation id of
    /// `specs/Chat-History-Sync-State.md` §6.4, ignoring the profile). Rules, in order
    /// (`specs/Encrypted-Chat-History-Database.md` § "Import"):
    ///
    /// 1. nothing stored: insert, unless a session of another account holds
    ///    the entry's session id: then keep that session and skip the entry (`account-conflict`;
    ///    `specs/Chat-History-Sync-State.md` §6.4), the same check
    ///    `upsert_session` refuses such a write with;
    /// 2. the stored session has a source capture and the entry has none (a
    ///    page-scraped copy): keep the stored one;
    /// 3. same payload (by the store's own `content_hash`), same source
    ///    capture and same times: unchanged;
    /// 4. the entry has a source capture and the stored session has none:
    ///    update;
    /// 5. the entry's `updated_at` is not later than the stored one: keep
    ///    the stored one (equal times with different content keep the local
    ///    row);
    /// 6. otherwise update.
    pub async fn import_decision(&self, entry: &BundleEntry) -> Result<ImportAction, BundleError> {
        import_decision_in(self, entry).await
    }

    /// The stored session an import of `entry` would replace (rule 1 of
    /// [`Self::import_decision`]): an alias resolves to its target, and a
    /// chat session of a backfill provider matches by provider, account key
    /// and conversation id, ignoring the profile.
    pub(crate) async fn import_target_of(
        &self,
        entry: &BundleEntry,
    ) -> ChatHistoryResult<ImportTarget> {
        let mut conn = self.pool.acquire().await?;
        let identity = import_identity(entry);
        let target_id = if super::sync::write_is_keyed(&identity) {
            super::sync::resolve_alias(&mut conn, &self.scope, &entry.session_id).await?
        } else {
            entry.session_id.clone()
        };
        import_target_in(
            &mut conn,
            entry,
            &target_id,
            super::sync::SEALED_SOURCE_COLUMN,
        )
        .await
    }

    /// The store's `content_hash` of a payload's JSON: its keyed HMAC.
    pub(crate) fn content_hash_of_payload(&self, payload_json: &[u8]) -> Vec<u8> {
        hmac_sha256(self.keys.payload_aead_key().as_bytes(), payload_json).to_vec()
    }

    /// Import a verified bundle. Every decision is made first, without
    /// writing; then each inserted or updated entry goes through
    /// [`EncryptedChatHistoryStore::upsert_session`], which re-seals it
    /// under this device's history key and re-indexes it. A skipped entry is
    /// not written at all, so importing the same bundle twice leaves the
    /// store byte-identical. With `dry_run`, nothing is written.
    ///
    /// A write that fails part-way leaves the sessions before it written
    /// ([`BundleError::WriteFailed`] says how many); importing again
    /// completes the rest.
    pub async fn import_bundle(
        &self,
        bundle: &VerifiedBundle<'_>,
        dry_run: bool,
    ) -> Result<ImportReport, BundleError> {
        import_bundle_into(self, bundle, dry_run).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;
    use crate::chat_history::{ChatCitation, ChatRole, ChatSurface, ChatTurn};
    use ah_vault_crypto::sign::ProvenanceSigner;
    use ah_vault_crypto::wrap::{RecipientKeypair, unwrap_with_recipient};
    use std::collections::BTreeMap;

    /// A vault identity for tests: real X25519 and Ed25519 keypairs.
    struct Identity {
        x25519: RecipientKeypair,
        ed25519: ProvenanceSigner,
    }

    impl Identity {
        fn new() -> Self {
            Self {
                x25519: RecipientKeypair::generate(),
                ed25519: ProvenanceSigner::generate(),
            }
        }

        fn trust(&self) -> BundleTrust {
            BundleTrust {
                x25519_public: self.x25519.public().to_bytes(),
                ed25519_public: self.ed25519.verifying_key().to_bytes(),
            }
        }

        fn header(&self, session_count: u32) -> BundleHeader {
            BundleHeader {
                source_device: "device-a-0001".to_string(),
                recipient_device: "device-b".to_string(),
                recipient_x25519_public: self.x25519.public().to_bytes(),
                signer_ed25519_public: self.ed25519.verifying_key().to_bytes(),
                created_at_ms: 1_790_000_000_000,
                session_count,
            }
        }

        fn sign(&self) -> impl FnOnce(&[u8; 32]) -> Result<[u8; 64], String> + '_ {
            |digest| Ok(self.ed25519.sign_chat_history_bundle(digest))
        }

        fn unwrap(&self) -> impl FnOnce(&[u8]) -> Result<SymmetricKey, String> + '_ {
            |wrapped| unwrap_with_recipient(&self.x25519, wrapped).map_err(|e| e.to_string())
        }
    }

    /// The account of the invented entries (`specs/Chat-History-Sync-State.md`
    /// §4.1: a ChatGPT `user.id`).
    const ACCOUNT_KEY: &str = "id:user-Ex4mpleAcc0untId00000001";

    fn entry(id: &str, updated_at: &str, body: &str, captured: bool) -> BundleEntry {
        let mut extra_metadata = BTreeMap::new();
        extra_metadata.insert("session_kind".to_string(), "chat".to_string());
        BundleEntry {
            session_id: format!("chatgpt:alice.example@example.test:{id}"),
            provider: "chatgpt".to_string(),
            profile_name: "alice.example@example.test".to_string(),
            provider_conversation_id: Some(id.to_string()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            created_at: "2026-10-01T08:00:00.000Z".to_string(),
            updated_at: updated_at.to_string(),
            payload: ChatConversationPayload {
                title: format!("Title {id}"),
                provider_url: None,
                model: Some("gpt-test".to_string()),
                turns: vec![ChatTurn {
                    turn_index: 0,
                    role: ChatRole::Assistant,
                    content: body.to_string(),
                    created_at: None,
                    model: None,
                    citations: vec![ChatCitation {
                        index: 1,
                        url: Some("https://example.test/source".to_string()),
                        title: Some("Source".to_string()),
                        cited_text: None,
                        kind: None,
                    }],
                }],
                extra_metadata,
            },
            source: captured.then(|| ChatSourceCapture {
                provider: "chatgpt".to_string(),
                schema: "chatgpt.backend-api.conversation/v1".to_string(),
                captured_at: "2026-10-01T09:00:00.000Z".to_string(),
                body: format!("{{\"body\":\"{body}\"}}"),
            }),
            account_key: Some(ACCOUNT_KEY.to_string()),
            account_email: Some("alice.example@example.test".to_string()),
            account_archived: false,
        }
    }

    fn build(identity: &Identity, entries: &[BundleEntry]) -> Vec<u8> {
        let mut builder = BundleBuilder::new(&identity.header(entries.len() as u32)).unwrap();
        for e in entries {
            builder.push(e).unwrap();
        }
        builder.finish(identity.sign()).unwrap()
    }

    fn open(identity: &Identity, bytes: &[u8]) -> Result<Vec<BundleEntry>, BundleError> {
        let verified = ParsedBundle::parse(bytes)?.verify(&identity.trust(), identity.unwrap())?;
        (0..verified.len()).map(|i| verified.entry(i)).collect()
    }

    async fn store(seed: u8) -> EncryptedChatHistoryStore {
        let db = Database::open_in_memory().await.unwrap();
        EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::from_bytes([seed; 32]),
        )
        .await
        .unwrap()
    }

    #[test]
    fn bundle_round_trips_entries_exactly() {
        let identity = Identity::new();
        let entries = vec![
            entry("conv-1", "2026-10-02T00:00:00.000Z", "zephyr one", true),
            entry("conv-2", "2026-10-03T00:00:00.000Z", "zephyr two", false),
        ];
        let bytes = build(&identity, &entries);
        assert_eq!(&bytes[..4], BUNDLE_MAGIC);
        assert!(
            !bytes.windows(b"zephyr".len()).any(|w| w == b"zephyr"),
            "no entry content in the clear"
        );
        let parsed = ParsedBundle::parse(&bytes).unwrap();
        assert_eq!(parsed.header(), &identity.header(2));
        assert_eq!(open(&identity, &bytes).unwrap(), entries);
    }

    /// `sealed_entry_len` is each entry's frame exactly as the builder writes
    /// it, and a bundle is at most its frames plus `MAX_BUNDLE_FRAMING_BYTES`
    /// (the bound `ah chat-history sync` splits its batches by).
    #[test]
    fn sealed_entry_len_is_the_frame_the_builder_writes() {
        let identity = Identity::new();
        let entries = vec![
            entry("conv-1", "2026-10-02T00:00:00.000Z", "zephyr one", true),
            entry(
                "conv-2",
                "2026-10-03T00:00:00.000Z",
                &"zephyr ".repeat(5_000),
                false,
            ),
        ];
        let bytes = build(&identity, &entries);
        let parsed = ParsedBundle::parse(&bytes).unwrap();
        let mut frames = 0u64;
        for (entry, (len_field, blob)) in entries.iter().zip(&parsed.layout().frames) {
            let measured = sealed_entry_len(entry).unwrap();
            assert_eq!(measured, (len_field.len() + blob.len()) as u64);
            frames += measured;
        }
        assert!(bytes.len() as u64 <= frames + MAX_BUNDLE_FRAMING_BYTES);

        // An entry a bundle cannot carry is refused as the builder refuses it.
        let mut coding = entry("conv-3", "2026-10-03T00:00:00.000Z", "x", false);
        coding.provider = "coding".to_string();
        assert!(matches!(
            sealed_entry_len(&coding),
            Err(BundleError::BadEntry { .. })
        ));
    }

    /// Every single-byte change anywhere in a bundle is rejected, before any
    /// entry is returned.
    #[test]
    fn bundle_every_byte_flip_rejected() {
        let identity = Identity::new();
        let entries = vec![
            entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true),
            entry("conv-2", "2026-10-03T00:00:00.000Z", "two", false),
        ];
        let bytes = build(&identity, &entries);
        open(&identity, &bytes).expect("the untampered bundle verifies");
        for i in 0..bytes.len() {
            let mut tampered = bytes.clone();
            tampered[i] ^= 0x01;
            assert!(
                open(&identity, &tampered).is_err(),
                "flipping byte {i} of {} must be rejected",
                bytes.len()
            );
        }
    }

    /// Each field class fails with its own code.
    #[test]
    fn bundle_rejection_codes_per_field() {
        let identity = Identity::new();
        let bytes = build(
            &identity,
            &[
                entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true),
                entry("conv-2", "2026-10-03T00:00:00.000Z", "two", false),
            ],
        );
        let layout = ParsedBundle::parse(&bytes).unwrap().layout().clone();
        let flip = |at: usize| {
            let mut t = bytes.clone();
            t[at] ^= 0x01;
            open(&identity, &t).unwrap_err().code()
        };
        assert_eq!(flip(layout.magic.start), "not-a-bundle");
        assert_eq!(flip(layout.version.start), "unsupported-version");
        assert_eq!(flip(layout.reserved.start), "malformed");
        assert_eq!(flip(layout.recipient_key.start), "wrong-recipient");
        assert_eq!(flip(layout.signer_key.end - 1), "unknown-source");
        for at in [
            layout.source_label.start,
            layout.recipient_label.start,
            layout.created_at.end - 1,
            layout.wrapped_key.start,
            layout.wrapped_key.end - 1,
            layout.frames[0].1.start,
            layout.frames[1].1.end - 1,
            layout.signature.start,
            layout.signature.end - 1,
        ] {
            assert_eq!(flip(at), "bad-signature", "byte {at}");
        }
        assert_eq!(flip(layout.session_count.end - 1), "malformed");
        // One more body byte than present is a truncation, one fewer leaves
        // a trailing byte.
        let expected = if bytes[layout.body_len.end - 1] & 1 == 0 {
            "truncated"
        } else {
            "malformed"
        };
        assert_eq!(flip(layout.body_len.end - 1), expected);
    }

    #[test]
    fn bundle_truncation_and_trailing_bytes_rejected() {
        let identity = Identity::new();
        let bytes = build(
            &identity,
            &[entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true)],
        );
        for len in 0..bytes.len() {
            let code = open(&identity, &bytes[..len]).unwrap_err().code();
            assert_eq!(code, "truncated", "cut at {len} of {}", bytes.len());
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(open(&identity, &longer).unwrap_err().code(), "malformed");
    }

    #[test]
    fn bundle_of_another_vault_rejected() {
        let ours = Identity::new();
        let theirs = Identity::new();
        let entries = [entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true)];
        // Sealed and signed by the other vault.
        let foreign = build(&theirs, &entries);
        assert_eq!(open(&ours, &foreign).unwrap_err().code(), "wrong-recipient");

        // Sealed to our key but signed by the other vault's key, which the
        // header names honestly or claims is ours.
        for claimed in [theirs.ed25519.verifying_key(), ours.ed25519.verifying_key()] {
            let mut header = ours.header(1);
            header.signer_ed25519_public = claimed.to_bytes();
            let mut builder = BundleBuilder::new(&header).unwrap();
            builder.push(&entries[0]).unwrap();
            let forged = builder.finish(theirs.sign()).unwrap();
            let expected = if claimed.to_bytes() == ours.trust().ed25519_public {
                "bad-signature"
            } else {
                "unknown-source"
            };
            assert_eq!(open(&ours, &forged).unwrap_err().code(), expected);
        }
    }

    /// Reordered or duplicated frames fail their AAD or the duplicate check
    /// even when the signature is computed over the changed bytes.
    #[test]
    fn bundle_reordered_and_duplicate_entries_rejected() {
        let identity = Identity::new();
        let e1 = entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true);
        let e2 = entry("conv-2", "2026-10-03T00:00:00.000Z", "two", false);
        let bytes = build(&identity, &[e1.clone(), e2]);
        let layout = ParsedBundle::parse(&bytes).unwrap().layout().clone();
        let body = &bytes[layout.body_len.end..layout.signature.start];
        let (f0, f1) = (&layout.frames[0], &layout.frames[1]);
        let frame = |r: &(Range<usize>, Range<usize>)| bytes[r.0.start..r.1.end].to_vec();
        let mut swapped = bytes[..layout.body_len.end].to_vec();
        swapped.extend(frame(f1));
        swapped.extend(frame(f0));
        assert_eq!(swapped.len() - layout.body_len.end, body.len());
        let digest: [u8; 32] = Sha256::digest(&swapped).into();
        swapped.extend(identity.ed25519.sign_chat_history_bundle(&digest));
        assert_eq!(open(&identity, &swapped).unwrap_err().code(), "bad-entry");

        let mut builder = BundleBuilder::new(&identity.header(2)).unwrap();
        builder.push(&e1).unwrap();
        builder.push(&e1).unwrap();
        let duplicate = builder.finish(identity.sign()).unwrap();
        assert_eq!(open(&identity, &duplicate).unwrap_err().code(), "bad-entry");
    }

    /// Reassemble a bundle from `header` (the bytes before the body length)
    /// and whole frames (length field and blob), and sign it with
    /// `identity`, as a holder of the vault identity key could.
    fn resign(identity: &Identity, header: &[u8], frames: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = frames.concat();
        let mut out = header.to_vec();
        out.extend_from_slice(&(body.len() as u64).to_be_bytes());
        out.extend(body);
        let digest: [u8; 32] = Sha256::digest(&out).into();
        out.extend(identity.ed25519.sign_chat_history_bundle(&digest));
        out
    }

    /// The header bytes and whole frames of a bundle.
    fn split(bytes: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let layout = ParsedBundle::parse(bytes).unwrap().layout().clone();
        let frames = layout
            .frames
            .iter()
            .map(|(len, blob)| bytes[len.start..blob.end].to_vec())
            .collect();
        (bytes[..layout.body_len.start].to_vec(), frames)
    }

    /// Even re-signed with the vault's own key, a bundle whose entries were
    /// dropped (with the count adjusted) or spliced in from another bundle of
    /// the same vault fails the per-entry AAD, which binds each entry to its
    /// header hash and index.
    #[test]
    fn bundle_dropped_and_spliced_entries_rejected() {
        let identity = Identity::new();
        let e1 = entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true);
        let e2 = entry("conv-2", "2026-10-03T00:00:00.000Z", "two", false);
        let e3 = entry("conv-3", "2026-10-04T00:00:00.000Z", "three", true);
        let first = build(&identity, &[e1.clone(), e2.clone()]);
        let second = build(&identity, &[e3.clone(), e1.clone()]);
        let (header, frames) = split(&first);
        let (second_header, second_frames) = split(&second);

        // Positive control: reassembling the untouched parts verifies.
        let same = resign(&identity, &header, &frames);
        assert_eq!(
            open(&identity, &same).unwrap(),
            vec![e1.clone(), e2.clone()]
        );

        // Drop the last entry and announce one session.
        let layout = ParsedBundle::parse(&first).unwrap().layout().clone();
        let mut one = header.clone();
        one[layout.session_count.clone()].copy_from_slice(&1u32.to_be_bytes());
        let dropped = resign(&identity, &one, &frames[..1]);
        assert_eq!(open(&identity, &dropped).unwrap_err().code(), "bad-entry");
        // Drop the first entry instead.
        let dropped_first = resign(&identity, &one, &frames[1..]);
        assert_eq!(
            open(&identity, &dropped_first).unwrap_err().code(),
            "bad-entry"
        );

        // Splice the second bundle's entry 0 in at the same index of the first.
        let spliced = resign(
            &identity,
            &header,
            &[second_frames[0].clone(), frames[1].clone()],
        );
        assert_eq!(open(&identity, &spliced).unwrap_err().code(), "bad-entry");
        // Or the first bundle's entries under the second bundle's header.
        let rehomed = resign(&identity, &second_header, &frames);
        assert_eq!(open(&identity, &rehomed).unwrap_err().code(), "bad-entry");
    }

    /// A signed bundle whose first entry is valid and whose second is not is
    /// rejected as a whole: the first entry is not written either.
    #[tokio::test]
    async fn import_writes_nothing_when_a_later_entry_is_bad() {
        let identity = Identity::new();
        let e1 = entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true);
        let e2 = entry("conv-2", "2026-10-03T00:00:00.000Z", "two", false);
        let other = build(&identity, &[e2.clone(), e1.clone()]);
        let (header, frames) = split(&build(&identity, &[e1, e2]));
        let (_, other_frames) = split(&other);
        let bad = resign(
            &identity,
            &header,
            &[frames[0].clone(), other_frames[1].clone()],
        );

        let local = store(5).await;
        let result = match ParsedBundle::parse(&bad)
            .and_then(|parsed| parsed.verify(&identity.trust(), identity.unwrap()))
        {
            Ok(verified) => local.import_bundle(&verified, false).await.map(|_| ()),
            Err(err) => Err(err),
        };
        assert_eq!(result.unwrap_err().code(), "bad-entry");
        assert!(
            local
                .bundle_session_ids(&BundleExportFilter::default())
                .await
                .unwrap()
                .is_empty(),
            "the valid first entry was written"
        );
    }

    /// A schema error in a decrypted entry never quotes its content.
    #[test]
    fn bundle_entry_schema_error_does_not_quote_content() {
        let identity = Identity::new();
        let mut builder = BundleBuilder::new(&identity.header(1)).unwrap();
        // Seal a JSON value that is not an entry, at index 0, by hand.
        let json = serde_json::to_vec(&serde_json::json!("zephyr secret")).unwrap();
        let aad = entry_aad(&builder.header_digest, 0);
        let (blob, _) =
            compress_and_encrypt_bytes(BUNDLE_CIPHER, &builder.data_key, &json, &aad).unwrap();
        builder.buf.extend_from_slice(&(blob.len() as u32).to_be_bytes());
        builder.buf.extend_from_slice(&blob);
        builder.written = 1;
        let bytes = builder.finish(identity.sign()).unwrap();
        let err = open(&identity, &bytes).unwrap_err();
        assert_eq!(err.code(), "bad-entry");
        let message = err.to_string();
        assert!(!message.contains("zephyr"), "{message}");
    }

    #[test]
    fn bundle_refuses_non_chat_entries() {
        let mut ask = entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true);
        ask.origin = ChatOrigin::AgentAsk {
            in_agent_shell: true,
            incognito: true,
            ahr_session_id: None,
            ahr_path: Some("/tmp/x.ahr".to_string()),
        };
        let identity = Identity::new();
        let mut builder = BundleBuilder::new(&identity.header(1)).unwrap();
        assert_eq!(builder.push(&ask).unwrap_err().code(), "bad-entry");

        // An `agent_ask` entry without a provider conversation id is refused
        // too, with or without a recording path (import step 6, HSS6).
        for ahr_path in [None, Some("/tmp/x.ahr".to_string())] {
            let mut ask = entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true);
            ask.provider_conversation_id = None;
            ask.origin = ChatOrigin::AgentAsk {
                in_agent_shell: false,
                incognito: false,
                ahr_session_id: Some("ses-1".to_string()),
                ahr_path,
            };
            let mut builder = BundleBuilder::new(&identity.header(1)).unwrap();
            let err = builder.push(&ask).unwrap_err();
            assert_eq!(err.code(), "bad-entry");
            assert!(
                err.to_string().contains("provider conversation id"),
                "{err}"
            );
        }
    }

    /// HSS6 (`specs/Encrypted-Chat-History-Database.md` § "Moving history
    /// between devices", import step 6): a chat Agent Harbor's browser
    /// automation created (origin `agent_ask`, a provider conversation id,
    /// `ahrSessionId` and no `ahrPath`) travels in a bundle, verifies, and is
    /// imported by the same rules as a human chat; a second import of the
    /// same bundle leaves it `unchanged`. Export still selects human chats
    /// only (`export_selects_human_chat_sessions_and_round_trips`).
    #[tokio::test]
    async fn bundle_carries_browser_automation_chats() {
        let identity = Identity::new();
        let mut ask = entry("conv-ask", "2026-10-02T00:00:00.000Z", "quokka", false);
        ask.origin = ChatOrigin::AgentAsk {
            in_agent_shell: true,
            incognito: false,
            ahr_session_id: Some("ses-1".to_string()),
            ahr_path: None,
        };
        let human = entry("conv-human", "2026-10-02T00:00:00.000Z", "wombat", true);
        let bytes = build(&identity, &[ask.clone(), human.clone()]);
        assert_eq!(open(&identity, &bytes).unwrap(), vec![ask.clone(), human]);

        let target = store(13).await;
        let verified = ParsedBundle::parse(&bytes)
            .unwrap()
            .verify(&identity.trust(), identity.unwrap())
            .unwrap();
        let first = target.import_bundle(&verified, false).await.unwrap();
        assert_eq!((first.inserted, first.updated), (2, 0), "{first:?}");
        let stored = target.bundle_entry(&ask.session_id).await.unwrap().expect("stored");
        assert_eq!(stored.origin, ask.origin, "the origin is kept");
        let again = target.import_bundle(&verified, false).await.unwrap();
        assert_eq!(
            (again.inserted, again.updated, again.unchanged),
            (0, 0, 2),
            "{again:?}"
        );
    }

    /// The report's JSON is the form `ah chat-history import --json` prints
    /// without its `file`, which the hub's ingestion route answers.
    #[test]
    fn import_report_json_has_the_commands_fields() {
        let identity = Identity::new();
        let mut report = ImportReport {
            dry_run: true,
            ..ImportReport::default()
        };
        report.record("a".to_string(), ImportAction::Inserted);
        report.record("b".to_string(), ImportAction::Updated);
        report.record(
            "c".to_string(),
            ImportAction::Skipped(SkipReason::KeptCaptured),
        );
        let json = report.to_json(&identity.header(3));
        assert_eq!(
            json,
            serde_json::json!({
                "dryRun": true,
                "sourceDevice": "device-a-0001",
                "recipientDevice": "device-b",
                "createdAt": "2026-09-21T14:13:20.000Z",
                "sessionCount": 3,
                "inserted": 1,
                "updated": 1,
                "skipped": {
                    "total": 1,
                    "unchanged": 0,
                    "older": 0,
                    "keptCaptured": 1,
                    "accountConflict": 0,
                },
                "sessions": [
                    {"sessionId": "a", "action": "inserted"},
                    {"sessionId": "b", "action": "updated"},
                    {"sessionId": "c", "action": "skipped", "reason": "kept-captured"},
                ],
            })
        );
    }

    #[tokio::test]
    async fn import_decisions_follow_the_precedence_rules() {
        let identity = Identity::new();
        let local = store(9).await;
        let seed = |e: BundleEntry| {
            let local = &local;
            async move { local.upsert_session(&e.into_upsert_request()).await.unwrap() }
        };
        seed(entry(
            "keep-captured",
            "2026-10-02T00:00:00.000Z",
            "local captured",
            true,
        ))
        .await;
        seed(entry(
            "newer",
            "2026-10-02T00:00:00.000Z",
            "local old",
            true,
        ))
        .await;
        seed(entry(
            "older",
            "2026-10-09T00:00:00.000Z",
            "local new",
            true,
        ))
        .await;
        seed(entry(
            "scraped",
            "2026-10-05T00:00:00.000Z",
            "local scraped",
            false,
        ))
        .await;
        seed(entry("tie", "2026-10-05T00:00:00.000Z", "local tie", true)).await;

        let unchanged = entry("same", "2026-10-04T00:00:00.000Z", "same", true);
        seed(unchanged.clone()).await;
        let incoming = vec![
            entry(
                "keep-captured",
                "2026-10-08T00:00:00.000Z",
                "remote scraped",
                false,
            ),
            entry("newer", "2026-10-03T00:00:00.000Z", "remote new", true),
            entry("older", "2026-10-04T00:00:00.000Z", "remote old", true),
            entry(
                "scraped",
                "2026-10-01T00:00:00.000Z",
                "remote captured",
                true,
            ),
            entry("tie", "2026-10-05T00:00:00.000Z", "remote tie", true),
            unchanged,
            entry("fresh", "2026-10-04T00:00:00.000Z", "remote fresh", true),
        ];
        let bytes = build(&identity, &incoming);
        let parsed = ParsedBundle::parse(&bytes).unwrap();
        let verified = parsed.verify(&identity.trust(), identity.unwrap()).unwrap();

        let dry = local.import_bundle(&verified, true).await.unwrap();
        let actions: Vec<_> = dry.sessions.iter().map(|s| s.action).collect();
        use ImportAction::*;
        assert_eq!(
            actions,
            vec![
                Skipped(SkipReason::KeptCaptured),
                Updated,
                Skipped(SkipReason::Older),
                Updated,
                Skipped(SkipReason::Older),
                Skipped(SkipReason::Unchanged),
                Inserted,
            ]
        );
        assert_eq!(
            (
                dry.inserted,
                dry.updated,
                dry.unchanged,
                dry.older,
                dry.kept_captured
            ),
            (1, 2, 1, 2, 1)
        );

        let real = local.import_bundle(&verified, false).await.unwrap();
        assert_eq!(real.sessions, dry.sessions);
        let body = |id: &str| {
            let local = &local;
            let id = format!("chatgpt:alice.example@example.test:{id}");
            async move {
                local.get_session(&id).await.unwrap().unwrap().payload.turns[0].content.clone()
            }
        };
        assert_eq!(body("keep-captured").await, "local captured");
        assert_eq!(body("newer").await, "remote new");
        assert_eq!(body("older").await, "local new");
        assert_eq!(body("scraped").await, "remote captured");
        assert_eq!(body("tie").await, "local tie");
        assert_eq!(body("fresh").await, "remote fresh");

        // A second import changes nothing.
        let again = local.import_bundle(&verified, false).await.unwrap();
        assert_eq!((again.inserted, again.updated), (0, 0));
    }

    /// `entry` of the account `key` with the label `email`, which the backfill
    /// also records in the payload.
    fn entry_of(key: &str, email: &str, e: BundleEntry) -> BundleEntry {
        let mut e = e;
        e.payload.extra_metadata.insert("account_email".to_string(), email.to_string());
        e.account_key = Some(key.to_string());
        e.account_email = Some(email.to_string());
        e
    }

    /// Every stored row's routing columns and sealed bytes, in id order: the
    /// state a skipped entry must leave exactly as it was.
    async fn rows(store: &EncryptedChatHistoryStore) -> Vec<Vec<Option<Vec<u8>>>> {
        let rows = sqlx::query(
            "SELECT session_id, profile_name, provider_conversation_id, account_email, \
             updated_at, last_synced_at, content_hash, encrypted_summary_blob, \
             encrypted_payload_blob, encrypted_source_blob, account_key FROM chat_sessions \
             ORDER BY session_id",
        )
        .fetch_all(&store.pool)
        .await
        .unwrap();
        rows.iter()
            .map(|r| {
                (0..11)
                    .map(|i| {
                        r.try_get::<Option<Vec<u8>>, _>(i)
                            .or_else(|_| {
                                r.try_get::<Option<String>, _>(i).map(|s| s.map(String::into_bytes))
                            })
                            .unwrap()
                    })
                    .collect()
            })
            .collect()
    }

    /// Spec `Chat-History-Sync-State.md` §6.4 (HBR8): an entry the account
    /// rule matches to no row, while a row of another account holds its
    /// session id, is skipped as `account-conflict` by the dry run and the
    /// real import alike; the import completes, writes the other entries, and
    /// leaves the other account's rows byte-identical. Another account's
    /// session of the same conversation id under another session id is no
    /// conflict: two accounts' sessions of one id are two conversations.
    #[tokio::test]
    async fn import_skips_entries_another_accounts_session_holds() {
        const BEA: (&str, &str) = (
            "id:user-Ex4mpleAcc0untId0000000b",
            "bea.example@example.test",
        );
        const CAL: (&str, &str) = (
            "id:user-Ex4mpleAcc0untId0000000c",
            "cal.example@example.test",
        );
        let identity = Identity::new();
        let local = store(11).await;
        let seed = |e: BundleEntry| {
            let local = &local;
            async move { local.upsert_session(&e.into_upsert_request()).await.unwrap() }
        };
        // Same session id, another account.
        seed(entry_of(
            BEA.0,
            BEA.1,
            entry("same-id", "2026-10-02T00:00:00.000Z", "bea same-id", true),
        ))
        .await;
        // The same conversation id under another session id.
        seed(entry_of(
            BEA.0,
            BEA.1,
            entry(
                "same-conversation",
                "2026-10-02T00:00:00.000Z",
                "bea same",
                true,
            ),
        ))
        .await;
        let before = rows(&local).await;
        assert_eq!(before.len(), 2);

        let mut same_conversation = entry_of(
            CAL.0,
            CAL.1,
            entry(
                "same-conversation",
                "2026-10-09T00:00:00.000Z",
                "cal same",
                true,
            ),
        );
        same_conversation.session_id = format!("chatgpt:{}:same-conversation", CAL.0);
        let incoming = vec![
            entry_of(
                CAL.0,
                CAL.1,
                entry("same-id", "2026-10-09T00:00:00.000Z", "cal same-id", true),
            ),
            same_conversation,
            entry_of(
                CAL.0,
                CAL.1,
                entry("fresh", "2026-10-09T00:00:00.000Z", "cal fresh", true),
            ),
        ];
        let bytes = build(&identity, &incoming);
        let parsed = ParsedBundle::parse(&bytes).unwrap();
        let verified = parsed.verify(&identity.trust(), identity.unwrap()).unwrap();

        use ImportAction::*;
        let dry = local.import_bundle(&verified, true).await.unwrap();
        assert_eq!(
            dry.sessions.iter().map(|s| s.action).collect::<Vec<_>>(),
            vec![Skipped(SkipReason::AccountConflict), Inserted, Inserted]
        );
        assert_eq!((dry.inserted, dry.account_conflict), (2, 1));
        assert_eq!(rows(&local).await, before, "a dry run writes nothing");

        let real = local.import_bundle(&verified, false).await.unwrap();
        assert_eq!(real.sessions, dry.sessions);
        assert_eq!((real.inserted, real.account_conflict), (2, 1));
        let after = rows(&local).await;
        let kept: Vec<_> = after
            .iter()
            .filter(|r| r[10].as_deref() == Some(BEA.0.as_bytes()))
            .cloned()
            .collect();
        assert_eq!(kept, before, "the other account's rows are unchanged");
        assert_eq!(after.len(), 4);
        let fresh = local
            .get_session("chatgpt:alice.example@example.test:fresh")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fresh.payload.turns[0].content, "cal fresh");
        assert_eq!(fresh.account_key.as_deref(), Some(CAL.0));
        assert_eq!(fresh.account_email(), Some(CAL.1));

        // The same decisions again; nothing more is written.
        let again = local.import_bundle(&verified, false).await.unwrap();
        assert_eq!(
            (again.inserted, again.updated, again.account_conflict),
            (0, 0, 1)
        );
        assert_eq!(rows(&local).await, after);
    }

    /// Spec §6.4: the import first resolves an alias, so an entry carrying a
    /// merged-away session id updates the row it was merged into, even when
    /// an older binary has since written another, unmerged copy of the
    /// conversation that the provider + conversation match alone would pick
    /// (it is captured too and has the smaller id).
    #[tokio::test]
    async fn import_follows_the_alias_over_an_unmerged_duplicate() {
        let identity = Identity::new();
        let local = store(12).await;
        let pool = local.pool.clone();
        // Two profile-keyed copies: the captured one wins the merge.
        let mut winner = entry("c1", "2026-10-03T00:00:00.000Z", "winner", true);
        winner.session_id = "chatgpt:p-win:c1".to_string();
        winner.profile_name = "p-win".to_string();
        local.upsert_session(&winner.into_upsert_request()).await.unwrap();
        {
            let mut e = entry("placeholder", "2026-10-02T00:00:00.000Z", "loser", false);
            e.session_id = "chatgpt:p-old:c1".to_string();
            e.profile_name = "p-old".to_string();
            e.provider_conversation_id = Some("tmp-old".to_string());
            local.upsert_session(&e.into_upsert_request()).await.unwrap();
            sqlx::query(
                "UPDATE chat_sessions SET provider_conversation_id = 'c1' WHERE session_id = ?",
            )
            .bind("chatgpt:p-old:c1")
            .execute(&pool)
            .await
            .unwrap();
        }
        drop(local);
        let local = EncryptedChatHistoryStore::open_with_master_key(
            pool.clone(),
            SymmetricKey::from_bytes([12; 32]),
        )
        .await
        .unwrap();
        let alias: String = sqlx::query(
            "SELECT session_id FROM chat_session_aliases WHERE old_session_id = 'chatgpt:p-old:c1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get("session_id")
        .unwrap();
        assert_eq!(alias, "chatgpt:p-win:c1", "the merge left the alias");
        // An older binary then stores a third copy under another profile.
        {
            let mut e = entry(
                "placeholder",
                "2026-10-02T00:00:00.000Z",
                "older binary",
                true,
            );
            e.session_id = "chatgpt:a-dup:c1".to_string();
            e.profile_name = "a-dup".to_string();
            e.provider_conversation_id = Some("tmp-dup".to_string());
            local.upsert_session(&e.into_upsert_request()).await.unwrap();
            sqlx::query(
                "UPDATE chat_sessions SET provider_conversation_id = 'c1' WHERE session_id = ?",
            )
            .bind("chatgpt:a-dup:c1")
            .execute(&pool)
            .await
            .unwrap();
        }

        let mut incoming = entry("c1", "2026-10-09T00:00:00.000Z", "from the bundle", true);
        incoming.session_id = "chatgpt:p-old:c1".to_string();
        incoming.profile_name = "p-old".to_string();
        let bytes = build(&identity, &[incoming]);
        let parsed = ParsedBundle::parse(&bytes).unwrap();
        let verified = parsed.verify(&identity.trust(), identity.unwrap()).unwrap();
        let dry = local.import_bundle(&verified, true).await.unwrap();
        assert_eq!(dry.sessions[0].action, ImportAction::Updated);
        let real = local.import_bundle(&verified, false).await.unwrap();
        assert_eq!(real.sessions, dry.sessions);
        let body = |id: &'static str| {
            let local = &local;
            async move { local.get_session(id).await.unwrap().unwrap().payload.turns[0].content.clone() }
        };
        assert_eq!(body("chatgpt:p-win:c1").await, "from the bundle");
        assert_eq!(body("chatgpt:a-dup:c1").await, "older binary");
        let count: i64 = sqlx::query("SELECT COUNT(*) AS n FROM chat_sessions")
            .fetch_one(&pool)
            .await
            .unwrap()
            .try_get("n")
            .unwrap();
        assert_eq!(count, 2, "no row is created for the merged-away id");
    }

    #[tokio::test]
    async fn export_selects_human_chat_sessions_and_round_trips() {
        let identity = Identity::new();
        let source = store(7).await;
        for e in [
            entry("conv-1", "2026-10-02T00:00:00.000Z", "one", true),
            entry("conv-2", "2026-10-06T00:00:00.000Z", "two", false),
        ] {
            source.upsert_session(&e.into_upsert_request()).await.unwrap();
        }
        let mut ask = entry("conv-3", "2026-10-06T00:00:00.000Z", "three", false);
        ask.session_id = "ask:3".to_string();
        ask.origin = ChatOrigin::AgentAsk {
            in_agent_shell: true,
            incognito: false,
            ahr_session_id: None,
            ahr_path: None,
        };
        source.upsert_session(&ask.into_upsert_request()).await.unwrap();

        let all = BundleExportFilter::default();
        let exported =
            source.export_bundle(&all, identity.header(0), identity.sign()).await.unwrap();
        assert_eq!((exported.session_count, exported.with_source_count), (2, 1));

        let since = BundleExportFilter {
            since: parse_chat_timestamp("2026-10-05T00:00:00Z"),
            ..BundleExportFilter::default()
        };
        assert_eq!(source.bundle_session_ids(&since).await.unwrap().len(), 1);
        let other_profile = BundleExportFilter {
            profile: Some("nobody@example.test".to_string()),
            ..BundleExportFilter::default()
        };
        assert_eq!(
            source
                .export_bundle(&other_profile, identity.header(0), identity.sign())
                .await
                .unwrap_err()
                .code(),
            "no-sessions"
        );

        let target = store(11).await;
        let verified = ParsedBundle::parse(&exported.bytes)
            .unwrap()
            .verify(&identity.trust(), identity.unwrap())
            .unwrap();
        let report = target.import_bundle(&verified, false).await.unwrap();
        assert_eq!(report.inserted, 2);
        for id in source.bundle_session_ids(&all).await.unwrap() {
            assert_eq!(
                target.bundle_entry(&id).await.unwrap(),
                source.bundle_entry(&id).await.unwrap()
            );
        }
    }
}
