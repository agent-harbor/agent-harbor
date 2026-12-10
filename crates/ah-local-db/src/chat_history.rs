// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persistent encrypted and `zstd`-compressed chat history database, search
//! over its decrypted payloads, and email-client-style background LLM chat
//! backfill state machine.
//!
//! See [`specs/Encrypted-Chat-History-Database.md`](../../../specs/Encrypted-Chat-History-Database.md)
//! for the full architectural specification:
//!
//! 1. **Key Hierarchy & OS Keychain Integration:**
//!    - A 256-bit [`ChatHistoryMasterKey`] (`M_chat`) is provisioned in the OS
//!      Keychain (`service = "agent-harbor.chat-history"`, `account = "master-key-v1"`)
//!      via [`keyring_core`] (or derived from the unlocked [`ah_vault::Vault`]
//!      User Master Key) and held in memory inside [`SymmetricKey`] (`Zeroize` +
//!      `ZeroizeOnDrop`).
//!    - Domain-separated subkeys are derived via HKDF-SHA-256 salted with
//!      the per-database 32-byte salt (`db_salt`):
//!      - `K_aead` (`"AH/chat-history/payload-aead/v1"`), from which each
//!        conversation derives its own `K_conv` (`"AH/chat-history/conv-dek/v1"`,
//!        salted with `session_id`);
//!      - `K_idx` (`"AH/chat-history/blind-index/v1"`), which keys no index
//!        (SDS30): it mints the history adapters' conversation ids and keys
//!        the model facet cache's store identity;
//!      - `K_ahr` (`"AH/chat-history/ahr-archive/v1"`), the root of the
//!        per-session `.ahr` archive keys.
//!
//! 2. **Compression-before-Encryption Envelope (`AHZ1` + Key-Committing AEAD):**
//!    - Every conversation summary and turn transcript is first
//!      compressed with `zstd` (framed with `b"AHZ1"` + 32-bit little-endian
//!      uncompressed byte length) and then encrypted using
//!      [`ah_vault_crypto::aead::seal`] (`AES-256-GCM` or `XChaCha20-Poly1305`)
//!      with canonical session metadata bound into the AEAD Additional
//!      Authenticated Data (AAD).
//!
//! 3. **Search over Encrypted Data:**
//!    - File-backed history is searched by SQLite FTS5 inside the
//!      page-encrypted `history.sqlite` (`crate::history::Fts5HistoryStore`).
//!      This store keeps no index (SDS30, SDS-AREQ13): it serves in-memory
//!      databases only, so a search takes the newest sessions as candidates
//!      (at most [`crate::history::MAX_SEARCH_CANDIDATES`]), decrypts and
//!      decompresses them in memory, verifies exact token/phrase matches,
//!      scores them with BM25 (including a $3\times$ title boost), and
//!      summarizes them with contextual snippets.
//!
//! 4. **Strict `ChatOrigin` Discrimination (`Human` vs. `AgentAsk`):**
//!    - Distinguishes human-initiated chats (`SlintUi`, `Tui`, `Webui`, `Cli`,
//!      `Backfill`) from agent-initiated `ah ask` sub-queries inside
//!      `IN_AGENT_SHELL` (`ChatOrigin::AgentAsk`).
//!    - Preserves `ChatOrigin::AgentAsk` monotonically if background backfill
//!      later encounters a non-incognito `ah ask` thread in a provider sidebar.

use std::collections::BTreeMap;

use ah_vault_crypto::CryptoError;
use ah_vault_crypto::aead::{AeadAlg, open, seal};
use ah_vault_crypto::hkdf_util::hkdf_sha256;
pub use ah_vault_crypto::key::{KEY_LEN, SymmetricKey};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};

pub(crate) mod structured;
pub use structured::{
    ChatHistoryFacetValue, ChatHistoryFacets, ChatHistoryFilter, ChatHistoryHasFeature,
    ChatHistoryScopedFacetValue, ChatModelFacetCache, ChatOriginKind, ChatSessionRowDecryptor,
    ChatStructuredSearchHit, EncryptedSessionRow,
};

use crate::chat_history_keys::{
    ChatHistoryKeySource, ChatHistoryKeyStorage, ChatHistoryMasterKeyLoader,
};

/// OS Keychain service identifier for the local chat history master key.
pub const CHAT_HISTORY_KEYCHAIN_SERVICE: &str = "agent-harbor.chat-history";

/// OS Keychain account identifier for the local chat history master key.
pub const CHAT_HISTORY_KEYCHAIN_ACCOUNT: &str = "master-key-v1";

/// Inner magic prefix prepended to `zstd`-compressed payloads before AEAD sealing.
pub const INNER_ZSTD_MAGIC: &[u8; 4] = b"AHZ1";

/// Default `zstd` compression level (level 3 balances speed and ~4-6x text compression).
pub const DEFAULT_ZSTD_COMPRESSION_LEVEL: i32 = 3;

/// Hard upper bound (64 MiB) on uncompressed conversation payload size to defend
/// against decompression bombs if a corrupted frame is ever encountered.
pub const MAX_UNCOMPRESSED_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// The number of distinct words per conversation the retired blind index
/// held (SDS30). Search is no longer bounded by it; it stays as the boundary
/// the regression tests of SDS-AREQ13 search past.
pub const MAX_WORDS_PER_SESSION: usize = 4_096;

/// HKDF `info` label for deriving the master key from an unlocked Vault UMK.
pub const INFO_MASTER_FROM_UMK: &[u8] = b"AH/chat-history/master-from-umk/v1";

/// HKDF `info` label for deriving the payload AEAD root subkey (`K_aead`).
pub const INFO_PAYLOAD_AEAD: &[u8] = b"AH/chat-history/payload-aead/v1";

/// HKDF `info` label for deriving a per-conversation DEK (`K_conv`) from `K_aead`.
pub const INFO_CONVERSATION_DEK: &[u8] = b"AH/chat-history/conv-dek/v1";

/// HKDF `info` label for deriving `K_idx`, the key that mints the history
/// adapters' conversation ids ([`ChatHistoryKeyHierarchy::blind_index_key`]).
/// It keys no index (SDS30); the label keeps its historical name so the ids
/// it mints stay stable.
pub const INFO_BLIND_INDEX: &[u8] = b"AH/chat-history/blind-index/v1";

/// HKDF `info` label for deriving the `.ahr` archive encryption root subkey (`K_ahr`).
pub const INFO_AHR_ARCHIVE: &[u8] = b"AH/chat-history/ahr-archive/v1";

/// HKDF `info` label for deriving a per-session `.ahr` DEK from `K_ahr`.
pub const INFO_AHR_DEK: &[u8] = b"AH/chat-history/ahr-dek/v1";

/// Magic header for AEAD-encrypted `.ahr` archives (`b"AHRE"`).
pub const AHRE_MAGIC: &[u8; 4] = b"AHRE";

/// Magic header for legacy unencrypted Brotli-compressed `.ahr` block streams (`b"AHRC"` = `0x43524841`).
pub const AHRC_MAGIC: &[u8; 4] = b"AHRC";

/// Errors produced by the encrypted chat history subsystem.
#[derive(Debug, thiserror::Error)]
pub enum ChatHistoryError {
    #[error("Database error: {0}")]
    /// Built through `From`, which reports a pool acquire timeout
    /// (`crate::note_sqlx_error`).
    Database(sqlx::Error),

    #[error("Cryptographic error: {0}")]
    Crypto(#[from] CryptoError),

    /// No chat history master key could be loaded or stored. The history is
    /// unavailable until the reason is resolved; there is no fallback key
    /// (`specs/Encrypted-Chat-History-Database.md` § "Key storage").
    #[error("History unavailable: {0}")]
    KeyUnavailable(String),

    /// The database holding the history could not be opened.
    #[error("History database unavailable: {0}")]
    DatabaseOpen(String),

    #[error("Zstd compression/decompression error: {0}")]
    Compression(String),

    #[error("Invalid compressed payload framing: {0}")]
    InvalidFraming(String),

    #[error("Serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("Invalid argument: {0}")]
    InvalidArgument(String),

    /// The store cannot serve the tenant or member it was asked to
    /// ([`EncryptedChatHistoryStore::for_scope`]): a SQLite database holds
    /// tenant zero's one member only (FSA12,
    /// `specs/Encrypted-Chat-History-Database.md` "Sync state").
    #[error("History scope refused: {0}")]
    ScopeRefused(String),
}

impl From<sqlx::Error> for ChatHistoryError {
    fn from(error: sqlx::Error) -> Self {
        crate::note_sqlx_error(&error);
        ChatHistoryError::Database(error)
    }
}

/// Result alias for encrypted chat history operations.
pub type ChatHistoryResult<T> = std::result::Result<T, ChatHistoryError>;

// ===========================================================================
// 1. Key Hierarchy & Keychain Integration
// ===========================================================================

/// Choice of key-committing AEAD cipher for sealing compressed chat blobs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChatAeadCipher {
    /// AES-256-GCM with 96-bit random nonce and 32-byte HKDF key commitment.
    #[default]
    Aes256Gcm,
    /// XChaCha20-Poly1305 with 192-bit random nonce and 32-byte HKDF key commitment.
    XChaCha20Poly1305,
}

impl ChatAeadCipher {
    /// Convert to the underlying [`ah_vault_crypto::aead::AeadAlg`].
    pub const fn to_vault_alg(self) -> AeadAlg {
        match self {
            Self::Aes256Gcm => AeadAlg::Aes256Gcm,
            Self::XChaCha20Poly1305 => AeadAlg::XChaCha20Poly1305,
        }
    }

    /// Canonical wire string stored in `chat_sessions.aead_alg`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aes256Gcm => "aes-256-gcm",
            Self::XChaCha20Poly1305 => "xchacha20-poly1305",
        }
    }

    /// Parse from the canonical wire string.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "aes-256-gcm" => Some(Self::Aes256Gcm),
            "xchacha20-poly1305" => Some(Self::XChaCha20Poly1305),
            _ => None,
        }
    }
}

/// Domain-separated key hierarchy for the encrypted chat history store.
///
/// All secret key material is stored inside [`SymmetricKey`], which derives
/// `Zeroize` and `ZeroizeOnDrop` so keys are wiped when dropped.
#[derive(Clone)]
pub struct ChatHistoryKeyHierarchy {
    master_key: SymmetricKey,
    db_salt: [u8; KEY_LEN],
    payload_aead_key: SymmetricKey,
    blind_index_key: SymmetricKey,
    ahr_archive_key: SymmetricKey,
}

impl core::fmt::Debug for ChatHistoryKeyHierarchy {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ChatHistoryKeyHierarchy")
            .field("db_salt_prefix", &&self.db_salt[..4])
            .finish_non_exhaustive()
    }
}

impl ChatHistoryKeyHierarchy {
    /// Derive all domain-separated subkeys (`K_aead`, `K_idx`, `K_ahr`) from a
    /// 256-bit `master_key` and the database's 32-byte `db_salt`.
    pub fn from_master_key(master_key: SymmetricKey, db_salt: [u8; KEY_LEN]) -> Self {
        let payload_aead_bytes =
            hkdf_sha256::<KEY_LEN>(&db_salt, master_key.as_bytes(), INFO_PAYLOAD_AEAD)
                .expect("32-byte HKDF with non-empty info label cannot fail");
        let blind_index_bytes =
            hkdf_sha256::<KEY_LEN>(&db_salt, master_key.as_bytes(), INFO_BLIND_INDEX)
                .expect("32-byte HKDF with non-empty info label cannot fail");
        let ahr_archive_bytes =
            hkdf_sha256::<KEY_LEN>(&db_salt, master_key.as_bytes(), INFO_AHR_ARCHIVE)
                .expect("32-byte HKDF with non-empty info label cannot fail");

        Self {
            master_key,
            db_salt,
            payload_aead_key: SymmetricKey::from_bytes(payload_aead_bytes),
            blind_index_key: SymmetricKey::from_bytes(blind_index_bytes),
            ahr_archive_key: SymmetricKey::from_bytes(ahr_archive_bytes),
        }
    }

    /// Deterministically derive a [`ChatHistoryKeyHierarchy`] from an unlocked
    /// [`ah_vault::Vault`] User Master Key (`umk`) and `vault_salt`.
    pub fn derive_from_vault_umk(
        umk: &SymmetricKey,
        vault_salt: &[u8; KEY_LEN],
        db_salt: [u8; KEY_LEN],
    ) -> Self {
        let master_bytes = hkdf_sha256::<KEY_LEN>(vault_salt, umk.as_bytes(), INFO_MASTER_FROM_UMK)
            .expect("32-byte HKDF with non-empty info label cannot fail");
        Self::from_master_key(SymmetricKey::from_bytes(master_bytes), db_salt)
    }

    /// Derive the per-conversation Data Encryption Key (`K_conv`) for `session_id`.
    pub fn conversation_dek(&self, session_id: &str) -> SymmetricKey {
        let dek_bytes = hkdf_sha256::<KEY_LEN>(
            session_id.as_bytes(),
            self.payload_aead_key.as_bytes(),
            INFO_CONVERSATION_DEK,
        )
        .expect("32-byte HKDF with non-empty info label cannot fail");
        SymmetricKey::from_bytes(dek_bytes)
    }

    /// Derive the per-session `.ahr` archive Data Encryption Key for `session_id`.
    pub fn ahr_session_dek(&self, session_id: &str) -> SymmetricKey {
        let dek_bytes = hkdf_sha256::<KEY_LEN>(
            session_id.as_bytes(),
            self.ahr_archive_key.as_bytes(),
            INFO_AHR_DEK,
        )
        .expect("32-byte HKDF with non-empty info label cannot fail");
        SymmetricKey::from_bytes(dek_bytes)
    }

    /// Borrow the `.ahr` archive root subkey (`K_ahr`).
    pub fn ahr_archive_key(&self) -> &SymmetricKey {
        &self.ahr_archive_key
    }

    /// Borrow `K_idx`, the HMAC key that mints the history adapters'
    /// conversation ids (`crate::history::adapter_store`, and
    /// `Fts5HistoryStore::adopt_adapter_id_key` for migrated stores), so a
    /// conversation keeps its id across stores; it also keys the store
    /// identity of the model facet cache (`EncryptedChatHistoryStore::facets`).
    /// It keys no index (SDS30): the
    /// blind index it was named for is gone.
    pub fn blind_index_key(&self) -> &SymmetricKey {
        &self.blind_index_key
    }

    /// Borrow the payload root subkey (`K_aead`).
    pub fn payload_aead_key(&self) -> &SymmetricKey {
        &self.payload_aead_key
    }

    /// Borrow the master key (`M_chat`).
    pub fn master_key(&self) -> &SymmetricKey {
        &self.master_key
    }

    /// Return the 32-byte per-database salt.
    pub const fn db_salt(&self) -> &[u8; KEY_LEN] {
        &self.db_salt
    }
}

/// Load the 256-bit chat history master key for the OS-store entry
/// (`service`, `account`), provisioning a fresh random key when none exists.
///
/// The OS store is consulted first; on macOS and Windows the key is kept there
/// only, and a legacy key file is imported and then deleted. On Linux a `0600`
/// key file is used when `storage` is [`ChatHistoryKeyStorage::File`] or no
/// Secret Service exists. See [`ChatHistoryMasterKeyLoader`] for the full
/// policy; this is its production configuration.
///
/// # Errors
///
/// [`ChatHistoryError::KeyUnavailable`] with the reason. There is no fallback
/// key.
pub fn load_or_provision_keychain_master_key(
    service: &str,
    account: &str,
    storage: ChatHistoryKeyStorage,
) -> ChatHistoryResult<SymmetricKey> {
    ChatHistoryMasterKeyLoader::new(storage)
        .with_entry(service, account)
        .load_or_provision()
}

// ===========================================================================
// 2. RFC 2104 Keyed HMAC-SHA-256 & Search Tokenizer
// ===========================================================================

/// Compute standard RFC 2104 `HMAC-SHA-256(key, message)`.
///
/// Implemented directly over `sha2::Sha256` with constant-size 64-byte block
/// pads (`ipad = 0x36`, `opad = 0x5c`) and verified against RFC 4231 test
/// vectors.
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK_LEN: usize = 64;
    let mut k_block = [0u8; BLOCK_LEN];
    if key.len() > BLOCK_LEN {
        let hashed_key = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed_key);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_LEN];
    let mut opad = [0x5cu8; BLOCK_LEN];
    for i in 0..BLOCK_LEN {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let outer_hash = outer.finalize();

    let mut out = [0u8; 32];
    out.copy_from_slice(&outer_hash);
    out
}

/// Common English stop-words [`tokenize_words`] drops: they carry no meaning a
/// search would rank by.
const STOP_WORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "has", "have", "in",
    "is", "it", "its", "of", "on", "or", "that", "the", "this", "to", "was", "were", "will",
    "with", "you", "your",
];

pub(crate) fn is_stop_word(word: &str) -> bool {
    STOP_WORDS.binary_search(&word).is_ok()
}

/// Word-level heuristic that keeps secret-like tokens (raw API keys, hex
/// hashes, base64 blobs) out of [`tokenize_words`]' output, which ranks and
/// verifies search hits. It runs on the lowercased
/// words that remain after [`tokenize_words`] has blanked every secret the
/// shared detectors ([`ah_domain_types::secret_patterns`]) recognize in the
/// text, and catches what is only recognizable as a single word.
pub(crate) fn looks_like_high_entropy_secret(word: &str) -> bool {
    if word.len() > 48 {
        return true;
    }
    // Long hex strings (hashes, hex-encoded keys).
    if word.len() >= 32 && word.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    // Prefixed token shapes. The tokenizer keeps `-` and `_`, so both the
    // hyphenated (`sk-…`, `xai-…`) and underscored (`sk_live_…`) families
    // arrive here whole. The hyphenated ones need a key-length body, so a
    // hyphenated word such as `sk-learn` stays searchable.
    const ALWAYS: &[&str] = &["sk_", "figd_", "ghp_", "gho_", "ghs_", "github_pat_"];
    if ALWAYS.iter().any(|prefix| word.starts_with(prefix)) {
        return true;
    }
    const WITH_BODY: &[(&str, usize)] = &[("sk-", 20), ("xai-", 20)];
    WITH_BODY
        .iter()
        .any(|(prefix, body)| word.starts_with(prefix) && word.len() >= prefix.len() + body)
}

/// Normalize text into lowercase alphanumeric/underscore word tokens of length
/// `>= 2`.
///
/// Secrets are removed first: every span the shared detectors recognize
/// (`sk-…`, `sk-ant-…`, `xai-…`, JWTs, PEM blocks) is blanked before the text
/// is split, so neither a secret nor any fragment of it (a JWT segment, a
/// line of a PEM body) becomes a word a search ranks or matches by.
pub fn tokenize_words(text: &str) -> Vec<String> {
    let text = ah_domain_types::secret_patterns::blank_secrets(text);
    let mut words = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            for lower in ch.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            let trimmed = current.trim_matches(|c| c == '_' || c == '-');
            if trimmed.chars().count() >= 2
                && !is_stop_word(trimmed)
                && !looks_like_high_entropy_secret(trimmed)
            {
                words.push(trimmed.to_string());
            }
            current.clear();
        }
    }

    if !current.is_empty() {
        let trimmed = current.trim_matches(|c| c == '_' || c == '-');
        if trimmed.chars().count() >= 2
            && !is_stop_word(trimmed)
            && !looks_like_high_entropy_secret(trimmed)
        {
            words.push(trimmed.to_string());
        }
    }

    words
}

/// Extract character 3-grams from a normalized word (for words with `>= 3` characters).
pub fn extract_word_trigrams(word: &str) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    if chars.len() < 3 {
        return Vec::new();
    }
    chars.windows(3).map(|w| w.iter().collect::<String>()).collect()
}

// ===========================================================================
// 3. Compression-before-Encryption Pipeline (`zstd` -> Key-Committing AEAD)
// ===========================================================================

/// Compress `plaintext` with `zstd` and seal the framed payload (`AHZ1` +
/// 4-byte uncompressed length + `zstd` frame) using key-committing AEAD
/// (`AES-256-GCM` or `XChaCha20-Poly1305`).
///
/// Returns `(sealed_ciphertext_blob, compressed_inner_bytes_len)`.
pub fn compress_and_encrypt_bytes(
    cipher: ChatAeadCipher,
    dek: &SymmetricKey,
    plaintext: &[u8],
    aad: &[u8],
) -> ChatHistoryResult<(Vec<u8>, usize)> {
    let (inner, compressed_len) = compress_framed(plaintext)?;
    let sealed = seal(cipher.to_vault_alg(), dek, &inner, aad)?;
    Ok((sealed, compressed_len))
}

/// Compress `plaintext` with `zstd` into the inner frame every sealed blob
/// carries (`AHZ1` + 4-byte little-endian uncompressed length + `zstd`
/// frame), without sealing it.
///
/// Returns `(framed_bytes, compressed_inner_bytes_len)`. The SDS3
/// chat-session store keeps this frame as it is inside the page-encrypted
/// `history.sqlite`, so its reported sizes equal the SDS8 store's.
pub(crate) fn compress_framed(plaintext: &[u8]) -> ChatHistoryResult<(Vec<u8>, usize)> {
    if plaintext.len() > MAX_UNCOMPRESSED_PAYLOAD_BYTES {
        return Err(ChatHistoryError::InvalidFraming(format!(
            "plaintext length {} exceeds maximum allowed {} bytes",
            plaintext.len(),
            MAX_UNCOMPRESSED_PAYLOAD_BYTES
        )));
    }

    let zstd_frame = zstd::bulk::compress(plaintext, DEFAULT_ZSTD_COMPRESSION_LEVEL)
        .map_err(|e| ChatHistoryError::Compression(format!("zstd compress failed: {e}")))?;

    let compressed_len = zstd_frame.len();
    let mut inner = Vec::with_capacity(8 + compressed_len);
    inner.extend_from_slice(INNER_ZSTD_MAGIC);
    inner.extend_from_slice(&(plaintext.len() as u32).to_le_bytes());
    inner.extend_from_slice(&zstd_frame);
    Ok((inner, compressed_len))
}

/// Authenticate and decrypt `sealed_blob` under `dek` and `aad`, verify the
/// inner `AHZ1` header and uncompressed size guard, and decompress with `zstd`.
pub fn decrypt_and_decompress_bytes(
    dek: &SymmetricKey,
    sealed_blob: &[u8],
    aad: &[u8],
) -> ChatHistoryResult<Vec<u8>> {
    let inner = open(dek, sealed_blob, aad)?;
    decompress_framed(&inner)
}

/// The inverse of [`compress_framed`]: verify the `AHZ1` header and the
/// uncompressed-size guard, and decompress.
pub(crate) fn decompress_framed(inner: &[u8]) -> ChatHistoryResult<Vec<u8>> {
    if inner.len() < 8 {
        return Err(ChatHistoryError::InvalidFraming(
            "decrypted inner payload shorter than 8-byte AHZ1 header".to_string(),
        ));
    }
    if &inner[0..4] != INNER_ZSTD_MAGIC {
        return Err(ChatHistoryError::InvalidFraming(
            "decrypted inner payload missing AHZ1 magic header".to_string(),
        ));
    }

    let uncompressed_len = u32::from_le_bytes([inner[4], inner[5], inner[6], inner[7]]) as usize;
    if uncompressed_len > MAX_UNCOMPRESSED_PAYLOAD_BYTES {
        return Err(ChatHistoryError::InvalidFraming(format!(
            "declared uncompressed length {uncompressed_len} exceeds safety limit {MAX_UNCOMPRESSED_PAYLOAD_BYTES}"
        )));
    }

    let decompressed = zstd::bulk::decompress(&inner[8..], uncompressed_len)
        .map_err(|e| ChatHistoryError::Compression(format!("zstd decompress failed: {e}")))?;

    if decompressed.len() != uncompressed_len {
        return Err(ChatHistoryError::InvalidFraming(format!(
            "decompressed length {} did not match declared length {uncompressed_len}",
            decompressed.len()
        )));
    }

    Ok(decompressed)
}

/// Construct the canonical AEAD Additional Authenticated Data (AAD) binding a
/// sealed blob to its row identity and origin classification.
/// AAD for a sealed [`ChatSourceCapture`].
///
/// Binds the capture to its session and provider and to its role, so it can
/// never be swapped with a payload or with another session's capture. Unlike
/// [`build_session_aad`] it leaves out `origin_kind`: a later upsert may
/// change a row's origin (an `ah ask` consultation of the same provider
/// conversation) without re-sealing the capture it keeps.
pub fn source_capture_aad(session_id: &str, provider: &str) -> Vec<u8> {
    format!("AH/chat-history/source/v1|{session_id}|{provider}").into_bytes()
}

/// The AAD every summary and payload blob is sealed under (`v2`, spec
/// `Encrypted-Chat-History-Database.md` § 3.1): binds the blob to its role
/// (`summary` or `payload`) and to the row's plaintext `session_id`,
/// `origin_kind`, `session_kind`, `provider` and `schema_version` columns.
/// `session_kind` must be the value written to the row's column: a row
/// whose column is changed without the key then fails authentication
/// (§ 2.1), where `v1` let it move between the `kind` listings.
pub fn build_session_aad(
    blob_role: &str,
    session_id: &str,
    origin_kind: &str,
    session_kind: &str,
    provider: &str,
    schema_version: u32,
) -> Vec<u8> {
    format!(
        "AH/chat-history/{blob_role}/v2|{session_id}|{origin_kind}|{session_kind}|{provider}|{schema_version}"
    )
    .into_bytes()
}

/// The `v1` AAD, which leaves out `session_kind`. Only opens use it, for a
/// row sealed before `v2` ([`open_session_blob`]); the row's next write
/// re-seals it under [`build_session_aad`].
pub fn build_session_aad_v1(
    blob_role: &str,
    session_id: &str,
    origin_kind: &str,
    provider: &str,
    schema_version: u32,
) -> Vec<u8> {
    format!("AH/chat-history/{blob_role}/v1|{session_id}|{origin_kind}|{provider}|{schema_version}")
        .into_bytes()
}

/// The plaintext row columns a session blob's AAD binds, as the row holds
/// them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SessionAadColumns<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) origin_kind: &'a str,
    pub(crate) session_kind: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) schema_version: u32,
}

/// Open the `blob_role` blob of the row described by `columns`: under the
/// `v2` AAD, then, when that fails authentication, under the `v1` AAD of a
/// row sealed before `v2` (spec § 3.1). A `v2` blob never opens under `v1`
/// (the version is part of the AAD), so the fallback cannot accept a
/// flipped `session_kind` on a row sealed under `v2`.
pub(crate) fn open_session_blob(
    dek: &SymmetricKey,
    blob: &[u8],
    blob_role: &str,
    columns: &SessionAadColumns<'_>,
) -> ChatHistoryResult<Vec<u8>> {
    let v2 = build_session_aad(
        blob_role,
        columns.session_id,
        columns.origin_kind,
        columns.session_kind,
        columns.provider,
        columns.schema_version,
    );
    match decrypt_and_decompress_bytes(dek, blob, &v2) {
        Err(ChatHistoryError::Crypto(CryptoError::Decryption)) => {
            let v1 = build_session_aad_v1(
                blob_role,
                columns.session_id,
                columns.origin_kind,
                columns.provider,
                columns.schema_version,
            );
            decrypt_and_decompress_bytes(dek, blob, &v1)
        }
        other => other,
    }
}

/// Seal an already Brotli-compressed `.ahr` archive (`AHRC` block stream) in a
/// key-committing AEAD envelope (`AHRE` v1) under `ahr_dek` (`K_ahr` per-session DEK).
///
/// Wire format (`AHRE` v1):
/// - `0..4`: `b"AHRE"` magic
/// - `4`: version (`1u8`)
/// - `5`: cipher tag (`1` = AES-256-GCM, `2` = XChaCha20-Poly1305)
/// - `6..8`: reserved (`0u16`)
/// - `8..16`: original `.ahr` byte length (`u64` little-endian)
/// - `16..`: `ah_vault_crypto::aead::seal` ciphertext
pub fn encrypt_ahr_archive(
    cipher: ChatAeadCipher,
    ahr_dek: &SymmetricKey,
    session_id: &str,
    raw_ahr_bytes: &[u8],
) -> ChatHistoryResult<Vec<u8>> {
    let aad = format!("AH/chat-history/ahr-archive/v1|{session_id}|1").into_bytes();
    let sealed = seal(cipher.to_vault_alg(), ahr_dek, raw_ahr_bytes, &aad)?;
    let cipher_tag: u8 = match cipher {
        ChatAeadCipher::Aes256Gcm => 1,
        ChatAeadCipher::XChaCha20Poly1305 => 2,
    };
    let mut out = Vec::with_capacity(16 + sealed.len());
    out.extend_from_slice(AHRE_MAGIC);
    out.push(1u8);
    out.push(cipher_tag);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(raw_ahr_bytes.len() as u64).to_le_bytes());
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Authenticate and decrypt an `AHRE`-encrypted `.ahr` archive under `ahr_dek`,
/// or transparently pass through a legacy unencrypted `AHRC` `.ahr` stream.
pub fn decrypt_ahr_archive_or_passthrough(
    ahr_dek: &SymmetricKey,
    session_id: &str,
    archive_bytes: &[u8],
) -> ChatHistoryResult<Vec<u8>> {
    if archive_bytes.is_empty() || archive_bytes.starts_with(AHRC_MAGIC) {
        return Ok(archive_bytes.to_vec());
    }
    if !archive_bytes.starts_with(AHRE_MAGIC) {
        return Err(ChatHistoryError::InvalidFraming(
            "unrecognized .ahr archive magic (expected AHRC or AHRE)".to_string(),
        ));
    }
    if archive_bytes.len() < 16 {
        return Err(ChatHistoryError::InvalidFraming(
            "truncated AHRE archive header (< 16 bytes)".to_string(),
        ));
    }
    let version = archive_bytes[4];
    if version != 1 {
        return Err(ChatHistoryError::InvalidFraming(format!(
            "unsupported AHRE version {version}"
        )));
    }
    let expected_len = u64::from_le_bytes([
        archive_bytes[8],
        archive_bytes[9],
        archive_bytes[10],
        archive_bytes[11],
        archive_bytes[12],
        archive_bytes[13],
        archive_bytes[14],
        archive_bytes[15],
    ]) as usize;
    let aad = format!("AH/chat-history/ahr-archive/v1|{session_id}|1").into_bytes();
    let opened = open(ahr_dek, &archive_bytes[16..], &aad)?;
    if opened.len() != expected_len {
        return Err(ChatHistoryError::InvalidFraming(format!(
            "decrypted .ahr length {} did not match declared length {expected_len}",
            opened.len()
        )));
    }
    Ok(opened)
}

// ===========================================================================
// 4. Domain Types & `ChatOrigin` / `SessionKind` Discrimination
// ===========================================================================

/// High-level category of a session stored in the unified encrypted index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    /// Conversational LLM thread (human WebUI/Slint/TUI/CLI chat, backfilled
    /// web thread from ChatGPT/Claude/Gemini/Grok, or `ah ask` consultation).
    #[default]
    Chat,
    /// Agent Harbor coding session (`.ahr` terminal/event recording, task execution).
    Coding,
}

impl SessionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Coding => "coding",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "coding" => Self::Coding,
            _ => Self::Chat,
        }
    }
}

/// Filter controlling whether search and listing return coding sessions, chat sessions, or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKindFilter {
    /// Both coding sessions and chat sessions.
    #[default]
    All,
    /// Only coding sessions (`session_kind = "coding"`).
    Coding,
    /// Only chat sessions (`session_kind = "chat"`).
    Chat,
}

impl SessionKindFilter {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "coding" | "coding-only" | "coding_only" => Self::Coding,
            "chat" | "chats" | "chat-only" | "chat_only" => Self::Chat,
            _ => Self::All,
        }
    }

    pub const fn matches(self, kind: SessionKind) -> bool {
        matches!(
            (self, kind),
            (Self::All, _) | (Self::Coding, SessionKind::Coding) | (Self::Chat, SessionKind::Chat)
        )
    }
}

/// Interactive or background surface where a human-owned chat originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChatSurface {
    /// Native desktop Slint UI (`ah-slint-ui`).
    SlintUi,
    /// Terminal UI dashboard (`ah-tui`).
    Tui,
    /// Browser WebUI (`web-ui`).
    Webui,
    /// Direct CLI invocation (`ah ask`) outside `IN_AGENT_SHELL`.
    Cli,
    /// Backfilled historical conversation from an authenticated browser profile.
    Backfill,
}

impl ChatSurface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SlintUi => "slint-ui",
            Self::Tui => "tui",
            Self::Webui => "webui",
            Self::Cli => "cli",
            Self::Backfill => "backfill",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "slint-ui" => Some(Self::SlintUi),
            "tui" => Some(Self::Tui),
            "webui" => Some(Self::Webui),
            "cli" => Some(Self::Cli),
            "backfill" => Some(Self::Backfill),
            _ => None,
        }
    }
}

/// First-class origin classification separating human conversations from
/// autonomous agent consultations performed via `ah ask` inside `IN_AGENT_SHELL`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatOrigin {
    /// A conversation initiated by the human user or synced from their web history.
    Human { surface: ChatSurface },
    /// A sub-query executed by an AI agent via `ah ask` inside `IN_AGENT_SHELL`.
    AgentAsk {
        /// True when `IN_AGENT_SHELL` was active during the `ah ask` invocation.
        in_agent_shell: bool,
        /// Whether `--incognito` was enabled (defaults to `true` inside `IN_AGENT_SHELL`).
        incognito: bool,
        /// Optional ID of the enclosing Agent Harbor session that invoked `ah ask`.
        ahr_session_id: Option<String>,
        /// Optional path to the `.ahr` session recording (`events.ahr` / `recording.ahr`)
        /// where the agent's consultation is already recorded.
        ahr_path: Option<String>,
    },
}

impl ChatOrigin {
    /// Construct the appropriate [`ChatOrigin`] for an `ah ask` CLI invocation,
    /// matching `AskArgs::resolve_incognito_with_env` in `crates/ah-cli/src/ask.rs`.
    ///
    /// - When `in_agent_shell_env` is active (`Some(v)` not in `"" | "0" | "false" | "no" | "off"`),
    ///   `incognito` defaults to `true` unless `explicit_incognito == Some(false)` or
    ///   `no_incognito_flag == true`, and the resulting origin is always
    ///   [`ChatOrigin::AgentAsk`].
    /// - Outside `IN_AGENT_SHELL`, the origin is [`ChatOrigin::Human`] with
    ///   [`ChatSurface::Cli`].
    pub fn from_ask_env(
        in_agent_shell_env: Option<&str>,
        explicit_incognito: Option<bool>,
        no_incognito_flag: bool,
        ahr_session_id: Option<String>,
        ahr_path: Option<String>,
    ) -> (Self, bool) {
        let in_agent_shell = in_agent_shell_env
            .map(str::trim)
            .is_some_and(|v| !v.is_empty() && !matches!(v, "0" | "false" | "no" | "off"));

        let incognito = if no_incognito_flag {
            false
        } else if let Some(explicit) = explicit_incognito {
            explicit
        } else {
            in_agent_shell
        };

        if in_agent_shell {
            (
                Self::AgentAsk {
                    in_agent_shell: true,
                    incognito,
                    ahr_session_id,
                    ahr_path,
                },
                incognito,
            )
        } else {
            (
                Self::Human {
                    surface: ChatSurface::Cli,
                },
                incognito,
            )
        }
    }

    /// Canonical SQLite `origin_kind` column value (`"human"` or `"agent_ask"`).
    pub const fn origin_kind_str(&self) -> &'static str {
        match self {
            Self::Human { .. } => "human",
            Self::AgentAsk { .. } => "agent_ask",
        }
    }

    /// Canonical SQLite `surface` column value.
    pub const fn surface_str(&self) -> &'static str {
        match self {
            Self::Human { surface } => surface.as_str(),
            Self::AgentAsk { .. } => "agent-shell",
        }
    }

    /// Whether this conversation originated inside `IN_AGENT_SHELL`.
    pub const fn in_agent_shell(&self) -> bool {
        match self {
            Self::Human { .. } => false,
            Self::AgentAsk { in_agent_shell, .. } => *in_agent_shell,
        }
    }

    /// Whether this conversation ran in incognito/ephemeral mode.
    pub const fn is_incognito(&self) -> bool {
        match self {
            Self::Human { .. } => false,
            Self::AgentAsk { incognito, .. } => *incognito,
        }
    }
}

/// Filter controlling which conversation origins are returned by search/list queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChatOriginFilter {
    /// Only human-initiated or backfilled web conversations (default for UI/CLI).
    #[default]
    HumanOnly,
    /// Only agent-initiated `ah ask` consultations inside `IN_AGENT_SHELL`.
    AgentAskOnly,
    /// Both human conversations and agent consultations.
    All,
}

/// Role of a participant in a single conversation turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    User,
    Assistant,
    System,
    Tool,
}

/// A single message turn within an encrypted conversation payload.
///
/// `content` is GitHub-flavoured Markdown. Backfilled assistant turns mark
/// each cited source inline as `[n]` (a link to the source when it has a
/// URL) and close with a `**Sources**` list; `citations` carries the same
/// sources as data, so a UI can render source chips without parsing the
/// Markdown. See "Conversation payload" in
/// `specs/Encrypted-Chat-History-Database.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatTurn {
    pub turn_index: u32,
    pub role: ChatRole,
    pub content: String,
    pub created_at: Option<String>,
    pub model: Option<String>,
    /// Sources this turn cites, numbered as the `[n]` markers in `content`.
    /// Absent from payloads written before citations were captured.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<ChatCitation>,
}

/// One source cited by a [`ChatTurn`].
///
/// Serialized in camelCase in the stored payload and in the REST API alike.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatCitation {
    /// 1-based number of the `[n]` marker in the turn's Markdown.
    pub index: u32,
    /// Source URL with redirect wrappers removed; absent for uploaded files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Source title, or the file name of an uploaded file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The span of the reply this source supports, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cited_text: Option<String>,
    /// `file` (an uploaded file) or `post` (a social post); absent for web pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// The provider's own payload for a conversation, kept verbatim so a better
/// rendering can be re-derived later without downloading it again.
///
/// Stored apart from [`ChatConversationPayload`] (see
/// `chat_sessions.encrypted_source_blob`): it is often ten times larger than
/// the turns, and listing or searching sessions must not decompress it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSourceCapture {
    /// `chatgpt`, `claude`, `grok` or `gemini`.
    pub provider: String,
    /// Endpoint and wrapper shape of `body`, e.g. `chatgpt.backend-api.conversation/v1`.
    pub schema: String,
    /// When the payload was fetched (RFC 3339).
    pub captured_at: String,
    /// The payload as JSON text.
    pub body: String,
}

/// Summary metadata sealed inside `chat_sessions.encrypted_summary_blob`.
///
/// Storing the title and preview snippet inside an AEAD blob guarantees that
/// even `SELECT * FROM chat_sessions` reveals zero plaintext words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSessionSummary {
    pub title: String,
    pub preview_snippet: String,
    pub model: Option<String>,
    pub tags: Vec<String>,
}

/// Full conversation payload sealed inside `chat_sessions.encrypted_payload_blob`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatConversationPayload {
    pub title: String,
    pub provider_url: Option<String>,
    pub model: Option<String>,
    pub turns: Vec<ChatTurn>,
    pub extra_metadata: BTreeMap<String, String>,
}

/// Parse a stored or provider-supplied timestamp into UTC.
///
/// Accepts RFC 3339 with any offset (`Z`, `+00:00`, `-05:00`) and any
/// fractional-second precision, which covers every format the chat-history
/// writers produce: JavaScript `Date.toISOString()` (ChatGPT, Grok, Gemini),
/// Python-style microsecond ISO strings (Claude), and chrono's
/// `to_rfc3339()` (coding sessions). See <https://www.rfc-editor.org/rfc/rfc3339>.
pub fn parse_chat_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed).ok().map(|dt| dt.with_timezone(&Utc))
}

/// Format a UTC instant in the canonical stored form
/// (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
///
/// The form is fixed-width and always UTC, so lexicographic order on the
/// `created_at` / `updated_at` columns equals chronological order. That is
/// what lets `ORDER BY updated_at` stay a plain, backend-portable text sort.
pub fn format_chat_timestamp(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Rewrite `raw` into the canonical stored form when it parses; otherwise
/// return it unchanged so an unexpected format is preserved rather than lost.
pub fn normalize_chat_timestamp(raw: &str) -> String {
    parse_chat_timestamp(raw)
        .map(format_chat_timestamp)
        .unwrap_or_else(|| raw.to_string())
}

/// Stored sizes for one provider, from [`EncryptedChatHistoryStore::storage_totals`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStorageTotals {
    pub provider: String,
    pub sessions: u64,
    pub payload_uncompressed_bytes: u64,
    pub payload_compressed_bytes: u64,
    pub sessions_with_source: u64,
    pub source_uncompressed_bytes: u64,
    pub source_compressed_bytes: u64,
}

/// Input parameters for inserting or updating an encrypted chat session.
#[derive(Debug, Clone)]
pub struct UpsertChatSessionRequest {
    pub session_id: String,
    pub provider: String,
    pub profile_name: String,
    pub provider_conversation_id: Option<String>,
    pub origin: ChatOrigin,
    pub cipher: ChatAeadCipher,
    pub created_at: String,
    pub updated_at: String,
    pub payload: ChatConversationPayload,
    /// The provider's raw payload. `None` keeps a previously stored capture.
    pub source: Option<ChatSourceCapture>,
    /// The account the session belongs to (`specs/Chat-History-Sync-State.md`
    /// §4.1): required for a chat session of a backfill provider, which
    /// [`EncryptedChatHistoryStore::upsert_session`] refuses without one
    /// (§4.4 invariant 1); `None` for every other session.
    pub account: Option<ChatSessionAccount>,
}

/// The account of a chat session (`specs/Chat-History-Sync-State.md` §4.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSessionAccount {
    /// `id:<provider account id>`, or `archived:<n>` for an archive account
    /// (§4.1.4).
    pub account_key: String,
    /// The label to record when the store has no `chat_accounts` row for the
    /// account yet (§4.1.3, §6.4). A stored account keeps its own label.
    pub label: Option<String>,
}

/// Input parameters for indexing an Agent Harbor coding session (`.ahr` recording / task)
/// into the unified encrypted session store (`SessionKind::Coding`).
#[derive(Debug, Clone)]
pub struct CodingSessionIndexInput {
    pub session_id: String,
    pub task_id: Option<String>,
    pub agent_name: String,
    pub model: Option<String>,
    pub title: String,
    pub working_dir: Option<String>,
    pub ahr_path: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub turns: Vec<ChatTurn>,
}

/// Decrypted view of a stored chat or coding session returned by [`EncryptedChatHistoryStore::get_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptedChatSession {
    pub session_id: String,
    pub provider: String,
    pub profile_name: String,
    pub provider_conversation_id: Option<String>,
    pub origin: ChatOrigin,
    pub cipher: ChatAeadCipher,
    pub turn_count: u32,
    pub uncompressed_bytes: usize,
    pub compressed_bytes: usize,
    pub created_at: String,
    pub updated_at: String,
    pub summary: ChatSessionSummary,
    pub payload: ChatConversationPayload,
    /// The session's account key (`specs/Chat-History-Sync-State.md` §4.1),
    /// for a chat session of a backfill provider.
    pub account_key: Option<String>,
    /// The account's current label, the `account_email` column (§4.1.3).
    /// Read only when [`Self::account_key`] is set.
    pub account_label: Option<String>,
}

impl DecryptedChatSession {
    /// Return whether this row is a `Chat` session or a `Coding` session.
    pub fn session_kind(&self) -> SessionKind {
        if let Some(kind) = self.payload.extra_metadata.get("session_kind") {
            return SessionKind::parse(kind);
        }
        if self.provider == "coding" || self.payload.extra_metadata.contains_key("task_id") {
            return SessionKind::Coding;
        }
        SessionKind::Chat
    }

    /// Return the associated account email (e.g. `alice@example.com`), if recorded.
    ///
    /// For a session with an account key this is the account's current
    /// label, not the email sealed into the payload at capture
    /// (`specs/Chat-History-Sync-State.md` §4.1.3), so `show`, search
    /// results and `export` print the label the provider reports now.
    pub fn account_email(&self) -> Option<&str> {
        if self.account_key.is_some() {
            return self.account_label.as_deref().filter(|s| !s.is_empty());
        }
        self.payload
            .extra_metadata
            .get("account_email")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Return the associated Agent Harbor task ID for coding sessions, if any.
    pub fn task_id(&self) -> Option<&str> {
        self.payload
            .extra_metadata
            .get("task_id")
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }
}

/// Search query parameters for [`EncryptedChatHistoryStore::search`].
#[derive(Debug, Clone)]
pub struct ChatSearchQuery {
    /// Raw search string (words, phrase, or substring).
    pub query: String,
    /// Origin filter (defaults to [`ChatOriginFilter::HumanOnly`]).
    pub origin_filter: ChatOriginFilter,
    /// Optional provider filter (e.g. `"chatgpt"`, `"claude"`, `"gemini"`, `"grok"`).
    pub provider: Option<String>,
    /// Optional browser profile filter.
    pub profile_name: Option<String>,
    /// Maximum number of ranked hits to return.
    pub limit: usize,
}

impl Default for ChatSearchQuery {
    fn default() -> Self {
        Self {
            query: String::new(),
            origin_filter: ChatOriginFilter::HumanOnly,
            provider: None,
            profile_name: None,
            limit: 20,
        }
    }
}

/// A ranked search hit returned by [`EncryptedChatHistoryStore::search`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChatSearchHit {
    pub session_id: String,
    pub provider: String,
    pub profile_name: String,
    pub provider_conversation_id: Option<String>,
    pub origin: ChatOrigin,
    pub title: String,
    pub snippet: String,
    pub matched_turn_index: Option<u32>,
    pub bm25_score: f64,
    pub updated_at: String,
}

// ===========================================================================
// 5. Email-Client-Style Background Backfill State Machine
// ===========================================================================

/// Lightweight thread summary returned by `listThreads` in `automation-rpc.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderThreadSummary {
    pub id: String,
    pub title: String,
    pub url: String,
    pub updated_at_hint: Option<String>,
}

/// Durable per-`(provider, profile_name)` sync cursor stored in `chat_backfill_cursors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillCursor {
    pub provider: String,
    pub profile_name: String,
    pub high_watermark_conv_id: Option<String>,
    pub oldest_backfilled_conv_id: Option<String>,
    pub backfill_complete: bool,
    pub total_synced_conversations: u64,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub last_sync_started_at: Option<String>,
    pub last_sync_completed_at: Option<String>,
    pub next_eligible_sync_at: Option<String>,
}

/// How the last `ah chat-history backfill` sweep of a `(provider, profile_name)`
/// ended, kept in `chat_backfill_cursors` beside the [`BackfillCursor`]
/// (`specs/Encrypted-Chat-History-Database.md` §6.6 "Resuming").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillSweepState {
    /// RFC 3339: no sweep of this pair starts before it (the end of the last
    /// throttle stop's `Retry-After`).
    pub throttled_until: Option<String>,
    /// The last sweep's outcome (`ok`, `throttled`, `partial`, …).
    pub last_outcome: Option<String>,
    /// Listed conversations the last sweep left unread.
    pub deferred_count: u64,
}

/// Concrete execution plan for a single background backfill sweep over one
/// `(provider, profile_name)` sidebar listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackfillSweepPlan {
    /// New or recently active conversations at the top of the sidebar (newer
    /// than `high_watermark_conv_id`) that must be fetched via `getThread`.
    pub incremental_head_threads: Vec<ProviderThreadSummary>,
    /// Historical conversations older than `oldest_backfilled_conv_id` to
    /// fetch in this batch (up to `batch_limit`).
    pub historical_tail_threads: Vec<ProviderThreadSummary>,
    /// Updated `high_watermark_conv_id` once the head batch succeeds.
    pub next_high_watermark_conv_id: Option<String>,
    /// Updated `oldest_backfilled_conv_id` once the tail batch succeeds.
    pub next_oldest_backfilled_conv_id: Option<String>,
    /// True if the historical tail of `listThreads` has now been exhausted.
    pub marks_backfill_complete: bool,
}

/// Planner for the email-client-style two-phase background backfill state machine.
pub struct BackfillSyncPlanner;

impl BackfillSyncPlanner {
    /// Compute the incremental head sync + historical tail backfill plan from
    /// an ordered list of sidebar threads (newest-first, as returned by
    /// `listThreads`) and the current durable [`BackfillCursor`].
    pub fn plan_sweep(
        sidebar_threads_newest_first: &[ProviderThreadSummary],
        cursor: Option<&BackfillCursor>,
        batch_limit: usize,
    ) -> BackfillSweepPlan {
        let batch_limit = batch_limit.max(1);
        if sidebar_threads_newest_first.is_empty() {
            return BackfillSweepPlan {
                incremental_head_threads: Vec::new(),
                historical_tail_threads: Vec::new(),
                next_high_watermark_conv_id: cursor.and_then(|c| c.high_watermark_conv_id.clone()),
                next_oldest_backfilled_conv_id: cursor
                    .and_then(|c| c.oldest_backfilled_conv_id.clone()),
                marks_backfill_complete: true,
            };
        }

        let newest_id = Some(sidebar_threads_newest_first[0].id.clone());

        let Some(cursor) = cursor else {
            // First-ever sweep for this (provider, profile): take up to
            // `batch_limit` from the top as the initial backfill window.
            let initial_batch: Vec<ProviderThreadSummary> =
                sidebar_threads_newest_first.iter().take(batch_limit).cloned().collect();
            let oldest_in_batch = initial_batch.last().map(|t| t.id.clone());
            let exhausted = initial_batch.len() >= sidebar_threads_newest_first.len();
            return BackfillSweepPlan {
                incremental_head_threads: initial_batch,
                historical_tail_threads: Vec::new(),
                next_high_watermark_conv_id: newest_id,
                next_oldest_backfilled_conv_id: oldest_in_batch,
                marks_backfill_complete: exhausted,
            };
        };

        // Phase A: Incremental Head Sync — collect threads above `high_watermark_conv_id`.
        let mut head_threads = Vec::new();
        let mut found_high_watermark = false;
        if let Some(ref hwm_id) = cursor.high_watermark_conv_id {
            for thread in sidebar_threads_newest_first {
                if &thread.id == hwm_id {
                    found_high_watermark = true;
                    break;
                }
                if head_threads.len() < batch_limit {
                    head_threads.push(thread.clone());
                }
            }
            if !found_high_watermark {
                // High watermark rolled off the visible window; cap head sync at batch_limit.
                head_threads.truncate(batch_limit);
            }
        }

        // Phase B: Historical Tail Backfill — if `backfill_complete` is false and
        // we still have budget in `batch_limit`, walk older threads past
        // `oldest_backfilled_conv_id`.
        let remaining_budget = batch_limit.saturating_sub(head_threads.len());
        let mut tail_threads = Vec::new();
        let mut marks_complete = cursor.backfill_complete;

        if !cursor.backfill_complete && remaining_budget > 0 {
            if let Some(ref oldest_id) = cursor.oldest_backfilled_conv_id {
                if let Some(pos) =
                    sidebar_threads_newest_first.iter().position(|t| &t.id == oldest_id)
                {
                    let tail_slice = &sidebar_threads_newest_first[pos + 1..];
                    for thread in tail_slice.iter().take(remaining_budget) {
                        tail_threads.push(thread.clone());
                    }
                    if tail_slice.len() <= remaining_budget {
                        marks_complete = true;
                    }
                } else {
                    // Oldest watermark not found in listing; mark complete if head is synced.
                    marks_complete = true;
                }
            } else {
                marks_complete = true;
            }
        }

        let next_oldest = tail_threads
            .last()
            .map(|t| t.id.clone())
            .or_else(|| cursor.oldest_backfilled_conv_id.clone())
            .or_else(|| head_threads.last().map(|t| t.id.clone()));

        BackfillSweepPlan {
            incremental_head_threads: head_threads,
            historical_tail_threads: tail_threads,
            next_high_watermark_conv_id: newest_id,
            next_oldest_backfilled_conv_id: next_oldest,
            marks_backfill_complete: marks_complete,
        }
    }

    /// Compute exponential backoff delay in seconds (`min(3600, 60 * 2^failures)`).
    pub fn backoff_delay_secs(consecutive_failures: u32) -> i64 {
        let shift = consecutive_failures.min(6);
        (60i64.saturating_mul(1i64 << shift)).min(3600)
    }
}

// ===========================================================================
// 6. Encrypted SQLite Chat History Store (`EncryptedChatHistoryStore`)
// ===========================================================================

/// SQLite-backed store for `zstd`-compressed, AEAD-encrypted chat and coding sessions,
/// search over their decrypted payloads, `.ahr` archive encryption, and backfill
/// cursors.
///
/// It keeps no search index (SDS30): file-backed history is searched through
/// FTS5 in `crate::history::Fts5HistoryStore`, and this store serves
/// in-memory databases and the sync state.
#[derive(Clone)]
pub struct EncryptedChatHistoryStore {
    pool: AnyPool,
    keys: ChatHistoryKeyHierarchy,
    _db_keeper: Option<std::sync::Arc<crate::Database>>,
    /// What the open-time duplicate merge and seeding did (HBR6, §6.2/§6.3
    /// of `specs/Chat-History-Sync-State.md`).
    open_report: std::sync::Arc<OpenMaintenanceReport>,
    /// The tenant and member every sync-state statement names (FSA12): tenant
    /// zero's one member until [`Self::for_scope`] says otherwise.
    scope: HistoryScope,
}

impl EncryptedChatHistoryStore {
    /// Initialize the encrypted chat history schema in `pool` and derive the
    /// [`ChatHistoryKeyHierarchy`] from `master_key` and the database's persisted
    /// `db_salt` (creating and persisting a random 32-byte `db_salt` on first open).
    pub async fn open_with_master_key(
        pool: AnyPool,
        master_key: SymmetricKey,
    ) -> ChatHistoryResult<Self> {
        let open_report = Self::ensure_schema_reporting(&pool).await?;
        let db_salt = Self::load_or_create_db_salt(&pool).await?;
        let keys = ChatHistoryKeyHierarchy::from_master_key(master_key, db_salt);
        Ok(Self {
            pool,
            keys,
            _db_keeper: None,
            open_report: std::sync::Arc::new(open_report),
            scope: HistoryScope::single_user(),
        })
    }

    /// The store scoped to `scope`: the tenant and member a request resolved
    /// (FSA12, `specs/Encrypted-Chat-History-Database.md` "Tenant-scoped
    /// history", "Routes"). Every sync-state statement of the returned store
    /// names that tenant and member.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::ScopeRefused`] for any scope other than tenant
    /// zero's one member ([`HistoryScope::single_user`]) over SQLite: a
    /// SQLite database keeps its keys, so it holds that member's sync state
    /// only, and has no row security that could keep two members apart. The
    /// database error when the backend cannot be determined.
    ///
    /// Over PostgreSQL, the single-user scope's member becomes
    /// [`SINGLE_OWNER_PRINCIPAL`]: a single-user server there (the
    /// single-owner hub) has one owner principal, and the owner rule of the
    /// PostgreSQL relations refuses `''`.
    pub async fn for_scope(mut self, scope: HistoryScope) -> ChatHistoryResult<Self> {
        let postgres = crate::db_time::backend_is_postgres(&self.pool).await?;
        if !scope.is_single_user() && !postgres {
            return Err(ChatHistoryError::ScopeRefused(format!(
                "a SQLite history holds tenant zero's one member only; refusing tenant {} \
                 and member {:?}",
                scope.org_id(),
                scope.owner_user_id()
            )));
        }
        self.scope = scope.stored_for(postgres);
        Ok(self)
    }

    /// The tenant and member this store's sync-state statements name.
    pub fn scope(&self) -> &HistoryScope {
        &self.scope
    }

    /// Initialize the encrypted chat history store with the master key from
    /// `keys` (in production a [`ChatHistoryMasterKeyLoader`] for the entry
    /// `agent-harbor.chat-history` / `master-key-v1`).
    ///
    /// The key is loaded on a blocking thread: an OS store may block on IPC or
    /// on a user prompt.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::KeyUnavailable`] when `keys` cannot supply a key;
    /// the store is never opened under any other key.
    pub async fn open_with_key_source(
        pool: AnyPool,
        keys: std::sync::Arc<dyn ChatHistoryKeySource>,
    ) -> ChatHistoryResult<Self> {
        let master_key = Self::load_master_key_off_runtime(keys).await?;
        Self::open_with_master_key(pool, master_key).await
    }

    /// Load the master key from `keys` on a blocking thread, logging how long
    /// it took. A production loader bounds its own wait and runs the store
    /// call on a detached thread of its own, so this blocking task (which the
    /// runtime joins when it shuts down) ends within that bound even when the
    /// store never answers.
    async fn load_master_key_off_runtime(
        keys: std::sync::Arc<dyn ChatHistoryKeySource>,
    ) -> ChatHistoryResult<SymmetricKey> {
        let started = std::time::Instant::now();
        let loaded = tokio::task::spawn_blocking(move || keys.load_master_key())
            .await
            .map_err(|e| ChatHistoryError::KeyUnavailable(format!("the key loader failed: {e}")))?;
        tracing::debug!(
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            ok = loaded.is_ok(),
            "chat history master key load finished"
        );
        loaded
    }

    /// Open the unified daemon SQLite database (`Database::open_daemon_default()`)
    /// and initialize the encrypted chat history store with the master key
    /// from `keys`.
    ///
    /// The key is loaded before the database is opened. Opening the database
    /// can wait on other processes (the migration lock, SQLite's busy timeout
    /// while the daemon writes, first-open migrations of a new build), and a
    /// caller whose key the OS store will not release should learn that
    /// within the key loader's bound instead of after those waits. A key that
    /// cannot be loaded also leaves the database unopened and unmigrated.
    ///
    /// The loader never consulted the database, so this order does not change
    /// when a key is provisioned. A future "never provision for a non-empty
    /// store" check (issue
    /// `2026-10-22-chat-history-provisions-a-new-master-key-for-a-store-sealed-under-another-and-reports-it-empty`)
    /// must keep the refusal path first: load without provisioning, open the
    /// database, and provision only for an empty store.
    pub async fn open_default_daemon(
        keys: std::sync::Arc<dyn ChatHistoryKeySource>,
    ) -> ChatHistoryResult<Self> {
        let master_key = Self::load_master_key_off_runtime(keys).await?;
        let started = std::time::Instant::now();
        let db = std::sync::Arc::new(
            crate::Database::open_daemon_default()
                .await
                .map_err(|e| ChatHistoryError::DatabaseOpen(e.to_string()))?,
        );
        tracing::debug!(
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "opened the daemon database for the chat history store"
        );
        let mut store = Self::open_with_master_key(db.pool().clone(), master_key).await?;
        store._db_keeper = Some(db);
        Ok(store)
    }

    /// Borrow the active key hierarchy.
    pub fn keys(&self) -> &ChatHistoryKeyHierarchy {
        &self.keys
    }

    /// Seal an already Brotli-compressed `.ahr` archive (`AHRC` block stream) in a
    /// key-committing `AHRE` v1 envelope using this session's derived `K_ahr` DEK.
    pub fn encrypt_session_ahr(
        &self,
        session_id: &str,
        cipher: ChatAeadCipher,
        raw_ahr_bytes: &[u8],
    ) -> ChatHistoryResult<Vec<u8>> {
        let dek = self.keys.ahr_session_dek(session_id);
        encrypt_ahr_archive(cipher, &dek, session_id, raw_ahr_bytes)
    }

    /// Authenticate and decrypt an `AHRE`-encrypted `.ahr` archive using this
    /// session's derived `K_ahr` DEK, or transparently pass through a legacy
    /// unencrypted `AHRC` `.ahr` stream.
    pub fn decrypt_session_ahr_or_passthrough(
        &self,
        session_id: &str,
        archive_bytes: &[u8],
    ) -> ChatHistoryResult<Vec<u8>> {
        let dek = self.keys.ahr_session_dek(session_id);
        decrypt_ahr_archive_or_passthrough(&dek, session_id, archive_bytes)
    }

    /// Create the required SQLite tables and indexes if they do not yet exist.
    pub async fn ensure_schema(pool: &AnyPool) -> ChatHistoryResult<()> {
        Self::ensure_schema_reporting(pool).await.map(|_| ())
    }

    /// [`Self::ensure_schema`], returning what its data steps did: the
    /// duplicate merge and the sync-row seeding of HBR6, which run on every
    /// open after the DDL (`specs/Chat-History-Sync-State.md` §6.1).
    pub async fn ensure_schema_reporting(
        pool: &AnyPool,
    ) -> ChatHistoryResult<OpenMaintenanceReport> {
        let statements = [
            r#"
            CREATE TABLE IF NOT EXISTS chat_history_meta (
                key         TEXT PRIMARY KEY NOT NULL,
                value_blob  BLOB NOT NULL,
                updated_at  TEXT NOT NULL
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS chat_sessions (
                session_id               TEXT PRIMARY KEY NOT NULL,
                session_kind             TEXT NOT NULL DEFAULT 'chat',
                provider                 TEXT NOT NULL,
                profile_name             TEXT NOT NULL DEFAULT 'default',
                account_email            TEXT,
                task_id                  TEXT,
                provider_conversation_id TEXT,
                origin_kind              TEXT NOT NULL,
                surface                  TEXT NOT NULL,
                in_agent_shell           INTEGER NOT NULL DEFAULT 0,
                incognito                INTEGER NOT NULL DEFAULT 0,
                ahr_session_id           TEXT,
                ahr_path                 TEXT,
                turn_count               INTEGER NOT NULL DEFAULT 0,
                uncompressed_bytes       INTEGER NOT NULL DEFAULT 0,
                compressed_bytes         INTEGER NOT NULL DEFAULT 0,
                aead_alg                 TEXT NOT NULL DEFAULT 'aes-256-gcm',
                schema_version           INTEGER NOT NULL DEFAULT 1,
                created_at               TEXT NOT NULL,
                updated_at               TEXT NOT NULL,
                last_synced_at           TEXT,
                content_hash             BLOB NOT NULL,
                encrypted_summary_blob   BLOB NOT NULL,
                encrypted_payload_blob   BLOB NOT NULL
            )
            "#,
            // HBR8 removed the unique index `idx_chat_sessions_provider_conv`
            // on (provider, profile_name, provider_conversation_id), by
            // operator decision (`specs/Chat-History-Sync-State.md` §4.2,
            // §6.1): the profile is an attribute, and a conversation's
            // uniqueness is its sync row's key (§6.4). The one-time migration
            // drops it from the stores written before.
            r#"
            CREATE INDEX IF NOT EXISTS idx_chat_sessions_origin_updated
                ON chat_sessions (origin_kind, updated_at DESC)
            "#,
            r#"
            CREATE INDEX IF NOT EXISTS idx_chat_sessions_provider_updated
                ON chat_sessions (provider, profile_name, updated_at DESC)
            "#,
        ];

        for stmt in statements {
            sqlx::query(stmt).execute(pool).await?;
        }
        // `chat_backfill_cursors` and the columns later milestones added to
        // it (HBR3's sweep outcome, HBR7's status columns), through the one
        // key-free function the account limits browser collector's
        // `BrowserProfileThrottle` also calls (AL13), so the table is the
        // same whichever creates it first.
        profile_throttle::ensure_backfill_cursor_schema(pool).await?;

        // Idempotent migration guards for databases created before `session_kind`,
        // `account_email`, `task_id` and the source-capture columns were added
        // to `chat_sessions`.
        for alter in [
            "ALTER TABLE chat_sessions ADD COLUMN session_kind TEXT NOT NULL DEFAULT 'chat'",
            "ALTER TABLE chat_sessions ADD COLUMN account_email TEXT",
            "ALTER TABLE chat_sessions ADD COLUMN task_id TEXT",
            // The provider's raw payload (see `ChatSourceCapture`), sealed
            // like the payload but under its own AAD role, and sized for
            // storage reports.
            "ALTER TABLE chat_sessions ADD COLUMN encrypted_source_blob BLOB",
            "ALTER TABLE chat_sessions ADD COLUMN source_uncompressed_bytes INTEGER",
            "ALTER TABLE chat_sessions ADD COLUMN source_compressed_bytes INTEGER",
            "CREATE INDEX IF NOT EXISTS idx_chat_sessions_kind_updated ON chat_sessions (session_kind, updated_at DESC)",
            // HBR8: the session's account (`specs/Chat-History-Sync-State.md`
            // §4.1, §4.2), appended after every earlier column, as the
            // one-time migration appends it, so a new and a migrated store
            // have the same column order.
            "ALTER TABLE chat_sessions ADD COLUMN account_key TEXT",
            // FSA5: the tenant and the recording sequence of the session
            // index (`specs/Fleet-Session-Archive.md` §4). A migrated
            // database has them from migration
            // `20261028000100_chat_history_session_index`, in this order; a
            // store opened on an unmigrated pool gets them here.
            "ALTER TABLE chat_sessions ADD COLUMN org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'",
            "ALTER TABLE chat_sessions ADD COLUMN index_source_seq INTEGER",
            "CREATE INDEX IF NOT EXISTS idx_chat_sessions_org_updated ON chat_sessions (org_id, updated_at DESC)",
        ] {
            let _ = sqlx::query(alter).execute(pool).await;
        }
        // Not unique (§4.2): its exact text is the migration's.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_chat_sessions_account_conv ON chat_sessions (provider, account_key, provider_conversation_id)",
        )
        .execute(pool)
        .await?;

        // HBR6: the per-conversation sync tables (edited in place only by
        // HBR8, `specs/Chat-History-Sync-State.md` §6.1), then the
        // idempotent, key-free merge and seeding in one write transaction.
        for stmt in sync::SYNC_SCHEMA_STATEMENTS {
            sqlx::query(stmt).execute(pool).await?;
        }
        // FSA12: the tenant and the owner of every sync-state row, after
        // every earlier column. A migrated database has them from migration
        // `20261117000100_chat_history_sync_state_tenancy`, in this order;
        // a store opened on an unmigrated pool gets them here.
        // `chat_backfill_cursors` got its own in
        // `ensure_backfill_cursor_schema` above.
        for table in scope::SYNC_STATE_TABLES.iter().filter(|t| **t != "chat_backfill_cursors") {
            for alter in scope::owner_column_alters(table) {
                let _ = sqlx::query(&alter).execute(pool).await;
            }
        }
        // SDS8: the conversation model's per-source sync cursors
        // (`crate::history`), an added table only.
        for stmt in crate::history::HISTORY_SCHEMA_STATEMENTS {
            sqlx::query(stmt).execute(pool).await?;
        }
        let report = sync::run_open_maintenance(pool).await?;
        // SDS30 (SDS-AREQ13): the blind-index tables an older build left are
        // dropped when small, and reported for the offline step when not
        // (SDS-AREQ14). PostgreSQL keeps its blind index until FSA12.
        if !crate::db_time::backend_is_postgres(pool).await? {
            retired_tables::drop_at_open(pool).await?;
        }
        Ok(report)
    }

    async fn load_or_create_db_salt(pool: &AnyPool) -> ChatHistoryResult<[u8; KEY_LEN]> {
        let row = sqlx::query("SELECT value_blob FROM chat_history_meta WHERE key = 'db_salt'")
            .fetch_optional(pool)
            .await?;

        if let Some(row) = row {
            let bytes: Vec<u8> = row.try_get("value_blob")?;
            if bytes.len() != KEY_LEN {
                return Err(ChatHistoryError::InvalidFraming(format!(
                    "persisted db_salt length {}, expected {KEY_LEN}",
                    bytes.len()
                )));
            }
            let mut salt = [0u8; KEY_LEN];
            salt.copy_from_slice(&bytes);
            return Ok(salt);
        }

        let generated = SymmetricKey::generate();
        let salt = *generated.as_bytes();
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT OR IGNORE INTO chat_history_meta (key, value_blob, updated_at) VALUES ('db_salt', ?, ?)",
        )
        .bind(&salt[..])
        .bind(&now)
        .execute(pool)
        .await?;

        // Re-read in case of concurrent initialization race.
        let row = sqlx::query("SELECT value_blob FROM chat_history_meta WHERE key = 'db_salt'")
            .fetch_one(pool)
            .await?;
        let bytes: Vec<u8> = row.try_get("value_blob")?;
        let mut final_salt = [0u8; KEY_LEN];
        final_salt.copy_from_slice(&bytes);
        Ok(final_salt)
    }

    /// Index an Agent Harbor coding session (`SessionKind::Coding`) into the
    /// unified encrypted store so that prompts, assistant turns, tool calls,
    /// and terminal commands from coding sessions are searchable alongside
    /// human and backfilled chat sessions by the same search and BM25 ranker.
    pub async fn index_coding_session(
        &self,
        input: &CodingSessionIndexInput,
    ) -> ChatHistoryResult<String> {
        self.upsert_session(&coding_session_request(input)).await
    }

    /// Insert or update a conversation in the encrypted store.
    ///
    /// **Which row is written** (`specs/Chat-History-Sync-State.md` §6.4): a
    /// chat session of a backfill provider (`chatgpt`, `claude`, `gemini`,
    /// `grok`) is matched by provider, account key and conversation id,
    /// ignoring the profile, after resolving a merged-away session id through
    /// `chat_session_aliases`; a stored row of another account is never
    /// matched, and one holding the request's `session_id` makes the write an
    /// error. Such a session must carry its account
    /// ([`UpsertChatSessionRequest::account`], §4.4 invariant 1); the
    /// account's `chat_accounts` row is created when the store has none, and
    /// the `account_email` column holds the account's label (§4.1.3). Any
    /// other session keeps the earlier rule: the same `(provider,
    /// profile_name, provider_conversation_id)` or `session_id`.
    ///
    /// **Monotonic `AgentAsk` Origin Preservation:**
    /// If the matched row has `origin_kind = 'agent_ask'`, and the incoming
    /// upsert has `ChatOrigin::Human { surface: ChatSurface::Backfill }`, the
    /// existing `AgentAsk` origin (including `in_agent_shell`, `incognito`,
    /// `ahr_session_id`, and `ahr_path`) and `session_id` are preserved so
    /// background backfill never reclassifies an agent's `ah ask` consultation
    /// as a human chat.
    ///
    /// **Timestamps:** `created_at` and `updated_at` are normalized to the
    /// canonical UTC form (see [`format_chat_timestamp`]) and both overwrite
    /// the stored values on conflict. Callers pass the provider's own
    /// conversation times, so a forced re-backfill repairs rows that were
    /// first written with the wrong times. Callers that have no authoritative
    /// time must pass the row's existing values instead of "now".
    ///
    /// **One transaction** (invariant 4): the row, its source capture and its
    /// sync row are written in one `BEGIN
    /// IMMEDIATE` transaction, so a crash never leaves a row without its
    /// capture. A chat session of a backfill provider that has no sync row
    /// gets one, as the seeding would give it.
    pub async fn upsert_session(
        &self,
        req: &UpsertChatSessionRequest,
    ) -> ChatHistoryResult<String> {
        Ok(self.upsert_session_with(req, sync::SyncWriteMode::Generic).await?.session_id())
    }

    /// [`Self::upsert_session`] for a bundle import that replaces the stored
    /// body: the sync row's `fetched_remote_updated_at` is cleared, so the
    /// next listing compares again (spec §6.4).
    pub(crate) async fn upsert_imported_session(
        &self,
        req: &UpsertChatSessionRequest,
    ) -> ChatHistoryResult<String> {
        Ok(self.upsert_session_with(req, sync::SyncWriteMode::Import).await?.session_id())
    }

    async fn upsert_session_with(
        &self,
        req: &UpsertChatSessionRequest,
        mode: sync::SyncWriteMode<'_>,
    ) -> ChatHistoryResult<SyncReadStored> {
        let (session_kind, account_email) = classify_upsert(req)?;

        // Everything that does not depend on the stored row is prepared
        // before the write lock is taken.
        let payload_json = serde_json::to_vec(&req.payload)?;
        let content_hash = hmac_sha256(self.keys.payload_aead_key().as_bytes(), &payload_json);
        let prepared = PreparedUpsert {
            session_kind,
            account_email,
            payload_json,
            content_hash,
        };

        let mut tx = sync::ImmediateTx::begin(&self.pool).await?;
        let result = self.upsert_in(tx.conn(), req, &mode, &prepared).await;
        tx.finish(result).await
    }

    async fn upsert_in(
        &self,
        conn: &mut sqlx::AnyConnection,
        req: &UpsertChatSessionRequest,
        mode: &sync::SyncWriteMode<'_>,
        prepared: &PreparedUpsert,
    ) -> ChatHistoryResult<SyncReadStored> {
        let is_chat = prepared.session_kind == SessionKind::Chat;
        // `upsert_session_with` checked that a chat session of a backfill
        // provider has one, and that no other session does.
        let account_key = req.account.as_ref().map(|a| a.account_key.as_str());
        let write_identity = sync::WriteIdentity {
            session_id: &req.session_id,
            provider: &req.provider,
            profile_name: &req.profile_name,
            provider_conversation_id: req.provider_conversation_id.as_deref(),
            is_chat,
            account_key,
        };
        let existing_row = sync::resolve_write_target(conn, &self.scope, &write_identity).await?;
        let syncs = is_chat && sync::is_sync_provider(&req.provider);

        if let Some(existing) = &existing_row {
            if let Some(stored) = sync::read_without_write_in(
                conn,
                &self.scope,
                mode,
                existing,
                req,
                prepared.content_hash.as_slice(),
            )
            .await?
            {
                return Ok(stored);
            }
        }

        let had_source = existing_row.as_ref().is_some_and(|e| e.has_source);
        let (effective_session_id, effective_origin) = if let Some(row) = existing_row {
            kept_identity(row, req)
        } else {
            // No row matches. One of another account may still hold this
            // session id (spec §6.4: never matched); writing over it would
            // replace that account's conversation. The
            // bundle import plans such an entry as skipped with the same
            // check (`import_decision`), so an import reaches this only if
            // another writer changed the store after the import planned.
            if sync::unmatched_write_collides(conn, &write_identity).await? {
                return Err(ChatHistoryError::InvalidArgument(format!(
                    "session {} is stored for another account; not overwriting it",
                    req.session_id
                )));
            }
            (req.session_id.clone(), req.origin.clone())
        };

        let origin_kind = effective_origin.origin_kind_str();
        let surface = effective_origin.surface_str();
        let (in_agent_shell, incognito, ahr_session_id, ahr_path) =
            origin_columns(&effective_origin, req);

        let task_id = req.payload.extra_metadata.get("task_id").cloned().filter(|s| !s.is_empty());

        let summary = summary_of(req);

        let summary_json = serde_json::to_vec(&summary)?;
        let uncompressed_bytes = prepared.payload_json.len();

        let dek = self.keys.conversation_dek(&effective_session_id);
        let schema_version = 1u32;
        // Sealed under the `session_kind` written to the row's column below.
        let session_kind = prepared.session_kind.as_str();
        let summary_aad = build_session_aad(
            "summary",
            &effective_session_id,
            origin_kind,
            session_kind,
            &req.provider,
            schema_version,
        );
        let payload_aad = build_session_aad(
            "payload",
            &effective_session_id,
            origin_kind,
            session_kind,
            &req.provider,
            schema_version,
        );

        let (encrypted_summary_blob, _) =
            compress_and_encrypt_bytes(req.cipher, &dek, &summary_json, &summary_aad)?;
        let (encrypted_payload_blob, compressed_bytes) =
            compress_and_encrypt_bytes(req.cipher, &dek, &prepared.payload_json, &payload_aad)?;

        let now_str = format_chat_timestamp(Utc::now());
        // Store timestamps canonically so the text ordering used by list and
        // search queries is chronological across providers (see
        // `format_chat_timestamp`).
        let created_at = normalize_chat_timestamp(&req.created_at);
        let updated_at = normalize_chat_timestamp(&req.updated_at);

        // A keyed session's `account_email` is its account's label
        // (spec §4.1.3), from the account's `chat_accounts` row, which is
        // created here, in the write's transaction, when the store has none
        // (§6.4). Any other session keeps the email its payload names.
        let account_email = match &req.account {
            Some(account) => {
                let hint = account.label.as_deref().or(prepared.account_email.as_deref());
                sync::ensure_account_row_in(
                    conn,
                    &self.scope,
                    &req.provider,
                    &account.account_key,
                    hint,
                    Utc::now(),
                )
                .await?
            }
            None => prepared.account_email.clone(),
        };

        sqlx::query(
            r#"
            INSERT INTO chat_sessions (
                session_id, session_kind, provider, profile_name, account_email, task_id,
                provider_conversation_id, origin_kind, surface, in_agent_shell, incognito,
                ahr_session_id, ahr_path, turn_count,
                uncompressed_bytes, compressed_bytes, aead_alg, schema_version,
                created_at, updated_at, last_synced_at,
                content_hash, encrypted_summary_blob, encrypted_payload_blob, account_key
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(session_id) DO UPDATE SET
                session_kind             = excluded.session_kind,
                account_email            = CASE WHEN excluded.account_key IS NOT NULL
                                                THEN excluded.account_email
                                                ELSE COALESCE(excluded.account_email, chat_sessions.account_email) END,
                account_key              = COALESCE(excluded.account_key, chat_sessions.account_key),
                task_id                  = COALESCE(excluded.task_id, chat_sessions.task_id),
                provider_conversation_id = excluded.provider_conversation_id,
                origin_kind              = excluded.origin_kind,
                surface                  = excluded.surface,
                in_agent_shell           = excluded.in_agent_shell,
                incognito                = excluded.incognito,
                ahr_session_id           = excluded.ahr_session_id,
                ahr_path                 = excluded.ahr_path,
                turn_count               = excluded.turn_count,
                uncompressed_bytes       = excluded.uncompressed_bytes,
                compressed_bytes         = excluded.compressed_bytes,
                aead_alg                 = excluded.aead_alg,
                created_at               = excluded.created_at,
                updated_at               = excluded.updated_at,
                last_synced_at           = excluded.last_synced_at,
                content_hash             = excluded.content_hash,
                encrypted_summary_blob   = excluded.encrypted_summary_blob,
                encrypted_payload_blob   = excluded.encrypted_payload_blob
            "#,
        )
        .bind(&effective_session_id)
        .bind(session_kind)
        .bind(&req.provider)
        .bind(&req.profile_name)
        .bind(&account_email)
        .bind(&task_id)
        .bind(&req.provider_conversation_id)
        .bind(origin_kind)
        .bind(surface)
        .bind(in_agent_shell)
        .bind(incognito)
        .bind(&ahr_session_id)
        .bind(&ahr_path)
        .bind(req.payload.turns.len() as i64)
        .bind(uncompressed_bytes as i64)
        .bind(compressed_bytes as i64)
        .bind(req.cipher.as_str())
        .bind(schema_version as i64)
        .bind(&created_at)
        .bind(&updated_at)
        .bind(&now_str)
        .bind(&prepared.content_hash[..])
        .bind(&encrypted_summary_blob)
        .bind(&encrypted_payload_blob)
        .bind(account_key)
        .execute(&mut *conn)
        .await?;

        if let Some(source) = &req.source {
            self.store_source_capture(
                conn,
                &effective_session_id,
                &req.provider,
                req.cipher,
                source,
            )
            .await?;
        }

        if let (true, Some(conversation), Some(key)) =
            (syncs, req.provider_conversation_id.as_deref(), account_key)
        {
            sync::update_sync_after_write(
                conn,
                &self.scope,
                mode,
                &req.provider,
                conversation,
                &effective_session_id,
                key,
                had_source || req.source.is_some(),
                req.payload.turns.len(),
            )
            .await?;
        }

        Ok(SyncReadStored::Written {
            session_id: effective_session_id,
        })
    }

    /// Seal `source` into `chat_sessions.encrypted_source_blob` of an existing
    /// row, on the caller's connection (inside its transaction).
    ///
    /// The capture is compressed and encrypted exactly like the payload, with
    /// the conversation's own key, under [`source_capture_aad`].
    async fn store_source_capture(
        &self,
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
        provider: &str,
        cipher: ChatAeadCipher,
        source: &ChatSourceCapture,
    ) -> ChatHistoryResult<()> {
        let source_json = serde_json::to_vec(source)?;
        let dek = self.keys.conversation_dek(session_id);
        let aad = source_capture_aad(session_id, provider);
        let (blob, compressed_bytes) =
            compress_and_encrypt_bytes(cipher, &dek, &source_json, &aad)?;
        sqlx::query(
            "UPDATE chat_sessions SET encrypted_source_blob = ?, source_uncompressed_bytes = ?, \
             source_compressed_bytes = ? WHERE session_id = ?",
        )
        .bind(&blob)
        .bind(source_json.len() as i64)
        .bind(compressed_bytes as i64)
        .bind(session_id)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }

    /// Whether a session has a stored [`ChatSourceCapture`] (without
    /// decrypting it).
    pub async fn has_session_source(&self, session_id: &str) -> ChatHistoryResult<bool> {
        let row = sqlx::query(
            "SELECT CASE WHEN encrypted_source_blob IS NULL THEN 0 ELSE 1 END AS has_source \
             FROM chat_sessions WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some(row) => row.try_get::<i64, _>("has_source")? != 0,
            None => false,
        })
    }

    /// Decrypt the provider's raw payload stored for a session, if any.
    pub async fn get_session_source(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<ChatSourceCapture>> {
        let row = sqlx::query(
            "SELECT provider, encrypted_source_blob FROM chat_sessions WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let blob: Option<Vec<u8>> = row.try_get("encrypted_source_blob")?;
        let Some(blob) = blob else {
            return Ok(None);
        };
        let provider: String = row.try_get("provider")?;
        let dek = self.keys.conversation_dek(session_id);
        let aad = source_capture_aad(session_id, &provider);
        let bytes = decrypt_and_decompress_bytes(&dek, &blob, &aad)?;
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    /// Stored sizes per provider: conversation payloads and source captures,
    /// uncompressed and as stored (compressed and sealed).
    pub async fn storage_totals(&self) -> ChatHistoryResult<Vec<ChatStorageTotals>> {
        let rows = sqlx::query(
            "SELECT provider, COUNT(*) AS sessions, \
                    COALESCE(SUM(uncompressed_bytes), 0) AS payload_uncompressed, \
                    COALESCE(SUM(compressed_bytes), 0) AS payload_compressed, \
                    COALESCE(SUM(CASE WHEN encrypted_source_blob IS NULL THEN 0 ELSE 1 END), 0) AS with_source, \
                    COALESCE(SUM(source_uncompressed_bytes), 0) AS source_uncompressed, \
                    COALESCE(SUM(source_compressed_bytes), 0) AS source_compressed \
             FROM chat_sessions GROUP BY provider ORDER BY provider",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let get = |name: &str| -> ChatHistoryResult<u64> {
                let value: i64 = row.try_get(name)?;
                Ok(value.max(0) as u64)
            };
            out.push(ChatStorageTotals {
                provider: row.try_get("provider")?,
                sessions: get("sessions")?,
                payload_uncompressed_bytes: get("payload_uncompressed")?,
                payload_compressed_bytes: get("payload_compressed")?,
                sessions_with_source: get("with_source")?,
                source_uncompressed_bytes: get("source_uncompressed")?,
                source_compressed_bytes: get("source_compressed")?,
            });
        }
        Ok(out)
    }

    /// Retrieve, authenticate, decrypt, and `zstd`-decompress a stored chat session by ID.
    ///
    /// An id the duplicate merge retired resolves to the session it was
    /// merged into (`chat_session_aliases`, `specs/Chat-History-Sync-State.md`
    /// §6.3); the returned session carries the surviving id.
    pub async fn get_session(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        if let Some(session) = self.get_session_exact(session_id).await? {
            return Ok(Some(session));
        }
        match self.resolve_session_alias(session_id).await? {
            Some(target) if target != session_id => self.get_session_exact(&target).await,
            _ => Ok(None),
        }
    }

    async fn get_session_exact(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        let row = sqlx::query(
            r#"
            SELECT session_id, session_kind, provider, profile_name, account_email, task_id,
                   provider_conversation_id, origin_kind, surface, in_agent_shell, incognito,
                   ahr_session_id, ahr_path, turn_count,
                   uncompressed_bytes, compressed_bytes, aead_alg, schema_version,
                   created_at, updated_at, account_key,
                   encrypted_summary_blob, encrypted_payload_blob
            FROM chat_sessions
            WHERE session_id = ?
            "#,
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;

        let Some(row) = row else {
            return Ok(None);
        };

        Ok(Some(self.decrypt_session_row(&row)?))
    }

    /// List and decrypt sessions stored in the unified encrypted database,
    /// filtered by [`SessionKindFilter`], [`ChatOriginFilter`], and optional `provider`.
    pub async fn list_sessions(
        &self,
        kind_filter: SessionKindFilter,
        origin_filter: ChatOriginFilter,
        provider: Option<&str>,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        self.list_sessions_filtered(kind_filter, origin_filter, provider, None, limit)
            .await
    }

    /// List and decrypt sessions stored in the unified encrypted database,
    /// filtered by [`SessionKindFilter`], [`ChatOriginFilter`], optional `provider`,
    /// and optional `profile_name`.
    pub async fn list_sessions_filtered(
        &self,
        kind_filter: SessionKindFilter,
        origin_filter: ChatOriginFilter,
        provider: Option<&str>,
        profile_name: Option<&str>,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        let fetch_limit = listing_fetch_limit(limit);
        let rows = sqlx::query(
            r#"
            SELECT session_id, session_kind, provider, profile_name, account_email, task_id,
                   provider_conversation_id, origin_kind, surface, in_agent_shell, incognito,
                   ahr_session_id, ahr_path, turn_count,
                   uncompressed_bytes, compressed_bytes, aead_alg, schema_version,
                   created_at, updated_at, account_key,
                   encrypted_summary_blob, encrypted_payload_blob
            FROM chat_sessions
            ORDER BY updated_at DESC
            LIMIT ?
            "#,
        )
        .bind(fetch_limit)
        .fetch_all(&self.pool)
        .await?;

        let sessions = rows.iter().filter_map(|row| self.decrypt_session_row(row).ok());
        Ok(select_listed(
            sessions,
            &ListingFilter {
                kind: kind_filter,
                origin: origin_filter,
                provider,
                profile_name,
            },
            limit,
        ))
    }

    fn decrypt_session_row(
        &self,
        row: &sqlx::any::AnyRow,
    ) -> ChatHistoryResult<DecryptedChatSession> {
        let (columns, summary, payload) = self.decrypt_session_parts(row)?;
        Ok(columns.into_session(summary, payload))
    }

    /// A row's plaintext columns and its decrypted summary and payload, the
    /// payload as it was written (without the column values
    /// [`SessionColumns::into_session`] adds to its metadata).
    pub(crate) fn decrypt_session_parts(
        &self,
        row: &sqlx::any::AnyRow,
    ) -> ChatHistoryResult<(SessionColumns, ChatSessionSummary, ChatConversationPayload)> {
        let columns = SessionColumns::from_row(row)?;
        let encrypted_summary_blob: Vec<u8> = row.try_get("encrypted_summary_blob")?;
        let encrypted_payload_blob: Vec<u8> = row.try_get("encrypted_payload_blob")?;
        // Refuse an unknown cipher before decrypting, as before.
        columns.cipher()?;

        let dek = self.keys.conversation_dek(&columns.session_id);
        let aad_columns = columns.aad_columns()?;
        let summary_bytes =
            open_session_blob(&dek, &encrypted_summary_blob, "summary", &aad_columns)?;
        let payload_bytes =
            open_session_blob(&dek, &encrypted_payload_blob, "payload", &aad_columns)?;

        let summary: ChatSessionSummary = serde_json::from_slice(&summary_bytes)?;
        let payload: ChatConversationPayload = serde_json::from_slice(&payload_bytes)?;
        Ok((columns, summary, payload))
    }

    /// Search the chat database: the candidates are the most recently
    /// updated sessions (at most [`crate::history::MAX_SEARCH_CANDIDATES`]),
    /// decrypted and `zstd`-decompressed in memory; exact token/substring
    /// presence is verified on each, verified hits are scored with BM25 and a
    /// $3\times$ title boost, and a contextual snippet is extracted.
    ///
    /// The store keeps no search index (SDS30, SDS-AREQ13): it serves
    /// in-memory databases only, while file-backed history is searched by
    /// FTS5 (`crate::history::Fts5HistoryStore`).
    pub async fn search(&self, query: &ChatSearchQuery) -> ChatHistoryResult<Vec<ChatSearchHit>> {
        self.search_unified(query, SessionKindFilter::All).await
    }

    /// [`Self::search`] across coding sessions, chat sessions, or both,
    /// according to `kind_filter` ([`SessionKindFilter`]).
    pub async fn search_unified(
        &self,
        query: &ChatSearchQuery,
        kind_filter: SessionKindFilter,
    ) -> ChatHistoryResult<Vec<ChatSearchHit>> {
        let Some(probes) = SearchProbes::of(&query.query) else {
            return Ok(Vec::new());
        };
        if !probes.has_terms() {
            return Ok(Vec::new());
        }
        let mut session_ids = self.newest_session_ids().await?;
        // `SearchProbes::rank` takes its candidates in session-id order.
        session_ids.sort();
        let mut candidates = Vec::with_capacity(session_ids.len());
        for session_id in &session_ids {
            if let Some(session) = self.get_session(session_id).await? {
                candidates.push(session);
            }
        }
        // Verification on the decrypted payloads decides the hits.
        Ok(probes.rank(candidates, query, kind_filter))
    }

    /// The ids of the most recently updated sessions, newest first (ties by
    /// id), at most [`crate::history::MAX_SEARCH_CANDIDATES`]: the candidates
    /// of a search over this index-free store.
    pub(crate) async fn newest_session_ids(&self) -> ChatHistoryResult<Vec<String>> {
        let limit = i64::try_from(crate::history::MAX_SEARCH_CANDIDATES).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT session_id FROM chat_sessions \
             ORDER BY updated_at DESC, session_id ASC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(ChatHistoryError::from))
            .collect()
    }

    /// SDS8: the plaintext classification columns of every session (no
    /// content), the most recently updated first: id, kind, provider,
    /// account, profile and last update. The history store classifies
    /// sessions into sources with them before it decrypts any, and counts the
    /// sources summary from them.
    pub(crate) async fn session_index_rows(&self) -> ChatHistoryResult<Vec<SessionIndexRow>> {
        let rows = sqlx::query(
            "SELECT session_id, session_kind, provider, profile_name, account_email, task_id, \
                    updated_at \
             FROM chat_sessions ORDER BY updated_at DESC, session_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(SessionIndexRow {
                session_id: row.try_get("session_id")?,
                session_kind: row.try_get::<Option<String>, _>("session_kind").ok().flatten(),
                provider: row.try_get("provider")?,
                profile_name: row.try_get("profile_name")?,
                account_email: row.try_get::<Option<String>, _>("account_email").ok().flatten(),
                task_id: row.try_get::<Option<String>, _>("task_id").ok().flatten(),
                updated_at: row.try_get("updated_at")?,
            });
        }
        Ok(out)
    }

    /// SDS8: the database pool, for the history store's own tables
    /// (`crate::history`).
    pub(crate) fn pool(&self) -> &AnyPool {
        &self.pool
    }

    /// The number of sessions a search covers. It writes nothing: this store
    /// keeps no search snapshot (SDS30), and answers as the FTS5 store does.
    pub async fn save_fts_snapshot(&self, _snapshot_id: &str) -> ChatHistoryResult<usize> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM chat_sessions")
            .fetch_one(&self.pool)
            .await?;
        Ok(usize::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0))
    }

    // =======================================================================
    // Backfill Cursor Persistence (`chat_backfill_cursors`)
    // =======================================================================

    /// Load the durable backfill cursor for `(provider, profile_name)`.
    pub async fn get_backfill_cursor(
        &self,
        provider: &str,
        profile_name: &str,
    ) -> ChatHistoryResult<Option<BackfillCursor>> {
        let mut conn = self.pool.acquire().await?;
        get_backfill_cursor_in(&mut conn, &self.scope, provider, profile_name).await
    }

    /// Record a successful backfill sweep batch for `(provider, profile_name)`.
    pub async fn record_backfill_sweep_success(
        &self,
        provider: &str,
        profile_name: &str,
        plan: &BackfillSweepPlan,
        synced_count_in_batch: u64,
        interval_secs: u64,
        now: DateTime<Utc>,
    ) -> ChatHistoryResult<BackfillCursor> {
        let existing = self.get_backfill_cursor(provider, profile_name).await?;
        let prev_total = existing.as_ref().map(|c| c.total_synced_conversations).unwrap_or(0);
        let new_total = prev_total + synced_count_in_batch;
        let now_str = now.to_rfc3339();
        let next_str = (now + Duration::seconds(interval_secs as i64)).to_rfc3339();

        sqlx::query(
            r#"
            INSERT INTO chat_backfill_cursors (
                provider, profile_name, high_watermark_conv_id, oldest_backfilled_conv_id,
                backfill_complete, total_synced_conversations, consecutive_failures,
                last_error, last_sync_started_at, last_sync_completed_at, next_eligible_sync_at,
                org_id, owner_user_id
            ) VALUES (?, ?, ?, ?, ?, ?, 0, NULL, ?, ?, ?, ?, ?)
            ON CONFLICT(provider, profile_name) DO UPDATE SET
                high_watermark_conv_id     = excluded.high_watermark_conv_id,
                oldest_backfilled_conv_id  = excluded.oldest_backfilled_conv_id,
                backfill_complete          = excluded.backfill_complete,
                total_synced_conversations = excluded.total_synced_conversations,
                consecutive_failures       = 0,
                last_error                 = NULL,
                last_sync_started_at       = excluded.last_sync_started_at,
                last_sync_completed_at     = excluded.last_sync_completed_at,
                next_eligible_sync_at      = excluded.next_eligible_sync_at
            "#,
        )
        .bind(provider)
        .bind(profile_name)
        .bind(&plan.next_high_watermark_conv_id)
        .bind(&plan.next_oldest_backfilled_conv_id)
        .bind(i64::from(plan.marks_backfill_complete))
        .bind(new_total as i64)
        .bind(&now_str)
        .bind(&now_str)
        .bind(&next_str)
        .bind_scope(&self.scope)
        .execute(&self.pool)
        .await?;

        Ok(self
            .get_backfill_cursor(provider, profile_name)
            .await?
            .expect("cursor just upserted"))
    }

    /// Record a non-interactive authentication failure or transient error for
    /// `(provider, profile_name)` with exponential backoff.
    pub async fn record_backfill_failure(
        &self,
        provider: &str,
        profile_name: &str,
        error_message: &str,
        now: DateTime<Utc>,
    ) -> ChatHistoryResult<BackfillCursor> {
        let existing = self.get_backfill_cursor(provider, profile_name).await?;
        let failures =
            existing.as_ref().map(|c| c.consecutive_failures.saturating_add(1)).unwrap_or(1);
        let delay = BackfillSyncPlanner::backoff_delay_secs(failures);
        let now_str = now.to_rfc3339();
        let next_str = (now + Duration::seconds(delay)).to_rfc3339();

        sqlx::query(
            r#"
            INSERT INTO chat_backfill_cursors (
                provider, profile_name, high_watermark_conv_id, oldest_backfilled_conv_id,
                backfill_complete, total_synced_conversations, consecutive_failures,
                last_error, last_sync_started_at, last_sync_completed_at, next_eligible_sync_at,
                org_id, owner_user_id
            ) VALUES (?, ?, NULL, NULL, 0, 0, ?, ?, ?, NULL, ?, ?, ?)
            ON CONFLICT(provider, profile_name) DO UPDATE SET
                consecutive_failures  = excluded.consecutive_failures,
                last_error            = excluded.last_error,
                last_sync_started_at  = excluded.last_sync_started_at,
                next_eligible_sync_at = excluded.next_eligible_sync_at
            "#,
        )
        .bind(provider)
        .bind(profile_name)
        .bind(failures as i64)
        .bind(error_message)
        .bind(&now_str)
        .bind(&next_str)
        .bind_scope(&self.scope)
        .execute(&self.pool)
        .await?;

        Ok(self
            .get_backfill_cursor(provider, profile_name)
            .await?
            .expect("cursor just upserted"))
    }

    /// List all durable backfill cursors ordered by `(provider, profile_name)`.
    pub async fn list_backfill_cursors(&self) -> ChatHistoryResult<Vec<BackfillCursor>> {
        let mut conn = self.pool.acquire().await?;
        list_backfill_cursors_in(&mut conn, &self.scope).await
    }

    /// Provider conversation ids of every stored conversation of `provider`
    /// (any profile) that has a source capture: the conversations a resumed
    /// backfill sweep skips (§6.6 "Resuming"). Nothing is decrypted and there
    /// is no row limit; a page-scraped row (no capture) is not included, so
    /// it is read through the endpoint again.
    pub async fn captured_conversation_ids(
        &self,
        provider: &str,
    ) -> ChatHistoryResult<Vec<String>> {
        let rows = sqlx::query(
            "SELECT provider_conversation_id FROM chat_sessions \
             WHERE provider = ? AND provider_conversation_id IS NOT NULL \
             AND encrypted_source_blob IS NOT NULL \
             ORDER BY provider_conversation_id",
        )
        .bind(provider)
        .fetch_all(&self.pool)
        .await?;
        let mut ids = Vec::with_capacity(rows.len());
        for row in rows {
            ids.push(row.try_get::<String, _>("provider_conversation_id")?);
        }
        ids.dedup();
        Ok(ids)
    }

    /// The last sweep's [`BackfillSweepState`] for `(provider, profile_name)`;
    /// the default (nothing recorded) when there is no cursor row.
    pub async fn get_backfill_sweep_state(
        &self,
        provider: &str,
        profile_name: &str,
    ) -> ChatHistoryResult<BackfillSweepState> {
        let mut conn = self.pool.acquire().await?;
        get_backfill_sweep_state_in(&mut conn, &self.scope, provider, profile_name).await
    }

    /// Record how a sweep of `(provider, profile_name)` ended, replacing the
    /// previous [`BackfillSweepState`] and leaving the cursor columns as they
    /// are. The caller decides `throttled_until`: the new window for a
    /// throttled sweep, `None` to clear it.
    pub async fn record_backfill_sweep_outcome(
        &self,
        provider: &str,
        profile_name: &str,
        state: &BackfillSweepState,
    ) -> ChatHistoryResult<()> {
        let mut conn = self.pool.acquire().await?;
        record_backfill_sweep_outcome_in(&mut conn, &self.scope, provider, profile_name, state)
            .await
    }
}

// The backfill cursors' statements of the methods above, on a connection of
// either backend (`sync::state_sql`; a single-owner hub's PostgreSQL content
// store runs them too, HSS6).

/// The cursor columns [`backfill_cursor_of_row`] reads.
const BACKFILL_CURSOR_COLUMNS: &str = "provider, profile_name, high_watermark_conv_id, \
     oldest_backfilled_conv_id, backfill_complete, total_synced_conversations, \
     consecutive_failures, last_error, last_sync_started_at, last_sync_completed_at, \
     next_eligible_sync_at";

fn backfill_cursor_of_row(row: &sqlx::any::AnyRow) -> ChatHistoryResult<BackfillCursor> {
    Ok(BackfillCursor {
        provider: row.try_get("provider")?,
        profile_name: row.try_get("profile_name")?,
        high_watermark_conv_id: row.try_get("high_watermark_conv_id")?,
        oldest_backfilled_conv_id: row.try_get("oldest_backfilled_conv_id")?,
        backfill_complete: row.try_get::<i64, _>("backfill_complete")? != 0,
        total_synced_conversations: row.try_get::<i64, _>("total_synced_conversations")? as u64,
        consecutive_failures: row.try_get::<i64, _>("consecutive_failures")? as u32,
        last_error: row.try_get("last_error")?,
        last_sync_started_at: row.try_get("last_sync_started_at")?,
        last_sync_completed_at: row.try_get("last_sync_completed_at")?,
        next_eligible_sync_at: row.try_get("next_eligible_sync_at")?,
    })
}

pub(crate) async fn get_backfill_cursor_in(
    conn: &mut sqlx::AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    profile_name: &str,
) -> ChatHistoryResult<Option<BackfillCursor>> {
    let row = sqlx::query(&sync::state_sql(
        conn,
        &format!(
            "SELECT {BACKFILL_CURSOR_COLUMNS} FROM chat_backfill_cursors \
             WHERE provider = ? AND profile_name = ? AND org_id = ? AND owner_user_id = ?"
        ),
    ))
    .bind(provider)
    .bind(profile_name)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(backfill_cursor_of_row).transpose()
}

/// Every cursor of the scope, by provider and profile (in byte order on
/// both backends).
pub(crate) async fn list_backfill_cursors_in(
    conn: &mut sqlx::AnyConnection,
    scope: &HistoryScope,
) -> ChatHistoryResult<Vec<BackfillCursor>> {
    let rows = sqlx::query(&sync::state_sql(
        conn,
        &format!(
            "SELECT {BACKFILL_CURSOR_COLUMNS} FROM chat_backfill_cursors \
             WHERE org_id = ? AND owner_user_id = ?"
        ),
    ))
    .bind_scope(scope)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = rows.iter().map(backfill_cursor_of_row).collect::<ChatHistoryResult<Vec<_>>>()?;
    out.sort_by(|a, b| (&a.provider, &a.profile_name).cmp(&(&b.provider, &b.profile_name)));
    Ok(out)
}

pub(crate) async fn get_backfill_sweep_state_in(
    conn: &mut sqlx::AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    profile_name: &str,
) -> ChatHistoryResult<BackfillSweepState> {
    let row = sqlx::query(&sync::state_sql(
        conn,
        "SELECT throttled_until, last_outcome, deferred_count FROM chat_backfill_cursors \
         WHERE provider = ? AND profile_name = ? AND org_id = ? AND owner_user_id = ?",
    ))
    .bind(provider)
    .bind(profile_name)
    .bind_scope(scope)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(BackfillSweepState::default());
    };
    Ok(BackfillSweepState {
        throttled_until: row.try_get("throttled_until")?,
        last_outcome: row.try_get("last_outcome")?,
        deferred_count: u64::try_from(row.try_get::<i64, _>("deferred_count")?).unwrap_or(0),
    })
}

pub(crate) async fn record_backfill_sweep_outcome_in(
    conn: &mut sqlx::AnyConnection,
    scope: &HistoryScope,
    provider: &str,
    profile_name: &str,
    state: &BackfillSweepState,
) -> ChatHistoryResult<()> {
    sqlx::query(&sync::state_sql(
        conn,
        r#"
        INSERT INTO chat_backfill_cursors (
            provider, profile_name, throttled_until, last_outcome, deferred_count,
            org_id, owner_user_id
        ) VALUES (?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT(provider, profile_name) DO UPDATE SET
            throttled_until = excluded.throttled_until,
            last_outcome    = excluded.last_outcome,
            deferred_count  = excluded.deferred_count
        "#,
    ))
    .bind(provider)
    .bind(profile_name)
    .bind(&state.throttled_until)
    .bind(&state.last_outcome)
    .bind(i64::try_from(state.deferred_count).unwrap_or(i64::MAX))
    .bind_scope(scope)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// ===========================================================================
// BM25 Scoring & Contextual Snippet Extraction
// ===========================================================================

fn rank_decrypted_candidates(
    candidates: &[DecryptedChatSession],
    query_words: &[String],
    query_lower: &str,
    limit: usize,
) -> Vec<ChatSearchHit> {
    const K1: f64 = 1.2;
    const B: f64 = 0.75;
    const TITLE_BOOST: f64 = 3.0;

    let doc_count = candidates.len() as f64;
    let mut doc_tokenized: Vec<(Vec<String>, Vec<String>)> = Vec::with_capacity(candidates.len());
    let mut total_len = 0usize;

    for session in candidates {
        let title_tokens = tokenize_words(&session.payload.title);
        let mut body_tokens = Vec::new();
        for turn in &session.payload.turns {
            body_tokens.extend(tokenize_words(&turn.content));
        }
        total_len += title_tokens.len() + body_tokens.len();
        doc_tokenized.push((title_tokens, body_tokens));
    }

    let avg_dl = if candidates.is_empty() {
        1.0
    } else {
        (total_len as f64 / doc_count).max(1.0)
    };

    // Document frequency per query word across candidates.
    let mut df_map: BTreeMap<&str, usize> = BTreeMap::new();
    for qw in query_words {
        let mut df = 0usize;
        for (title_toks, body_toks) in &doc_tokenized {
            if title_toks.iter().any(|t| t == qw) || body_toks.iter().any(|t| t == qw) {
                df += 1;
            }
        }
        df_map.insert(qw.as_str(), df);
    }

    let mut hits = Vec::new();

    for (idx, session) in candidates.iter().enumerate() {
        let (ref title_toks, ref body_toks) = doc_tokenized[idx];
        let title_lower = session.payload.title.to_lowercase();

        // Exact verification step: ensure every query word (or raw substring)
        // genuinely appears in the decrypted title or turns (eliminating any
        // trigram collision false positives).
        let phrase_in_title = title_lower.contains(query_lower);
        let mut matched = turn_with_query(session, query_words, query_lower, &title_lower);

        if !phrase_in_title && matched.is_none() {
            // Check whether all query words appear across the union of title + all turns.
            let all_present = !query_words.is_empty()
                && query_words.iter().all(|qw| {
                    title_toks.iter().any(|t| t == qw)
                        || body_toks.iter().any(|t| t == qw)
                        || title_lower.contains(qw.as_str())
                        || session
                            .payload
                            .turns
                            .iter()
                            .any(|turn| turn.content.to_lowercase().contains(qw.as_str()))
                });
            if !all_present {
                continue;
            }
            matched = turn_with_any_word(session, query_words);
        }

        // Compute BM25 score across query words + exact substring bonus.
        let dl = (title_toks.len() + body_toks.len()).max(1) as f64;
        let mut score = 0.0;

        for qw in query_words {
            let df = *df_map.get(qw.as_str()).unwrap_or(&1) as f64;
            let idf = ((doc_count - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.1);

            let title_tf = title_toks.iter().filter(|t| *t == qw).count() as f64;
            let body_tf = body_toks.iter().filter(|t| *t == qw).count() as f64;
            let weighted_tf = title_tf * TITLE_BOOST + body_tf;

            if weighted_tf > 0.0 {
                let tf_norm =
                    (weighted_tf * (K1 + 1.0)) / (weighted_tf + K1 * (1.0 - B + B * (dl / avg_dl)));
                score += idf * tf_norm;
            } else {
                // Substring match inside a larger token.
                score += idf * 0.5;
            }
        }

        if phrase_in_title {
            score += 2.0;
        }

        hits.push(search_hit(
            session,
            matched,
            query_words,
            query_lower,
            score,
        ));
    }

    hits.sort_by(|a, b| {
        b.bm25_score
            .partial_cmp(&a.bm25_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                parse_chat_timestamp(&b.updated_at).cmp(&parse_chat_timestamp(&a.updated_at))
            })
    });
    hits.truncate(limit.max(1));
    hits
}

/// The first turn of `session` that holds the query: its whole text, or
/// every query word (each in the title or in the turn).
fn turn_with_query<'a>(
    session: &'a DecryptedChatSession,
    query_words: &[String],
    query_lower: &str,
    title_lower: &str,
) -> Option<&'a ChatTurn> {
    session.payload.turns.iter().find(|turn| {
        let turn_lower = turn.content.to_lowercase();
        let matches_all_words = if query_words.is_empty() {
            turn_lower.contains(query_lower)
        } else {
            query_words
                .iter()
                .all(|w| title_lower.contains(w.as_str()) || turn_lower.contains(w.as_str()))
        };
        turn_lower.contains(query_lower) || matches_all_words
    })
}

/// The first turn of `session` that holds any query word.
fn turn_with_any_word<'a>(
    session: &'a DecryptedChatSession,
    query_words: &[String],
) -> Option<&'a ChatTurn> {
    session.payload.turns.iter().find(|turn| {
        let turn_lower = turn.content.to_lowercase();
        query_words.iter().any(|qw| turn_lower.contains(qw.as_str()))
    })
}

/// The hit of `session` with `score`, its snippet from `matched` (around
/// the first query word, or the query) or else the session's preview.
fn search_hit(
    session: &DecryptedChatSession,
    matched: Option<&ChatTurn>,
    query_words: &[String],
    query_lower: &str,
    score: f64,
) -> ChatSearchHit {
    let needle = query_words.first().map(String::as_str).unwrap_or(query_lower);
    let snippet = matched
        .map(|turn| extract_snippet(&turn.content, needle, 140))
        .unwrap_or_else(|| session.summary.preview_snippet.clone());
    ChatSearchHit {
        session_id: session.session_id.clone(),
        provider: session.provider.clone(),
        profile_name: session.profile_name.clone(),
        provider_conversation_id: session.provider_conversation_id.clone(),
        origin: session.origin.clone(),
        title: session.payload.title.clone(),
        snippet,
        matched_turn_index: matched.map(|turn| turn.turn_index),
        bm25_score: score,
        updated_at: session.updated_at.clone(),
    }
}

/// The hit of `session`, a record the segment index found and scored
/// (`Fts5HistoryStore::index_scores`). Its turn is the first turn holding
/// the whole query, else the first holding every query word, else the first
/// holding any; with none (the words are in the title only, or the index
/// matched a stemmed form) the snippet is the session's preview. Unlike the
/// decrypted ranker's [`turn_with_query`], a word in the title does not make
/// a turn without it the match, so the snippet shows the word.
pub(crate) fn index_search_hit(
    session: &DecryptedChatSession,
    probes: &SearchProbes,
    score: f64,
) -> ChatSearchHit {
    let turns: Vec<(&ChatTurn, String)> = session
        .payload
        .turns
        .iter()
        .map(|turn| (turn, turn.content.to_lowercase()))
        .collect();
    let words = &probes.query_words;
    let matched = turns
        .iter()
        .find(|(_, lower)| lower.contains(probes.query_lower.as_str()))
        .or_else(|| {
            (!words.is_empty()).then_some(()).and_then(|()| {
                turns.iter().find(|(_, lower)| words.iter().all(|w| lower.contains(w.as_str())))
            })
        })
        .or_else(|| {
            turns.iter().find(|(_, lower)| words.iter().any(|w| lower.contains(w.as_str())))
        })
        .map(|(turn, _)| *turn);
    search_hit(session, matched, words, &probes.query_lower, score)
}

/// Add one query word's scores to the running total of a search: a record
/// keeps its sum only when it holds every word so far (`total`, `None`
/// before the first word), and gains the word's score.
pub(crate) fn add_word_scores<K: Ord>(
    total: Option<BTreeMap<K, f64>>,
    mut scores: BTreeMap<K, f64>,
) -> BTreeMap<K, f64> {
    match total {
        None => scores,
        Some(previous) => previous
            .into_iter()
            .filter_map(|(key, sum)| scores.remove(&key).map(|score| (key, sum + score)))
            .collect(),
    }
}

/// [`SearchProbes::rank_by_index_rule`] over `sessions`, already filtered:
/// the index rule (SDS-AREQ17, `specs/Encrypted-Chat-History-Database.md`
/// § "One ranking for chat-history and coding-session search") computed over
/// an in-memory FTS5 index of them with the SQLite store's rows: each
/// session's segments, rendered as the segment tables render them (a word
/// row per text class of a segment, a trigram row per segment), with the
/// same tokenizers, title weight and class weights. Each word must be a stemmed word of some row
/// or, of three or more characters, a substring at half weight; a session's
/// score is the sum over the words of its best row's `bm25()`. Only the
/// statistics differ from the SQLite store's (these sessions' rows, not the
/// whole store's). Ordered and limited as the SQLite store orders them.
pub(crate) async fn rank_by_index_rule_in_memory(
    sessions: &[DecryptedChatSession],
    probes: &SearchProbes,
    limit: usize,
) -> ChatHistoryResult<Vec<ChatSearchHit>> {
    use sqlx::{ConnectOptions as _, Connection as _};
    use std::str::FromStr as _;

    use crate::history::HistoryIndexFeatures;
    use crate::history::fts_segments::{SUBSTRING_SCORE_WEIGHT, TITLE_BM25_WEIGHT};
    use crate::history::query::fts_string;
    use crate::history::segments::{TextClass, all_ranges, render_segment, render_segment_words};

    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let features = HistoryIndexFeatures::default();
    // A private in-memory database, gone when the connection closes.
    let mut conn = sqlx::sqlite::SqliteConnectOptions::from_str("sqlite::memory:")?
        .connect()
        .await?;
    for statement in [
        "PRAGMA temp_store = MEMORY",
        "CREATE VIRTUAL TABLE words USING fts5(title, body, parts, \
         tokenize = 'porter unicode61 remove_diacritics 2')",
        "CREATE VIRTUAL TABLE subs USING fts5(title, body, tokenize = 'trigram')",
    ] {
        sqlx::query(statement).execute(&mut conn).await?;
    }
    // Each table's rowid indexes the session its row belongs to, with the
    // row's class weight (`TextClass::weight`; the trigram table has no
    // classes and weighs as authored text).
    let mut word_rows: Vec<(usize, f64)> = Vec::new();
    let mut sub_rows: Vec<(usize, f64)> = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let payload = &session.payload;
        let kinds = session_index::payload_turn_kinds(payload);
        for range in all_ranges(&payload.turns) {
            for (class, text) in
                render_segment_words(&payload.title, &payload.turns, &kinds, range, features)
            {
                sqlx::query("INSERT INTO words (rowid, title, body, parts) VALUES (?, ?, ?, ?)")
                    .bind(i64::try_from(word_rows.len()).unwrap_or(i64::MAX))
                    .bind(&text.title)
                    .bind(&text.body)
                    .bind(&text.parts)
                    .execute(&mut conn)
                    .await?;
                word_rows.push((index, class.weight()));
            }
            let text = render_segment(&payload.title, &payload.turns, range, features);
            sqlx::query("INSERT INTO subs (rowid, title, body) VALUES (?, ?, ?)")
                .bind(i64::try_from(sub_rows.len()).unwrap_or(i64::MAX))
                .bind(&text.title)
                .bind(&text.body)
                .execute(&mut conn)
                .await?;
            sub_rows.push((index, TextClass::Authored.weight()));
        }
    }
    // A session's best score for `term` over its rows of `table`.
    let mut scores_of = async |table: &str, term: &str, weight: f64| {
        let rows_of = if table == "words" {
            &word_rows
        } else {
            &sub_rows
        };
        let mut out: BTreeMap<usize, f64> = BTreeMap::new();
        let rows = sqlx::query(&format!(
            "SELECT rowid, bm25({table}, {TITLE_BM25_WEIGHT:.1}, 1.0, 1.0) AS rank FROM {table} \
             WHERE {table} MATCH ?"
        ))
        .bind(fts_string(term))
        .fetch_all(&mut conn)
        .await?;
        for row in &rows {
            let rowid: i64 = row.try_get("rowid")?;
            let rank: f64 = row.try_get("rank")?;
            let Some(&(session, class_weight)) =
                usize::try_from(rowid).ok().and_then(|row| rows_of.get(row))
            else {
                continue;
            };
            let score = -rank * class_weight * weight;
            out.entry(session).and_modify(|kept| *kept = kept.max(score)).or_insert(score);
        }
        ChatHistoryResult::Ok(out)
    };
    let substring_term = |term: &str| term.chars().count() >= 3;
    let scores = if probes.query_words.is_empty() {
        let whole = probes.query_lower.trim().to_string();
        if substring_term(&whole) {
            scores_of("subs", &whole, SUBSTRING_SCORE_WEIGHT).await?
        } else {
            BTreeMap::new()
        }
    } else {
        let mut total = None;
        for word in &probes.query_words {
            let mut scores = scores_of("words", word, 1.0).await?;
            if substring_term(word) {
                for (index, score) in scores_of("subs", word, SUBSTRING_SCORE_WEIGHT).await? {
                    scores.entry(index).or_insert(score);
                }
            }
            let summed = add_word_scores(total, scores);
            let empty = summed.is_empty();
            total = Some(summed);
            if empty {
                break;
            }
        }
        total.unwrap_or_default()
    };
    let _ = conn.close().await;
    let mut ranked: Vec<(usize, IndexRanked)> = scores
        .into_iter()
        .filter_map(|(index, score)| {
            sessions.get(index).map(|session| {
                (
                    index,
                    IndexRanked {
                        session_id: session.session_id.clone(),
                        score,
                        updated_at: session.updated_at.clone(),
                    },
                )
            })
        })
        .collect();
    ranked.sort_by(|a, b| index_ranked_order(&a.1, &b.1));
    Ok(ranked
        .into_iter()
        .take(limit.max(1))
        .map(|(index, ranked)| index_search_hit(&sessions[index], probes, ranked.score))
        .collect())
}

/// A record the segment index scored, as the ranking orders it.
#[derive(Debug, Clone)]
pub(crate) struct IndexRanked {
    pub(crate) session_id: String,
    pub(crate) score: f64,
    pub(crate) updated_at: String,
}

/// Order `ranked` as a search returns its hits: the highest score first,
/// ties to the most recently updated record, then the id.
pub(crate) fn order_index_ranked(ranked: &mut [IndexRanked]) {
    ranked.sort_by(index_ranked_order);
}

/// The ranking's order of two scored records ([`order_index_ranked`]).
fn index_ranked_order(a: &IndexRanked, b: &IndexRanked) -> std::cmp::Ordering {
    b.score
        .total_cmp(&a.score)
        .then_with(|| parse_chat_timestamp(&b.updated_at).cmp(&parse_chat_timestamp(&a.updated_at)))
        .then_with(|| a.session_id.cmp(&b.session_id))
}

/// Whether a search's filters admit the record with `columns`, read from its
/// plaintext columns alone, as [`SearchProbes::rank`] admits a decrypted
/// session: its kind, its origin (a chat only), its provider, and its
/// profile or account e-mail (an empty filter value matches only itself).
pub(crate) fn search_admits(
    columns: &SessionColumns,
    query: &ChatSearchQuery,
    kind_filter: SessionKindFilter,
) -> bool {
    let kind = match columns.session_kind.as_deref() {
        Some(kind) => SessionKind::parse(kind),
        None if columns.provider == "coding"
            || columns.task_id.as_deref().is_some_and(|id| !id.is_empty()) =>
        {
            SessionKind::Coding
        }
        None => SessionKind::Chat,
    };
    if !kind_filter.matches(kind) {
        return false;
    }
    if kind == SessionKind::Chat {
        let agent_ask = columns.origin_kind == "agent_ask";
        match query.origin_filter {
            ChatOriginFilter::HumanOnly if agent_ask => return false,
            ChatOriginFilter::AgentAskOnly if !agent_ask => return false,
            _ => {}
        }
    }
    let email = columns.account_email.as_deref().filter(|email| !email.is_empty());
    query.provider.as_ref().is_none_or(|provider| &columns.provider == provider)
        && query.profile_name.as_ref().is_none_or(|profile| {
            &columns.profile_name == profile || email == Some(profile.as_str())
        })
}

/// The plaintext classification columns of one stored session (SDS8: the
/// history sources summary reads these without decrypting content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionIndexRow {
    pub session_id: String,
    pub session_kind: Option<String>,
    pub provider: String,
    pub profile_name: String,
    pub account_email: Option<String>,
    pub task_id: Option<String>,
    pub updated_at: String,
}

/// Order sessions by last activity, newest first.
///
/// Rows written before timestamps were stored canonically can mix `Z`,
/// `+00:00` and different fractional precisions, so this compares parsed
/// instants rather than strings. Rows whose `updated_at` does not parse sort
/// last; ties fall back to `created_at` and then `session_id` so the order is
/// deterministic.
pub fn sort_sessions_newest_first(sessions: &mut [DecryptedChatSession]) {
    sessions.sort_by(|a, b| {
        let key = |s: &DecryptedChatSession| {
            (
                parse_chat_timestamp(&s.updated_at),
                parse_chat_timestamp(&s.created_at),
            )
        };
        key(b).cmp(&key(a)).then_with(|| a.session_id.cmp(&b.session_id))
    });
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn extract_snippet(text: &str, needle_lower: &str, window_chars: usize) -> String {
    let text_lower = text.to_lowercase();
    let Some(byte_pos) = text_lower.find(needle_lower) else {
        return truncate_chars(text, window_chars);
    };

    let char_pos = text_lower[..byte_pos].chars().count();
    let chars: Vec<char> = text.chars().collect();
    let half = window_chars / 2;
    let start = char_pos.saturating_sub(half);
    let end = (start + window_chars).min(chars.len());

    let mut snippet = String::new();
    if start > 0 {
        snippet.push('…');
    }
    snippet.extend(&chars[start..end]);
    if end < chars.len() {
        snippet.push('…');
    }
    snippet
}

/// The upsert request that indexes a coding session
/// ([`EncryptedChatHistoryStore::index_coding_session`]); shared with the SDS3
/// chat-session store so both write the same row.
pub(crate) fn coding_session_request(input: &CodingSessionIndexInput) -> UpsertChatSessionRequest {
    let mut extra_metadata = BTreeMap::new();
    extra_metadata.insert("session_kind".to_string(), "coding".to_string());
    if let Some(ref task_id) = input.task_id {
        extra_metadata.insert("task_id".to_string(), task_id.clone());
    }
    if let Some(ref working_dir) = input.working_dir {
        extra_metadata.insert("working_dir".to_string(), working_dir.clone());
    }
    if let Some(ref ahr_path) = input.ahr_path {
        extra_metadata.insert("ahr_path".to_string(), ahr_path.clone());
    }

    UpsertChatSessionRequest {
        session_id: input.session_id.clone(),
        provider: input.agent_name.clone(),
        profile_name: "coding".to_string(),
        provider_conversation_id: Some(format!("coding:{}", input.session_id)),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Cli,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        source: None,
        account: None,
        created_at: input.created_at.clone(),
        updated_at: input.updated_at.clone(),
        payload: ChatConversationPayload {
            title: input.title.clone(),
            provider_url: None,
            model: input.model.clone(),
            turns: input.turns.clone(),
            extra_metadata,
        },
    }
}

/// The plaintext columns of one stored chat or coding session, as both
/// chat-session stores keep them: the SDS8 store in `daemon.sqlite`'s
/// `chat_sessions`, the SDS3 store in `history.sqlite`'s
/// (`crate::history::sessions`). A session is assembled from them and its
/// summary and payload by [`Self::into_session`], the one place both stores
/// build a [`DecryptedChatSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionColumns {
    pub(crate) session_id: String,
    pub(crate) session_kind: Option<String>,
    pub(crate) provider: String,
    pub(crate) profile_name: String,
    pub(crate) account_email: Option<String>,
    pub(crate) account_key: Option<String>,
    pub(crate) task_id: Option<String>,
    pub(crate) provider_conversation_id: Option<String>,
    pub(crate) origin_kind: String,
    pub(crate) surface: String,
    pub(crate) in_agent_shell: i64,
    pub(crate) incognito: i64,
    pub(crate) ahr_session_id: Option<String>,
    pub(crate) ahr_path: Option<String>,
    pub(crate) turn_count: i64,
    pub(crate) uncompressed_bytes: i64,
    pub(crate) compressed_bytes: i64,
    pub(crate) aead_alg: String,
    pub(crate) schema_version: i64,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
}

impl SessionColumns {
    /// Read the columns from a row that selected them by name.
    pub(crate) fn from_row(row: &sqlx::any::AnyRow) -> ChatHistoryResult<Self> {
        Ok(Self {
            session_id: row.try_get("session_id")?,
            session_kind: row.try_get::<Option<String>, _>("session_kind").ok().flatten(),
            provider: row.try_get("provider")?,
            profile_name: row.try_get("profile_name")?,
            account_email: row.try_get::<Option<String>, _>("account_email").ok().flatten(),
            // HBR8: the session's account, and with it the label as the
            // session's account email (spec §4.1.3).
            account_key: row.try_get("account_key")?,
            task_id: row.try_get::<Option<String>, _>("task_id").ok().flatten(),
            provider_conversation_id: row.try_get("provider_conversation_id")?,
            origin_kind: row.try_get("origin_kind")?,
            surface: row.try_get("surface")?,
            in_agent_shell: row.try_get("in_agent_shell")?,
            incognito: row.try_get("incognito")?,
            ahr_session_id: row.try_get("ahr_session_id")?,
            ahr_path: row.try_get("ahr_path")?,
            turn_count: row.try_get("turn_count")?,
            uncompressed_bytes: row.try_get("uncompressed_bytes")?,
            compressed_bytes: row.try_get("compressed_bytes")?,
            aead_alg: row.try_get("aead_alg")?,
            schema_version: row.try_get("schema_version")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    /// The columns the AAD of the row's blobs binds. A row read without its
    /// `session_kind` column (which [`Self::from_row`] reads as `None`) is
    /// an error: the blobs cannot be authenticated against a kind the read
    /// did not see.
    pub(crate) fn aad_columns(&self) -> ChatHistoryResult<SessionAadColumns<'_>> {
        let session_kind = self.session_kind.as_deref().ok_or_else(|| {
            ChatHistoryError::InvalidArgument(format!(
                "session {} was read without its session_kind column",
                self.session_id
            ))
        })?;
        Ok(SessionAadColumns {
            session_id: &self.session_id,
            origin_kind: &self.origin_kind,
            session_kind,
            provider: &self.provider,
            schema_version: self.schema_version as u32,
        })
    }

    /// The cipher the row names; an unknown one is an error.
    pub(crate) fn cipher(&self) -> ChatHistoryResult<ChatAeadCipher> {
        ChatAeadCipher::parse(&self.aead_alg).ok_or_else(|| {
            ChatHistoryError::InvalidFraming(format!("unknown aead_alg '{}'", self.aead_alg))
        })
    }

    /// The session these columns describe, with `summary` and `payload`.
    ///
    /// The payload's metadata gains the `session_kind`, `account_email` and
    /// `task_id` columns where it does not name them itself, and a keyed
    /// session's account label is its `account_email` column.
    pub(crate) fn into_session(
        self,
        summary: ChatSessionSummary,
        mut payload: ChatConversationPayload,
    ) -> DecryptedChatSession {
        let origin = if self.origin_kind == "agent_ask" {
            ChatOrigin::AgentAsk {
                in_agent_shell: self.in_agent_shell != 0,
                incognito: self.incognito != 0,
                ahr_session_id: self.ahr_session_id,
                ahr_path: self.ahr_path,
            }
        } else {
            let surface = ChatSurface::parse(&self.surface).unwrap_or(ChatSurface::Cli);
            ChatOrigin::Human { surface }
        };
        // The callers checked the cipher; an unknown one cannot reach here.
        let cipher = ChatAeadCipher::parse(&self.aead_alg).unwrap_or(ChatAeadCipher::Aes256Gcm);

        if let Some(kind_str) = self.session_kind {
            payload.extra_metadata.entry("session_kind".to_string()).or_insert(kind_str);
        }
        let account_label = self.account_key.as_ref().and(self.account_email.clone());
        if let Some(email) = self.account_email {
            if !email.is_empty() {
                payload.extra_metadata.entry("account_email".to_string()).or_insert(email);
            }
        }
        if let Some(tid) = self.task_id {
            if !tid.is_empty() {
                payload.extra_metadata.entry("task_id".to_string()).or_insert(tid);
            }
        }

        DecryptedChatSession {
            session_id: self.session_id,
            provider: self.provider,
            profile_name: self.profile_name,
            provider_conversation_id: self.provider_conversation_id,
            origin,
            cipher,
            turn_count: self.turn_count as u32,
            uncompressed_bytes: self.uncompressed_bytes as usize,
            compressed_bytes: self.compressed_bytes as usize,
            created_at: self.created_at,
            updated_at: self.updated_at,
            summary,
            payload,
            account_key: self.account_key,
            account_label,
        }
    }
}

/// How many rows a listing reads before it filters: eight times the limit,
/// at least 500 (shared by both chat-session stores).
pub(crate) fn listing_fetch_limit(limit: usize) -> i64 {
    (limit.max(1) * 8).max(500) as i64
}

/// The filters of a chat-session listing.
pub(crate) struct ListingFilter<'a> {
    pub(crate) kind: SessionKindFilter,
    pub(crate) origin: ChatOriginFilter,
    pub(crate) provider: Option<&'a str>,
    pub(crate) profile_name: Option<&'a str>,
}

/// Whether `session` passes a listing's or a search's filters: its kind, its
/// origin (a chat session only), its provider and its profile (the profile
/// name or the account e-mail). An empty provider or profile of a listing
/// admits every session.
fn passes_filters(
    session: &DecryptedChatSession,
    kind: SessionKindFilter,
    origin: ChatOriginFilter,
    provider: Option<&str>,
    profile_name: Option<&str>,
) -> bool {
    let s_kind = session.session_kind();
    if !kind.matches(s_kind) {
        return false;
    }
    if s_kind == SessionKind::Chat {
        match origin {
            ChatOriginFilter::HumanOnly => {
                if !matches!(session.origin, ChatOrigin::Human { .. }) {
                    return false;
                }
            }
            ChatOriginFilter::AgentAskOnly => {
                if !matches!(session.origin, ChatOrigin::AgentAsk { .. }) {
                    return false;
                }
            }
            ChatOriginFilter::All => {}
        }
    }
    if let Some(prov) = provider {
        if !prov.is_empty() && session.provider != prov {
            return false;
        }
    }
    if let Some(prof) = profile_name {
        if !prof.is_empty() && session.profile_name != prof && session.account_email() != Some(prof)
        {
            return false;
        }
    }
    true
}

/// The sessions of a listing: those of `sessions` (the rows read, newest
/// first, already decoded) that pass `filter`, newest first, at most `limit`.
pub(crate) fn select_listed(
    sessions: impl IntoIterator<Item = DecryptedChatSession>,
    filter: &ListingFilter<'_>,
    limit: usize,
) -> Vec<DecryptedChatSession> {
    let mut out: Vec<DecryptedChatSession> = sessions
        .into_iter()
        .filter(|session| {
            passes_filters(
                session,
                filter.kind,
                filter.origin,
                filter.provider,
                filter.profile_name,
            )
        })
        .collect();
    sort_sessions_newest_first(&mut out);
    out.truncate(limit.max(1));
    out
}

/// What a chat-history search looks up: the query's words and its lowercased
/// text, and the tokens whose sessions are its candidates (the words, and the
/// character 3-grams of each word, or of the whole query when it has no
/// word). The FTS5 store finds the sessions holding every word token, and
/// those holding every 3-gram token, and ranks their union; the index-free
/// SDS8 store ranks its newest sessions, and verification decides the hits.
pub(crate) struct SearchProbes {
    pub(crate) query_words: Vec<String>,
    pub(crate) query_lower: String,
    pub(crate) word_tokens: Vec<String>,
    pub(crate) trigram_tokens: Vec<String>,
}

impl SearchProbes {
    /// The probes of `query`; `None` for a blank query, which finds nothing.
    pub(crate) fn of(query: &str) -> Option<Self> {
        let trimmed_query = query.trim();
        if trimmed_query.is_empty() {
            return None;
        }
        let query_words = tokenize_words(trimmed_query);
        let query_lower = trimmed_query.to_lowercase();
        // The candidate probes:
        // - every tokenized word of length >= 2;
        // - the character trigrams of those words, or of the whole query when
        //   it has no word, so substring queries (or single 3+ char
        //   fragments) find candidates too.
        let word_tokens = query_words.clone();
        let mut trigram_tokens: Vec<String> =
            query_words.iter().flat_map(|w| extract_word_trigrams(w)).collect();
        if word_tokens.is_empty() {
            trigram_tokens.extend(extract_word_trigrams(&query_lower));
        }
        Some(Self {
            query_words,
            query_lower,
            word_tokens,
            trigram_tokens,
        })
    }

    /// Whether the query has a word or a 3-gram to look up. A query without
    /// either (one or two characters, or stop words of under three) finds
    /// nothing.
    pub(crate) fn has_terms(&self) -> bool {
        !self.word_tokens.is_empty() || !self.trigram_tokens.is_empty()
    }

    /// The hits among `candidates` (the candidate sessions, in session-id
    /// order) that pass the query's filters, verified and ranked.
    pub(crate) fn rank(
        &self,
        candidates: Vec<DecryptedChatSession>,
        query: &ChatSearchQuery,
        kind_filter: SessionKindFilter,
    ) -> Vec<ChatSearchHit> {
        let candidate_sessions: Vec<DecryptedChatSession> = candidates
            .into_iter()
            .filter(|session| {
                // A search's provider and profile filters admit no empty value
                // specially: an empty one matches nothing but itself.
                passes_filters(session, kind_filter, query.origin_filter, None, None)
                    && query.provider.as_ref().is_none_or(|prov| &session.provider == prov)
                    && query.profile_name.as_ref().is_none_or(|prof| {
                        &session.profile_name == prof
                            || session.account_email() == Some(prof.as_str())
                    })
            })
            .collect();
        if candidate_sessions.is_empty() {
            return Vec::new();
        }
        rank_decrypted_candidates(
            &candidate_sessions,
            &self.query_words,
            &self.query_lower,
            query.limit,
        )
    }

    /// The hits among `candidates` that pass the query's filters, ranked by
    /// the index rule (SDS-AREQ17) computed over them in memory
    /// ([`rank_by_index_rule_in_memory`]): the PostgreSQL content store's
    /// ranking, which has no index of its own, so that it orders as the
    /// SQLite store does.
    pub(crate) async fn rank_by_index_rule(
        &self,
        candidates: Vec<DecryptedChatSession>,
        query: &ChatSearchQuery,
        kind_filter: SessionKindFilter,
    ) -> ChatHistoryResult<Vec<ChatSearchHit>> {
        let admitted: Vec<DecryptedChatSession> = candidates
            .into_iter()
            .filter(|session| {
                passes_filters(session, kind_filter, query.origin_filter, None, None)
                    && query.provider.as_ref().is_none_or(|prov| &session.provider == prov)
                    && query.profile_name.as_ref().is_none_or(|prof| {
                        &session.profile_name == prof
                            || session.account_email() == Some(prof.as_str())
                    })
            })
            .collect();
        rank_by_index_rule_in_memory(&admitted, self, query.limit).await
    }
}

/// Check an upsert request against the rules every chat-session store
/// enforces before it reads anything (`specs/Chat-History-Sync-State.md`
/// §4.4 invariant 1), and classify it: its [`SessionKind`] and the account
/// e-mail its payload names. Shared by the SDS8 store and the SDS3 store
/// (`crate::history::sessions`), so both refuse the same requests with the
/// same errors.
pub(crate) fn classify_upsert(
    req: &UpsertChatSessionRequest,
) -> ChatHistoryResult<(SessionKind, Option<String>)> {
    let session_kind = req
        .payload
        .extra_metadata
        .get("session_kind")
        .map(|s| SessionKind::parse(s))
        .unwrap_or_else(|| {
            if req.provider == "coding"
                || req.profile_name == "coding"
                || req.payload.extra_metadata.contains_key("task_id")
            {
                SessionKind::Coding
            } else {
                SessionKind::Chat
            }
        });
    let account_email = req
        .payload
        .extra_metadata
        .get("account_email")
        .cloned()
        .filter(|s| !s.is_empty());
    // §4.4 invariant 1: a chat session of a backfill provider belongs to
    // an account, keyed `id:<provider account id>` or `archived:<n>`;
    // no other kind of session carries one.
    let keyed = session_kind == SessionKind::Chat && sync::is_sync_provider(&req.provider);
    match (&req.account, keyed) {
        (None, true) => {
            return Err(ChatHistoryError::InvalidArgument(format!(
                "session {}: a {} chat session needs its account key \
                 (specs/Chat-History-Sync-State.md §4.4 invariant 1)",
                req.session_id, req.provider
            )));
        }
        (Some(account), true)
            if !sync::is_valid_account_key(&req.provider, &account.account_key) =>
        {
            return Err(ChatHistoryError::InvalidArgument(format!(
                "session {}: {:?} is not an account key of {}",
                req.session_id, account.account_key, req.provider
            )));
        }
        (Some(_), false) => {
            return Err(ChatHistoryError::InvalidArgument(format!(
                "session {}: only chat sessions of the backfill providers carry an account",
                req.session_id
            )));
        }
        _ => {}
    }
    Ok((session_kind, account_email))
}

/// The session id and origin a write to the stored session `row` keeps.
///
/// **Monotonic `AgentAsk` origin preservation:** a backfilled human write
/// over an `ah ask` consultation keeps the consultation's origin, so the
/// backfill never reclassifies an agent's consultation as a human chat.
/// The stored row's id always wins.
pub(crate) fn kept_identity(
    row: sync::ExistingSession,
    req: &UpsertChatSessionRequest,
) -> (String, ChatOrigin) {
    if row.origin_kind == "agent_ask"
        && matches!(
            req.origin,
            ChatOrigin::Human {
                surface: ChatSurface::Backfill
            }
        )
    {
        (
            row.session_id,
            ChatOrigin::AgentAsk {
                in_agent_shell: row.in_agent_shell != 0,
                incognito: row.incognito != 0,
                ahr_session_id: row.ahr_session_id,
                ahr_path: row.ahr_path,
            },
        )
    } else {
        (row.session_id, req.origin.clone())
    }
}

/// The `in_agent_shell`, `incognito`, `ahr_session_id` and `ahr_path` columns
/// of a session written with `origin`: a human session's recording path comes
/// from its payload metadata.
pub(crate) fn origin_columns(
    origin: &ChatOrigin,
    req: &UpsertChatSessionRequest,
) -> (i64, i64, Option<String>, Option<String>) {
    match origin {
        ChatOrigin::Human { .. } => (
            0i64,
            0i64,
            None,
            req.payload.extra_metadata.get("ahr_path").cloned(),
        ),
        ChatOrigin::AgentAsk {
            in_agent_shell,
            incognito,
            ahr_session_id,
            ahr_path,
        } => (
            i64::from(*in_agent_shell),
            i64::from(*incognito),
            ahr_session_id.clone(),
            ahr_path.clone(),
        ),
    }
}

/// The summary a write stores beside its payload: the title, the first
/// turn's first 160 characters and the model.
pub(crate) fn summary_of(req: &UpsertChatSessionRequest) -> ChatSessionSummary {
    let preview_snippet = req
        .payload
        .turns
        .first()
        .map(|t| truncate_chars(&t.content, 160))
        .unwrap_or_default();
    ChatSessionSummary {
        title: req.payload.title.clone(),
        preview_snippet,
        model: req.payload.model.clone(),
        tags: Vec::new(),
    }
}

/// What [`EncryptedChatHistoryStore::upsert_session_with`] prepares before it
/// takes the write lock: everything that does not depend on the stored row.
struct PreparedUpsert {
    session_kind: SessionKind,
    account_email: Option<String>,
    payload_json: Vec<u8>,
    content_hash: [u8; 32],
}

// The tenant and member of the sync state (FSA12), kept in its own file.
mod scope;
pub(crate) use scope::BindHistoryScope;
pub use scope::{
    HISTORY_CONTENT_TABLES, HOSTED_HISTORY_OWNER_POLICY, HistoryScope, SINGLE_OWNER_PRINCIPAL,
    SINGLE_USER_OWNER, SYNC_STATE_TABLES, TENANT_WIDE_OWNER, history_relation_holds_tenant_rows,
    hosted_history_owner_predicate, hosted_history_owner_predicate_deparsed,
    hosted_history_owner_predicate_of, is_hosted_history_owner_relation,
};

// Per-conversation sync state (HBR6), kept in its own file.
pub(crate) mod sync;
pub(crate) use sync::ImmediateTx;
pub use sync::{
    AccountSighting, CompleteListing, EnvelopeInput, EnvelopePage, GoneOutcome, ItemComparison,
    MAX_READ_ATTEMPTS, OpenMaintenanceReport, PageComparison, ProviderMergeCounts, SYNC_PROVIDERS,
    SyncAccountState, SyncBodyState, SyncFailureKind, SyncQueueItem, SyncQueueOptions,
    SyncReadFailure, SyncReadStored, SyncReadWrite, SyncStatusBlock, account_key_for_id,
    canonical_remote_time, envelope_aad, final_backoff_secs, is_archived_account_key,
    is_sync_provider, is_valid_account_key, is_valid_provider_account_id,
    provider_account_id_of_key, sync_conversation_id, time_is_newer,
};

// What `ah chat-history status` reads (HBR7), kept in its own file.
pub(crate) mod status;
pub use status::{
    AccountSyncSummary, AccountThrottleRow, BackfillOutcomeRecord, BackfillProfileStatus,
    ChatAccountRow, ChatSessionCount, ConflictingConversation, ConflictingSession,
    ERROR_DETAIL_MAX_CHARS, SweepReason, error_detail,
};

// The throttle window a browser profile shares with the account limits
// browser collector (AL13), kept in its own file.
mod profile_throttle;
pub use profile_throttle::{BrowserProfileThrottle, ensure_backfill_cursor_schema};

// SDS11: the background chat-history backfill scheduler the daemon runs, kept
// in its own file. The decision core is pure (clock, profile state and sweep
// results injected) so it is driven deterministically in tests; the live
// daemon seam that binds the real `run_sweep` engine and persists each outcome
// is deferred with SDS3/SDS4's daemon cutover.
pub mod backfill_scheduler;
pub use backfill_scheduler::{
    BackfillScheduler, ProfileKey, ProfileSnapshot, SchedulerConfig, SessionAuth, SweepResult,
};

// The server's index of recorded sessions (FSA5), kept in its own file.
pub mod session_index;

// The blind-index tables SDS30 retired, and how an open drops them, kept in
// their own file.
pub mod retired_tables;
pub use retired_tables::{
    RETIRED_BLIND_INDEX_TABLES, RetiredBlindIndexTables, drop_retired_blind_index_tables,
};

// `AHH1` export/import bundles (HBR4), kept in their own file.
pub(crate) mod bundle;
pub use bundle::{
    BUNDLE_FORMAT_VERSION, BUNDLE_MAGIC, BundleBuilder, BundleEntry, BundleError,
    BundleExportFilter, BundleHeader, BundleLayout, BundleTrust, ExportedBundle, ImportAction,
    ImportReport, ImportTarget, ImportedSession, MAX_BUNDLE_BYTES, MAX_DEVICE_LABEL_BYTES,
    ParsedBundle, SkipReason, StoredImportTarget, VerifiedBundle, bundle_entry_from,
    export_bundle_from, format_created_at, import_bundle_into, import_decision_in,
};

// ===========================================================================
// 7. Unit Tests
// ===========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    /// An invented account of `provider`, of its id shape
    /// (`specs/Chat-History-Sync-State.md` §4.1.2): a chat session of a
    /// backfill provider is written only with its account.
    fn test_account(provider: &str) -> Option<ChatSessionAccount> {
        let id = match provider {
            "chatgpt" => "user-Ex4mpleAcc0untId00000001",
            "gemini" => "123456789012345678901",
            _ => "0e0e0e0e-1111-4222-8333-944444444444",
        };
        Some(ChatSessionAccount {
            account_key: sync::account_key_for_id(id),
            label: None,
        })
    }

    fn sample_turns() -> Vec<ChatTurn> {
        vec![
            ChatTurn {
                turn_index: 0,
                role: ChatRole::User,
                content: "How do we configure key-committing XChaCha20-Poly1305 and AES-256-GCM with zstd compression in Agent Harbor?".to_string(),
                created_at: Some("2026-10-15T10:00:00Z".to_string()),
                model: None,
                citations: Vec::new(),
            },
            ChatTurn {
                turn_index: 1,
                role: ChatRole::Assistant,
                content: "Always compress the JSON transcript with zstd first (AHZ1 header), then seal with ah_vault_crypto::aead::seal and an HKDF-SHA-256 per-conversation DEK.".to_string(),
                created_at: Some("2026-10-15T10:00:05Z".to_string()),
                model: Some("claude-opus-4-6".to_string()),
                citations: Vec::new(),
            },
        ]
    }

    #[test]
    fn test_hmac_sha256_rfc4231_vectors() {
        // RFC 4231 Test Case 1:
        // Key = 20 bytes of 0x0b
        // Data = "Hi There"
        // HMAC-SHA-256 = b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7
        let key1 = [0x0bu8; 20];
        let data1 = b"Hi There";
        let mac1 = hmac_sha256(&key1, data1);
        assert_eq!(
            hex::encode(mac1),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );

        // RFC 4231 Test Case 2:
        // Key = "Jefe"
        // Data = "what do ya want for nothing?"
        // HMAC-SHA-256 = 5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843
        let mac2 = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex::encode(mac2),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    /// SDS1: the search tokenizer ([`tokenize_words`]) yields no word of an
    /// `sk-…`, `sk-ant-…` or `xai-…` key, a JWT or a PEM block (including
    /// every body line and JWT segment), while ordinary hyphenated words stay
    /// searchable.
    #[test]
    fn test_tokenizer_never_yields_recognized_secrets() {
        // Invented fixtures in the documented shapes.
        let anthropic = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWx0123";
        let openai = "sk-proj-Ab3dEf6hIj9kLmN0pQrStUvWxYz";
        let xai = "xai-AbCdEfGhIjKlMnOpQrStUvWxYz0123";
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJmaXh0dXJlIn0.c2lnbmF0dXJl";
        let pem = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkq\nQUJDREVGR0hJ\n-----END PRIVATE KEY-----";
        let text = format!(
            "use {anthropic} or {openai} or {xai}; token {jwt}; key:\n{pem}\nthen run sk-learn"
        );
        let words = tokenize_words(&text);
        for fragment in [
            "sk-ant",
            "api03",
            "sk-proj",
            "xai-",
            "eyjhbgcioijiuzi1nij9",
            "c2lnbmf0dxjl",
            "miievqibadanbgkq",
            "qujdrevgr0hj",
            "begin",
            "private",
        ] {
            assert!(
                !words.iter().any(|w| w.contains(fragment)),
                "{fragment} leaked into the words: {words:?}"
            );
        }
        for kept in ["use", "token", "key", "then", "run", "sk-learn"] {
            assert!(words.iter().any(|w| w == kept), "{kept} missing: {words:?}");
        }
        // Word-level backstop for a key with no word boundary before it.
        assert!(looks_like_high_entropy_secret(
            "sk-abcdefghijklmnopqrstuvwx"
        ));
        assert!(looks_like_high_entropy_secret(
            "xai-abcdefghijklmnopqrstuvwx"
        ));
        assert!(!looks_like_high_entropy_secret("sk-learn"));
    }

    #[test]
    fn test_keychain_master_key_and_hkdf_subkey_domain_separation() {
        // Mock justification: no OS credential store can be driven headlessly
        // on every host; `keyring_core`'s mock implements the same `Entry`
        // API. No key file is configured, so nothing outside it is touched.
        let store: std::sync::Arc<keyring_core::CredentialStore> =
            keyring_core::mock::Store::new().expect("mock store");
        let loader = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore)
            .with_entry("agent-harbor.chat-history.test", "test-account-1")
            .with_store(crate::chat_history_keys::KeyStoreSource::Explicit(store))
            .with_key_file(None);
        let k1 = loader.load_or_provision().expect("provision master key in mock keychain");
        let k2 = loader.load_or_provision().expect("reload master key from mock keychain");
        assert_eq!(
            k1.as_bytes(),
            k2.as_bytes(),
            "keychain must return the same provisioned 256-bit master key"
        );

        let salt = [0x42u8; KEY_LEN];
        let hierarchy = ChatHistoryKeyHierarchy::from_master_key(k1, salt);

        assert_ne!(
            hierarchy.payload_aead_key().as_bytes(),
            hierarchy.blind_index_key().as_bytes(),
            "payload AEAD key and adapter-id HMAC key must be domain-separated"
        );
        assert_ne!(
            hierarchy.blind_index_key().as_bytes(),
            hierarchy.ahr_archive_key().as_bytes(),
            "adapter-id HMAC key and AHR archive key must be domain-separated"
        );
        assert_ne!(
            hierarchy.payload_aead_key().as_bytes(),
            hierarchy.ahr_archive_key().as_bytes(),
            "payload AEAD key and AHR archive key must be domain-separated"
        );
        assert_ne!(
            hierarchy.conversation_dek("session-a").as_bytes(),
            hierarchy.conversation_dek("session-b").as_bytes(),
            "each conversation must derive a distinct DEK"
        );
        assert_ne!(
            hierarchy.ahr_session_dek("session-a").as_bytes(),
            hierarchy.ahr_session_dek("session-b").as_bytes(),
            "each session must derive a distinct AHR DEK"
        );
    }

    #[test]
    fn test_ahr_archive_encryption_and_legacy_ahrc_passthrough() {
        let hierarchy =
            ChatHistoryKeyHierarchy::from_master_key(SymmetricKey::generate(), [0x11u8; KEY_LEN]);
        let session_id = "ahr-session-42";
        let ahr_dek = hierarchy.ahr_session_dek(session_id);

        // Simulate a Brotli-compressed `.ahr` block stream starting with `AHRC` (`0x43524841`).
        let mut mock_ahr = Vec::from(&b"AHRC"[..]);
        mock_ahr.extend_from_slice(&[1u8, 0, 48, 0]);
        mock_ahr.extend_from_slice(b"compressed-brotli-pty-and-agent-event-records-payload");

        // 1. Legacy unencrypted `AHRC` stream passes through transparently.
        let passthrough =
            decrypt_ahr_archive_or_passthrough(&ahr_dek, session_id, &mock_ahr).unwrap();
        assert_eq!(passthrough, mock_ahr);

        // 2. Seal into `AHRE` v1 envelope and verify ciphertext hides inner `AHRC` + payload.
        let encrypted =
            encrypt_ahr_archive(ChatAeadCipher::Aes256Gcm, &ahr_dek, session_id, &mock_ahr)
                .unwrap();
        assert!(encrypted.starts_with(AHRE_MAGIC));
        assert!(!encrypted.windows(b"compressed-brotli".len()).any(|w| w == b"compressed-brotli"));

        // 3. Decrypt `AHRE` envelope and verify byte-for-byte identity with original `.ahr`.
        let decrypted =
            decrypt_ahr_archive_or_passthrough(&ahr_dek, session_id, &encrypted).unwrap();
        assert_eq!(decrypted, mock_ahr);

        // 4. Wrong session ID (AAD mismatch) or wrong DEK must fail authentication.
        assert!(
            decrypt_ahr_archive_or_passthrough(&ahr_dek, "wrong-session-id", &encrypted).is_err()
        );
        let wrong_dek = hierarchy.ahr_session_dek("other-session");
        assert!(decrypt_ahr_archive_or_passthrough(&wrong_dek, session_id, &encrypted).is_err());
    }

    #[test]
    fn test_zstd_compress_then_encrypt_roundtrip_and_tamper_rejection() {
        let dek = SymmetricKey::generate();
        let aad = build_session_aad("payload", "sess-123", "human", "chat", "claude", 1);

        // Construct a realistic multi-turn payload with repetitive text to verify zstd compression.
        let mut turns = Vec::new();
        for i in 0..20 {
            turns.push(ChatTurn {
                turn_index: i,
                role: if i % 2 == 0 {
                    ChatRole::User
                } else {
                    ChatRole::Assistant
                },
                content: format!(
                    "Turn #{i}: Discussing ultra_secret_identifier_token_xyz987 and key-committing AEAD with zstd compression."
                ),
                created_at: Some("2026-10-15T12:00:00Z".to_string()),
                model: Some("claude-opus-4-6".to_string()),
                citations: Vec::new(),
            });
        }
        let payload = ChatConversationPayload {
            title: "Confidential Architecture Review".to_string(),
            provider_url: Some("https://claude.ai/chat/sess-123".to_string()),
            model: Some("claude-opus-4-6".to_string()),
            turns,
            extra_metadata: BTreeMap::new(),
        };
        let raw_bytes = serde_json::to_vec(&payload).unwrap();

        for cipher in [ChatAeadCipher::Aes256Gcm, ChatAeadCipher::XChaCha20Poly1305] {
            let (sealed, compressed_len) =
                compress_and_encrypt_bytes(cipher, &dek, &raw_bytes, &aad)
                    .expect("compress and seal");

            assert!(
                compressed_len * 2 < raw_bytes.len(),
                "zstd should compress repetitive chat JSON by >2x (raw={}, compressed={})",
                raw_bytes.len(),
                compressed_len
            );

            // Verify zero plaintext leakage in sealed bytes.
            let needle = b"ultra_secret_identifier_token_xyz987";
            assert!(
                !sealed.windows(needle.len()).any(|w| w == needle),
                "ciphertext must never contain plaintext substrings"
            );

            // Roundtrip decrypt + decompress.
            let opened =
                decrypt_and_decompress_bytes(&dek, &sealed, &aad).expect("decrypt and decompress");
            assert_eq!(opened, raw_bytes);

            // Wrong key must fail authentication.
            let wrong_dek = SymmetricKey::generate();
            assert!(decrypt_and_decompress_bytes(&wrong_dek, &sealed, &aad).is_err());

            // Tampered AAD (e.g. swapping origin from 'human' to 'agent_ask') must fail authentication.
            let tampered_aad =
                build_session_aad("payload", "sess-123", "agent_ask", "chat", "claude", 1);
            assert!(decrypt_and_decompress_bytes(&dek, &sealed, &tampered_aad).is_err());
        }
    }

    #[test]
    fn test_chat_origin_from_ask_env_matches_in_agent_shell_incognito_rules() {
        // 1. Inside IN_AGENT_SHELL=1 with no explicit --incognito flag -> AgentAsk + incognito=true.
        let (origin, incognito) = ChatOrigin::from_ask_env(
            Some("1"),
            None,
            false,
            Some("ahr-sess-42".to_string()),
            Some("/tmp/session/events.ahr".to_string()),
        );
        assert!(incognito);
        assert_eq!(
            origin,
            ChatOrigin::AgentAsk {
                in_agent_shell: true,
                incognito: true,
                ahr_session_id: Some("ahr-sess-42".to_string()),
                ahr_path: Some("/tmp/session/events.ahr".to_string()),
            }
        );

        // 2. Inside IN_AGENT_SHELL=1 with explicit --incognito=false -> STILL AgentAsk, incognito=false.
        let (origin_no_incog, incognito_no) =
            ChatOrigin::from_ask_env(Some("1"), Some(false), false, None, None);
        assert!(!incognito_no);
        assert_eq!(
            origin_no_incog,
            ChatOrigin::AgentAsk {
                in_agent_shell: true,
                incognito: false,
                ahr_session_id: None,
                ahr_path: None,
            }
        );

        // 3. Outside IN_AGENT_SHELL -> Human { surface: Cli }, incognito=false by default.
        let (human_origin, human_incog) = ChatOrigin::from_ask_env(None, None, false, None, None);
        assert!(!human_incog);
        assert_eq!(
            human_origin,
            ChatOrigin::Human {
                surface: ChatSurface::Cli
            }
        );
    }

    #[tokio::test]
    async fn test_encrypted_store_search_and_origin_preservation() {
        let db = Database::open_in_memory().await.unwrap();
        let master_key = SymmetricKey::generate();
        let store =
            EncryptedChatHistoryStore::open_with_master_key(db.pool().clone(), master_key.clone())
                .await
                .unwrap();

        // 1. Insert a human Slint-UI conversation about XChaCha20 and zstd.
        store
            .upsert_session(&UpsertChatSessionRequest {
                session_id: "sess-human-1".to_string(),
                provider: "claude".to_string(),
                profile_name: "default".to_string(),
                provider_conversation_id: Some("claude-conv-101".to_string()),
                origin: ChatOrigin::Human {
                    surface: ChatSurface::SlintUi,
                },
                cipher: ChatAeadCipher::Aes256Gcm,
                account: test_account("claude"),
                source: None,
                created_at: "2026-10-15T10:00:00Z".to_string(),
                updated_at: "2026-10-15T10:05:00Z".to_string(),
                payload: ChatConversationPayload {
                    title: "XChaCha20 and Zstd Encryption Design".to_string(),
                    provider_url: Some("https://claude.ai/chat/claude-conv-101".to_string()),
                    model: Some("claude-opus-4-6".to_string()),
                    turns: sample_turns(),
                    extra_metadata: BTreeMap::new(),
                },
            })
            .await
            .unwrap();

        // 2. Insert an agent-performed `ah ask --incognito=false` consultation inside IN_AGENT_SHELL.
        store
            .upsert_session(&UpsertChatSessionRequest {
                session_id: "sess-agent-ask-1".to_string(),
                provider: "chatgpt".to_string(),
                profile_name: "default".to_string(),
                provider_conversation_id: Some("chatgpt-conv-999".to_string()),
                origin: ChatOrigin::AgentAsk {
                    in_agent_shell: true,
                    incognito: false,
                    ahr_session_id: Some("ahr-run-77".to_string()),
                    ahr_path: Some("/var/ah/sessions/ahr-run-77/events.ahr".to_string()),
                },
                cipher: ChatAeadCipher::XChaCha20Poly1305,
                account: test_account("chatgpt"),
                source: None,
                created_at: "2026-10-15T11:00:00Z".to_string(),
                updated_at: "2026-10-15T11:01:00Z".to_string(),
                payload: ChatConversationPayload {
                    title: "Agent Subquery on XChaCha20 Nonce Size".to_string(),
                    provider_url: Some("https://chatgpt.com/c/chatgpt-conv-999".to_string()),
                    model: Some("gpt-5".to_string()),
                    turns: vec![ChatTurn {
                        turn_index: 0,
                        role: ChatRole::User,
                        content: "What is the XChaCha20-Poly1305 nonce size in bytes?".to_string(),
                        created_at: None,
                        model: None,
                        citations: Vec::new(),
                    }],
                    extra_metadata: BTreeMap::new(),
                },
            })
            .await
            .unwrap();

        // Verify that raw SQLite columns contain NO plaintext titles or turn contents.
        let raw_row = sqlx::query(
            "SELECT encrypted_summary_blob, encrypted_payload_blob FROM chat_sessions WHERE session_id = 'sess-human-1'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        let raw_summary: Vec<u8> = raw_row.try_get("encrypted_summary_blob").unwrap();
        let raw_payload: Vec<u8> = raw_row.try_get("encrypted_payload_blob").unwrap();
        assert!(!raw_summary.windows(8).any(|w| w == b"XChaCha2"));
        assert!(!raw_payload.windows(8).any(|w| w == b"XChaCha2"));

        // 3. Default search (`ChatOriginFilter::HumanOnly`) finds ONLY the human session.
        let human_hits = store
            .search(&ChatSearchQuery {
                query: "XChaCha20 zstd".to_string(),
                origin_filter: ChatOriginFilter::HumanOnly,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(human_hits.len(), 1);
        assert_eq!(human_hits[0].session_id, "sess-human-1");
        assert!(human_hits[0].snippet.contains("XChaCha20"));

        // 4. Substring search ("chacha" inside "xchacha20") finds both sessions.
        let trigram_hits = store
            .search(&ChatSearchQuery {
                query: "chacha".to_string(),
                origin_filter: ChatOriginFilter::All,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(trigram_hits.len(), 2);

        // 5. Simulate background backfill encountering `chatgpt-conv-999` in the ChatGPT sidebar:
        //    Upsert with `ChatOrigin::Human { surface: ChatSurface::Backfill }` MUST preserve
        //    `ChatOrigin::AgentAsk` and `ahr_session_id = Some("ahr-run-77")`!
        let preserved_id = store
            .upsert_session(&UpsertChatSessionRequest {
                session_id: "backfill-generated-id".to_string(),
                provider: "chatgpt".to_string(),
                profile_name: "default".to_string(),
                provider_conversation_id: Some("chatgpt-conv-999".to_string()),
                origin: ChatOrigin::Human {
                    surface: ChatSurface::Backfill,
                },
                cipher: ChatAeadCipher::Aes256Gcm,
                account: test_account("chatgpt"),
                source: None,
                created_at: "2026-10-15T11:00:00Z".to_string(),
                updated_at: "2026-10-15T11:05:00Z".to_string(),
                payload: ChatConversationPayload {
                    title: "Agent Subquery on XChaCha20 Nonce Size".to_string(),
                    provider_url: Some("https://chatgpt.com/c/chatgpt-conv-999".to_string()),
                    model: Some("gpt-5".to_string()),
                    turns: vec![ChatTurn {
                        turn_index: 0,
                        role: ChatRole::User,
                        content: "What is the XChaCha20-Poly1305 nonce size in bytes?".to_string(),
                        created_at: None,
                        model: None,
                        citations: Vec::new(),
                    }],
                    extra_metadata: BTreeMap::new(),
                },
            })
            .await
            .unwrap();
        assert_eq!(preserved_id, "sess-agent-ask-1");

        let reloaded =
            store.get_session("sess-agent-ask-1").await.unwrap().expect("session exists");
        assert_eq!(
            reloaded.origin,
            ChatOrigin::AgentAsk {
                in_agent_shell: true,
                incognito: false,
                ahr_session_id: Some("ahr-run-77".to_string()),
                ahr_path: Some("/var/ah/sessions/ahr-run-77/events.ahr".to_string()),
            }
        );
    }

    #[tokio::test]
    async fn test_unified_coding_and_chat_session_index_filtering() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();

        // 1. Index an Agent Harbor coding session (`SessionKind::Coding`).
        store
            .index_coding_session(&CodingSessionIndexInput {
                session_id: "coding-sess-1".to_string(),
                task_id: Some("task-42".to_string()),
                agent_name: "claude".to_string(),
                model: Some("claude-opus-4-6".to_string()),
                title: "Implement Brotli AHR Encryption in Recorder".to_string(),
                working_dir: Some("/workspace/agent-harbor".to_string()),
                ahr_path: Some("/tmp/sessions/coding-sess-1/events.ahr".to_string()),
                created_at: "2026-10-15T14:00:00Z".to_string(),
                updated_at: "2026-10-15T14:10:00Z".to_string(),
                turns: vec![ChatTurn {
                    turn_index: 0,
                    role: ChatRole::User,
                    content:
                        "Add AHRE encryption envelope for Brotli AHR files and unified blind index."
                            .to_string(),
                    created_at: Some("2026-10-15T14:00:00Z".to_string()),
                    model: None,
                    citations: Vec::new(),
                }],
            })
            .await
            .unwrap();

        // 2. Index a human chat session (`SessionKind::Chat`) with account_email metadata.
        let mut chat_meta = BTreeMap::new();
        chat_meta.insert("account_email".to_string(), "alice@example.com".to_string());
        store
            .upsert_session(&UpsertChatSessionRequest {
                session_id: "chat-sess-1".to_string(),
                provider: "gemini".to_string(),
                profile_name: "work".to_string(),
                provider_conversation_id: Some("gemini-thread-777".to_string()),
                origin: ChatOrigin::Human {
                    surface: ChatSurface::Backfill,
                },
                cipher: ChatAeadCipher::Aes256Gcm,
                account: test_account("gemini"),
                source: None,
                created_at: "2026-10-15T15:00:00Z".to_string(),
                updated_at: "2026-10-15T15:05:00Z".to_string(),
                payload: ChatConversationPayload {
                    title: "Brotli Compression Ratios vs Zstd".to_string(),
                    provider_url: Some(
                        "https://gemini.google.com/app/gemini-thread-777".to_string(),
                    ),
                    model: Some("gemini-2.5-pro".to_string()),
                    turns: vec![ChatTurn {
                        turn_index: 0,
                        role: ChatRole::User,
                        content:
                            "Compare Brotli and zstd dictionary compression for JSON chat logs."
                                .to_string(),
                        created_at: Some("2026-10-15T15:00:00Z".to_string()),
                        model: None,
                        citations: Vec::new(),
                    }],
                    extra_metadata: chat_meta,
                },
            })
            .await
            .unwrap();

        // 3. `SessionKindFilter::All` returns both coding and chat sessions for keyword "Brotli".
        let q = ChatSearchQuery {
            query: "Brotli".to_string(),
            origin_filter: ChatOriginFilter::HumanOnly,
            ..Default::default()
        };
        let all_hits = store.search_unified(&q, SessionKindFilter::All).await.unwrap();
        assert_eq!(all_hits.len(), 2);

        // 4. `SessionKindFilter::Coding` returns only the coding session.
        let coding_hits = store.search_unified(&q, SessionKindFilter::Coding).await.unwrap();
        assert_eq!(coding_hits.len(), 1);
        assert_eq!(coding_hits[0].session_id, "coding-sess-1");

        // 5. `SessionKindFilter::Chat` returns only the chat session.
        let chat_hits = store.search_unified(&q, SessionKindFilter::Chat).await.unwrap();
        assert_eq!(chat_hits.len(), 1);
        assert_eq!(chat_hits[0].session_id, "chat-sess-1");

        let chat_decrypted = store.get_session("chat-sess-1").await.unwrap().unwrap();
        assert_eq!(chat_decrypted.session_kind(), SessionKind::Chat);
        assert_eq!(chat_decrypted.account_email(), Some("alice@example.com"));

        let coding_decrypted = store.get_session("coding-sess-1").await.unwrap().unwrap();
        assert_eq!(coding_decrypted.session_kind(), SessionKind::Coding);
        assert_eq!(coding_decrypted.task_id(), Some("task-42"));
    }

    #[tokio::test]
    async fn test_backfill_sync_planner_and_cursor_state_machine() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();

        let sidebar: Vec<ProviderThreadSummary> = (1..=5)
            .rev()
            .map(|i| ProviderThreadSummary {
                id: format!("conv-{i}"),
                title: format!("Conversation {i}"),
                url: format!("https://chatgpt.com/c/conv-{i}"),
                updated_at_hint: None,
            })
            .collect();
        // `sidebar` is newest-first: ["conv-5", "conv-4", "conv-3", "conv-2", "conv-1"].

        // Sweep 1 (no prior cursor, batch_limit = 2): fetches conv-5 and conv-4.
        let plan1 = BackfillSyncPlanner::plan_sweep(&sidebar, None, 2);
        assert_eq!(plan1.incremental_head_threads.len(), 2);
        assert_eq!(plan1.incremental_head_threads[0].id, "conv-5");
        assert_eq!(plan1.incremental_head_threads[1].id, "conv-4");
        assert_eq!(plan1.next_high_watermark_conv_id.as_deref(), Some("conv-5"));
        assert_eq!(
            plan1.next_oldest_backfilled_conv_id.as_deref(),
            Some("conv-4")
        );
        assert!(!plan1.marks_backfill_complete);

        let now = Utc::now();
        let cursor1 = store
            .record_backfill_sweep_success("chatgpt", "default", &plan1, 2, 900, now)
            .await
            .unwrap();
        assert_eq!(cursor1.total_synced_conversations, 2);
        assert!(!cursor1.backfill_complete);

        // Sweep 2 (new conv-6 arrived at head + continue tail backfill with batch_limit = 3):
        // Head gets ["conv-6"], tail gets ["conv-3", "conv-2"].
        let mut sidebar2 = vec![ProviderThreadSummary {
            id: "conv-6".to_string(),
            title: "Conversation 6".to_string(),
            url: "https://chatgpt.com/c/conv-6".to_string(),
            updated_at_hint: None,
        }];
        sidebar2.extend(sidebar.clone());

        let plan2 = BackfillSyncPlanner::plan_sweep(&sidebar2, Some(&cursor1), 3);
        assert_eq!(plan2.incremental_head_threads.len(), 1);
        assert_eq!(plan2.incremental_head_threads[0].id, "conv-6");
        assert_eq!(plan2.historical_tail_threads.len(), 2);
        assert_eq!(plan2.historical_tail_threads[0].id, "conv-3");
        assert_eq!(plan2.historical_tail_threads[1].id, "conv-2");
        assert!(!plan2.marks_backfill_complete);

        let cursor2 = store
            .record_backfill_sweep_success("chatgpt", "default", &plan2, 3, 900, now)
            .await
            .unwrap();

        // Sweep 3 (finishes tail ["conv-1"] and marks backfill_complete = true):
        let plan3 = BackfillSyncPlanner::plan_sweep(&sidebar2, Some(&cursor2), 3);
        assert!(plan3.incremental_head_threads.is_empty());
        assert_eq!(plan3.historical_tail_threads.len(), 1);
        assert_eq!(plan3.historical_tail_threads[0].id, "conv-1");
        assert!(plan3.marks_backfill_complete);

        let cursor3 = store
            .record_backfill_sweep_success("chatgpt", "default", &plan3, 1, 900, now)
            .await
            .unwrap();
        assert!(cursor3.backfill_complete);
        assert_eq!(cursor3.total_synced_conversations, 6);

        // Failure & backoff recording (e.g. non-interactive AuthFailed -32003):
        let failed = store
            .record_backfill_failure("claude", "work", "unauthenticated (-32003)", now)
            .await
            .unwrap();
        assert_eq!(failed.consecutive_failures, 1);
        assert_eq!(
            failed.last_error.as_deref(),
            Some("unauthenticated (-32003)")
        );
    }

    /// HBR8 (`specs/Chat-History-Sync-State.md` §4.4 invariant 1, §6.4): a
    /// chat session of a backfill provider is written only with its account
    /// key, of `id:<provider account id>` or `archived:<n>` form; a session of
    /// any other kind carries none. A written session creates its account's
    /// `chat_accounts` row, labelled with the request's label, and its
    /// `account_email` column is the account's label from then on.
    #[tokio::test]
    async fn test_upsert_requires_a_valid_account_key_for_backfill_chats() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();
        let t = "2026-10-20T08:00:00Z";
        let mut req = backfill_request("conv-k", t, t);
        req.account = None;
        assert!(
            matches!(
                store.upsert_session(&req).await,
                Err(ChatHistoryError::InvalidArgument(_))
            ),
            "a backfill provider's chat session needs its account key"
        );
        for bad in [
            "email:avery@example.test",
            "",
            "id:user-Ex4mpleAcc0untId00000001",
            "archived:0",
        ] {
            req.account = Some(ChatSessionAccount {
                account_key: bad.to_string(),
                label: None,
            });
            assert!(
                matches!(
                    store.upsert_session(&req).await,
                    Err(ChatHistoryError::InvalidArgument(_))
                ),
                "{bad:?} is not a gemini account key"
            );
        }
        let count = |sql: &'static str| {
            let pool = db.pool().clone();
            async move { sqlx::query(sql).fetch_one(&pool).await.unwrap().try_get::<i64, _>(0).unwrap() }
        };
        assert_eq!(
            count("SELECT COUNT(*) FROM chat_sessions").await,
            0,
            "nothing was written"
        );

        req.account = Some(ChatSessionAccount {
            account_key: "id:123456789012345678901".to_string(),
            label: Some("Avery@Example.TEST".to_string()),
        });
        let id = store.upsert_session(&req).await.unwrap();
        let session = store.get_session(&id).await.unwrap().unwrap();
        assert_eq!(
            session.account_key.as_deref(),
            Some("id:123456789012345678901")
        );
        assert_eq!(session.account_email(), Some("avery@example.test"));
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM chat_accounts WHERE provider = 'gemini' \
                 AND account_key = 'id:123456789012345678901' \
                 AND provider_account_id = '123456789012345678901' \
                 AND email = 'avery@example.test' AND archived_at IS NULL"
            )
            .await,
            1
        );

        let mut coding = backfill_request("conv-coding", t, t);
        coding
            .payload
            .extra_metadata
            .insert("session_kind".to_string(), "coding".to_string());
        assert!(
            matches!(
                store.upsert_session(&coding).await,
                Err(ChatHistoryError::InvalidArgument(_))
            ),
            "only chat sessions of the backfill providers carry an account"
        );
        coding.account = None;
        store.upsert_session(&coding).await.expect("a coding session needs no account");
    }

    fn backfill_request(
        conv_id: &str,
        created_at: &str,
        updated_at: &str,
    ) -> UpsertChatSessionRequest {
        UpsertChatSessionRequest {
            session_id: format!("gemini:work:{conv_id}"),
            provider: "gemini".to_string(),
            profile_name: "work".to_string(),
            provider_conversation_id: Some(conv_id.to_string()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            account: test_account("gemini"),
            source: None,
            created_at: created_at.to_string(),
            updated_at: updated_at.to_string(),
            payload: ChatConversationPayload {
                title: format!("Conversation {conv_id}"),
                provider_url: None,
                model: None,
                turns: sample_turns(),
                extra_metadata: BTreeMap::new(),
            },
        }
    }

    /// HBR3 (§6.6 "Resuming"): a resumed sweep skips the conversations with a
    /// source capture, of every profile, and no page-scraped row; the sweep
    /// state round-trips without touching the cursor columns, and creates the
    /// row for a pair that has none.
    #[tokio::test]
    async fn test_captured_ids_and_backfill_sweep_state() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();
        let t = "2026-10-20T08:00:00Z";
        let with_source = |mut req: UpsertChatSessionRequest| {
            req.source = Some(ChatSourceCapture {
                provider: req.provider.clone(),
                schema: "invented.capture/v1".to_string(),
                captured_at: t.to_string(),
                body: "{}".to_string(),
            });
            req
        };
        let captured = with_source(backfill_request("conv-a", t, t));
        store.upsert_session(&captured).await.unwrap();
        // The same conversation under a second profile is listed once.
        let mut second_profile = captured.clone();
        second_profile.session_id = "gemini:home:conv-a".to_string();
        second_profile.profile_name = "home".to_string();
        store.upsert_session(&second_profile).await.unwrap();
        store.upsert_session(&backfill_request("conv-scraped", t, t)).await.unwrap();
        let mut other_provider = with_source(backfill_request("conv-b", t, t));
        other_provider.provider = "chatgpt".to_string();
        other_provider.account = test_account("chatgpt");
        other_provider.session_id = "chatgpt:work:conv-b".to_string();
        store.upsert_session(&other_provider).await.unwrap();

        assert_eq!(
            store.captured_conversation_ids("gemini").await.unwrap(),
            vec!["conv-a".to_string()]
        );
        assert_eq!(
            store.captured_conversation_ids("chatgpt").await.unwrap(),
            vec!["conv-b".to_string()]
        );
        assert!(store.captured_conversation_ids("grok").await.unwrap().is_empty());

        assert_eq!(
            store.get_backfill_sweep_state("gemini", "work").await.unwrap(),
            BackfillSweepState::default()
        );
        let plan = BackfillSyncPlanner::plan_sweep(&[], None, 10);
        store
            .record_backfill_sweep_success("gemini", "work", &plan, 4, 900, Utc::now())
            .await
            .unwrap();
        let cursor = store.get_backfill_cursor("gemini", "work").await.unwrap();
        let throttled = BackfillSweepState {
            throttled_until: Some("2026-10-20T09:00:00Z".to_string()),
            last_outcome: Some("throttled".to_string()),
            deferred_count: 3,
        };
        store.record_backfill_sweep_outcome("gemini", "work", &throttled).await.unwrap();
        assert_eq!(
            store.get_backfill_sweep_state("gemini", "work").await.unwrap(),
            throttled
        );
        assert_eq!(
            store.get_backfill_cursor("gemini", "work").await.unwrap(),
            cursor
        );
        let cleared = BackfillSweepState {
            throttled_until: None,
            last_outcome: Some("ok".to_string()),
            deferred_count: 0,
        };
        store.record_backfill_sweep_outcome("gemini", "work", &cleared).await.unwrap();
        assert_eq!(
            store.get_backfill_sweep_state("gemini", "work").await.unwrap(),
            cleared
        );

        store
            .record_backfill_sweep_outcome("gemini", "fresh", &throttled)
            .await
            .unwrap();
        assert_eq!(
            store.get_backfill_sweep_state("gemini", "fresh").await.unwrap(),
            throttled
        );
        let fresh = store.get_backfill_cursor("gemini", "fresh").await.unwrap().unwrap();
        assert_eq!(fresh.total_synced_conversations, 0);
        assert_eq!(fresh.consecutive_failures, 0);
    }

    #[test]
    fn test_chat_timestamp_normalization() {
        assert_eq!(
            normalize_chat_timestamp("2026-10-16T03:58:07.752867+00:00"),
            "2026-10-16T03:58:07.752Z"
        );
        assert_eq!(
            normalize_chat_timestamp("2025-01-31T00:59:08.001781Z"),
            "2025-01-31T00:59:08.001Z"
        );
        assert_eq!(
            normalize_chat_timestamp("2026-10-16T05:00:00+02:00"),
            "2026-10-16T03:00:00.000Z"
        );
        // Unparseable input is preserved rather than dropped.
        assert_eq!(normalize_chat_timestamp("yesterday"), "yesterday");
        assert!(parse_chat_timestamp("").is_none());
    }

    /// A forced re-backfill must replace wrong (backfill-time) timestamps with
    /// the provider's, keep an `AgentAsk` origin, and every list must come
    /// back newest-first by real last activity even when stored strings mix
    /// offsets and precisions.
    #[tokio::test]
    async fn test_upsert_repairs_timestamps_and_lists_newest_first() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();

        // First backfill wrote the time the backfill ran for every row.
        let backfill_time = "2026-10-16T03:58:07.752867+00:00";
        for conv in ["c_old", "c_mid", "c_new"] {
            store
                .upsert_session(&backfill_request(conv, backfill_time, backfill_time))
                .await
                .unwrap();
        }
        // An agent consultation of the same provider conversation `c_mid`.
        sqlx::query("UPDATE chat_sessions SET origin_kind = 'agent_ask' WHERE session_id = ?")
            .bind("gemini:work:c_mid")
            .execute(db.pool())
            .await
            .unwrap();

        // Forced re-backfill with the provider's real times, in mixed formats.
        store
            .upsert_session(&backfill_request(
                "c_old",
                "2025-01-02T10:00:00.000001Z",
                "2025-01-03T10:00:00.5Z",
            ))
            .await
            .unwrap();
        store
            .upsert_session(&backfill_request(
                "c_mid",
                "2026-03-01T09:00:00+00:00",
                "2026-03-01T12:00:00+02:00",
            ))
            .await
            .unwrap();
        store
            .upsert_session(&backfill_request(
                "c_new",
                "2026-09-30T08:00:00Z",
                "2026-10-01T08:00:00Z",
            ))
            .await
            .unwrap();

        let old = store.get_session("gemini:work:c_old").await.unwrap().unwrap();
        assert_eq!(old.created_at, "2025-01-02T10:00:00.000Z");
        assert_eq!(old.updated_at, "2025-01-03T10:00:00.500Z");

        let mid = store.get_session("gemini:work:c_mid").await.unwrap().unwrap();
        assert_eq!(mid.created_at, "2026-03-01T09:00:00.000Z");
        assert_eq!(mid.updated_at, "2026-03-01T10:00:00.000Z");
        assert!(
            matches!(mid.origin, ChatOrigin::AgentAsk { .. }),
            "backfill must not reclassify an agent_ask session: {:?}",
            mid.origin
        );

        let listed = store
            .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 10)
            .await
            .unwrap();
        let order: Vec<&str> = listed.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "gemini:work:c_new",
                "gemini:work:c_mid",
                "gemini:work:c_old"
            ]
        );

        // Truncation keeps the newest rows, not the first rows scanned.
        let top = store
            .list_sessions(SessionKindFilter::All, ChatOriginFilter::All, None, 1)
            .await
            .unwrap();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].session_id, "gemini:work:c_new");
    }

    #[test]
    fn test_sort_sessions_newest_first_handles_mixed_formats() {
        let make = |id: &str, updated_at: &str| DecryptedChatSession {
            session_id: id.to_string(),
            provider: "claude".to_string(),
            profile_name: "default".to_string(),
            provider_conversation_id: None,
            origin: ChatOrigin::Human {
                surface: ChatSurface::Backfill,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            turn_count: 0,
            uncompressed_bytes: 0,
            compressed_bytes: 0,
            created_at: updated_at.to_string(),
            updated_at: updated_at.to_string(),
            summary: ChatSessionSummary {
                title: String::new(),
                preview_snippet: String::new(),
                model: None,
                tags: Vec::new(),
            },
            payload: ChatConversationPayload {
                title: String::new(),
                provider_url: None,
                model: None,
                turns: Vec::new(),
                extra_metadata: BTreeMap::new(),
            },
            account_key: None,
            account_label: None,
        };
        // Text order would put "+00:00" after "Z" within the same second and
        // rank "2026-10-16T03:00:00+02:00" (01:00 UTC) above 02:00 UTC.
        let mut sessions = vec![
            make("a", "2026-10-16T03:00:00+02:00"),
            make("b", "2026-10-16T02:00:00.000Z"),
            make("c", "not a date"),
            make("d", "2026-10-16T02:00:00.500000+00:00"),
        ];
        sort_sessions_newest_first(&mut sessions);
        let order: Vec<&str> = sessions.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(order, vec!["d", "b", "a", "c"]);
    }

    fn sample_source(body: &str) -> ChatSourceCapture {
        ChatSourceCapture {
            provider: "gemini".to_string(),
            schema: "gemini.batchexecute.hNvQHb/v1".to_string(),
            captured_at: "2026-10-16T12:00:00Z".to_string(),
            body: body.to_string(),
        }
    }

    /// The raw provider payload is sealed beside the turns, survives an
    /// upsert that carries no capture, is replaced by one that does, and is
    /// reported in the storage totals.
    #[tokio::test]
    async fn test_source_capture_roundtrip_and_retention() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();
        let session_id = "gemini:work:c_src";
        let first = sample_source(&format!("[[\"{}\"]]", "x".repeat(4096)));

        let mut req = backfill_request("c_src", "2026-10-01T00:00:00Z", "2026-10-02T00:00:00Z");
        req.source = Some(first.clone());
        store.upsert_session(&req).await.unwrap();
        assert_eq!(
            store.get_session_source(session_id).await.unwrap(),
            Some(first.clone())
        );

        // The capture is sealed: its plaintext never appears in the row.
        let raw: Vec<u8> =
            sqlx::query("SELECT encrypted_source_blob FROM chat_sessions WHERE session_id = ?")
                .bind(session_id)
                .fetch_one(db.pool())
                .await
                .unwrap()
                .try_get("encrypted_source_blob")
                .unwrap();
        assert!(!raw.windows(16).any(|w| w == b"xxxxxxxxxxxxxxxx"));

        // A re-sync without a capture (page-scraped) keeps the stored one,
        // even when the row's origin changes meanwhile.
        sqlx::query("UPDATE chat_sessions SET origin_kind = 'agent_ask' WHERE session_id = ?")
            .bind(session_id)
            .execute(db.pool())
            .await
            .unwrap();
        req.source = None;
        store.upsert_session(&req).await.unwrap();
        assert_eq!(
            store.get_session_source(session_id).await.unwrap(),
            Some(first)
        );

        let second = sample_source("[[\"newer\"]]");
        req.source = Some(second.clone());
        store.upsert_session(&req).await.unwrap();
        assert_eq!(
            store.get_session_source(session_id).await.unwrap(),
            Some(second.clone())
        );

        assert!(store.has_session_source(session_id).await.unwrap());
        // A session without a capture reads as `None`.
        store
            .upsert_session(&backfill_request(
                "c_plain",
                "2026-10-01T00:00:00Z",
                "2026-10-01T00:00:00Z",
            ))
            .await
            .unwrap();
        assert_eq!(
            store.get_session_source("gemini:work:c_plain").await.unwrap(),
            None
        );
        assert_eq!(
            store.get_session_source("gemini:work:missing").await.unwrap(),
            None
        );
        assert!(!store.has_session_source("gemini:work:c_plain").await.unwrap());
        assert!(!store.has_session_source("gemini:work:missing").await.unwrap());

        let totals = store.storage_totals().await.unwrap();
        assert_eq!(totals.len(), 1);
        let gemini = &totals[0];
        assert_eq!(gemini.provider, "gemini");
        assert_eq!(gemini.sessions, 2);
        assert_eq!(gemini.sessions_with_source, 1);
        let second_len = serde_json::to_vec(&second).unwrap().len() as u64;
        assert_eq!(gemini.source_uncompressed_bytes, second_len);
        assert!(gemini.source_compressed_bytes > 0);
        assert!(gemini.payload_uncompressed_bytes > 0);
    }

    /// A capture sealed for one session cannot be opened as another's: the
    /// AAD binds it to its session (and to the `source` role).
    #[tokio::test]
    async fn test_source_capture_is_bound_to_its_session() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();
        for conv in ["c_a", "c_b"] {
            let mut req = backfill_request(conv, "2026-10-01T00:00:00Z", "2026-10-01T00:00:00Z");
            req.source = Some(sample_source(&format!("{{\"conv\":\"{conv}\"}}")));
            store.upsert_session(&req).await.unwrap();
        }
        sqlx::query(
            "UPDATE chat_sessions SET encrypted_source_blob = \
             (SELECT encrypted_source_blob FROM chat_sessions WHERE session_id = 'gemini:work:c_a') \
             WHERE session_id = 'gemini:work:c_b'",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(store.get_session_source("gemini:work:c_b").await.is_err());
    }

    /// Turn citations round-trip through the sealed payload, and payloads
    /// written before citations existed still decode.
    #[tokio::test]
    async fn test_turn_citations_roundtrip_and_legacy_payloads() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();
        let mut req = backfill_request("c_cite", "2026-10-01T00:00:00Z", "2026-10-01T00:00:00Z");
        req.payload.turns[1].content =
            "Use the prefix key.[\\[1\\]](https://example.org/prefix)\n\n**Sources**\n\n1. [Prefix keys](https://example.org/prefix)".to_string();
        req.payload.turns[1].citations = vec![
            ChatCitation {
                index: 1,
                url: Some("https://example.org/prefix".to_string()),
                title: Some("Prefix keys".to_string()),
                cited_text: Some("Use the prefix key.".to_string()),
                kind: None,
            },
            ChatCitation {
                index: 2,
                url: None,
                title: Some("notes.md, passage 4".to_string()),
                cited_text: None,
                kind: Some("file".to_string()),
            },
        ];
        store.upsert_session(&req).await.unwrap();
        let loaded = store.get_session("gemini:work:c_cite").await.unwrap().unwrap();
        assert_eq!(loaded.payload.turns, req.payload.turns);

        // camelCase on the wire, empty lists and absent fields omitted.
        let json = serde_json::to_value(&loaded.payload.turns[1].citations[0]).unwrap();
        assert_eq!(json["citedText"], "Use the prefix key.");
        assert!(json.get("kind").is_none());
        let user_json = serde_json::to_value(&loaded.payload.turns[0]).unwrap();
        assert!(user_json.get("citations").is_none());

        let legacy: ChatTurn = serde_json::from_str(
            r#"{"turn_index":0,"role":"assistant","content":"hi","created_at":null,"model":null}"#,
        )
        .unwrap();
        assert!(legacy.citations.is_empty());
    }

    /// A session of a provider without accounts (not a backfill provider),
    /// so the same session id can be written as a chat and as a coding
    /// session. `kind` goes into the payload's `session_kind`, which decides
    /// the `session_kind` column.
    fn session_kind_request(kind: Option<&str>) -> UpsertChatSessionRequest {
        let mut extra_metadata = BTreeMap::new();
        if let Some(kind) = kind {
            extra_metadata.insert("session_kind".to_string(), kind.to_string());
        }
        UpsertChatSessionRequest {
            session_id: "sess-kind-1".to_string(),
            provider: "mistral".to_string(),
            profile_name: "default".to_string(),
            provider_conversation_id: Some("mistral-conv-1".to_string()),
            origin: ChatOrigin::Human {
                surface: ChatSurface::Cli,
            },
            cipher: ChatAeadCipher::Aes256Gcm,
            account: None,
            source: None,
            created_at: "2026-12-01T10:00:00Z".to_string(),
            updated_at: "2026-12-01T10:05:00Z".to_string(),
            payload: ChatConversationPayload {
                title: "Session kind binding".to_string(),
                provider_url: None,
                model: Some("mistral-large-kind-probe".to_string()),
                turns: sample_turns(),
                extra_metadata,
            },
        }
    }

    /// The row's `(encrypted_summary_blob, encrypted_payload_blob)`.
    async fn session_blobs(db: &Database, session_id: &str) -> (Vec<u8>, Vec<u8>) {
        let row = sqlx::query(
            "SELECT encrypted_summary_blob, encrypted_payload_blob FROM chat_sessions \
             WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
        (
            row.try_get("encrypted_summary_blob").unwrap(),
            row.try_get("encrypted_payload_blob").unwrap(),
        )
    }

    /// Overwrite the row's blobs with plain SQL, as a writer to the
    /// database file without the key can.
    async fn set_session_blobs(db: &Database, session_id: &str, summary: &[u8], payload: &[u8]) {
        sqlx::query(
            "UPDATE chat_sessions SET encrypted_summary_blob = ?, encrypted_payload_blob = ? \
             WHERE session_id = ?",
        )
        .bind(summary)
        .bind(payload)
        .bind(session_id)
        .execute(db.pool())
        .await
        .unwrap();
    }

    /// Whether `facets` counts the probe session's model, which it learns
    /// only by opening that session's summary.
    async fn facets_count_probe_model(
        store: &EncryptedChatHistoryStore,
        cache: &ChatModelFacetCache,
    ) -> bool {
        let facets = store.facets(cache).await.unwrap();
        facets.models.iter().any(|m| m.value == "mistral-large-kind-probe")
    }

    fn is_authentication_failure(result: &ChatHistoryResult<Option<DecryptedChatSession>>) -> bool {
        matches!(
            result,
            Err(ChatHistoryError::Crypto(CryptoError::Decryption))
        )
    }

    /// Issue 2026-11-30 (the AAD does not bind `session_kind`), spec
    /// `Encrypted-Chat-History-Database.md` § 2.1 and § 3.1: a writer to the
    /// database file who flips a row's plaintext `session_kind` column moves
    /// the session between the `kind` listings, so the AAD of both the
    /// summary and the payload binds `session_kind`, and the flipped row
    /// fails authentication.
    #[tokio::test]
    async fn flipped_session_kind_column_fails_authentication() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();
        let cache = ChatModelFacetCache::new();
        let id = "sess-kind-1";

        store.upsert_session(&session_kind_request(None)).await.unwrap();
        let stored = store.get_session(id).await.unwrap().expect("chat session stored");
        assert_eq!(stored.session_kind(), SessionKind::Chat);
        assert!(facets_count_probe_model(&store, &cache).await);

        // Control: the account label is a mutable routing column outside
        // the AAD; changing it still reads.
        sqlx::query("UPDATE chat_sessions SET account_email = 'relabelled@example.com'")
            .execute(db.pool())
            .await
            .unwrap();
        let relabelled = store.get_session(id).await.unwrap().expect("relabelled session reads");
        assert_eq!(
            relabelled.payload.extra_metadata.get("account_email").map(String::as_str),
            Some("relabelled@example.com")
        );

        // The attack: flip the kind column with plain SQL.
        let (chat_summary, chat_payload) = session_blobs(&db, id).await;
        sqlx::query("UPDATE chat_sessions SET session_kind = 'coding'")
            .execute(db.pool())
            .await
            .unwrap();
        let flipped = store.get_session(id).await;
        assert!(
            is_authentication_failure(&flipped),
            "a chat row whose session_kind column was flipped to coding must fail \
             authentication, got {flipped:?}"
        );
        let coding = store
            .list_sessions_filtered(
                SessionKindFilter::Coding,
                ChatOriginFilter::All,
                None,
                None,
                10,
            )
            .await
            .unwrap();
        assert!(
            coding.iter().all(|s| s.session_id != id),
            "the flipped chat session must not appear among coding sessions"
        );
        // The summary-only open of the model facet (with the cache filled
        // before the flip) no longer counts the session.
        assert!(!facets_count_probe_model(&store, &cache).await);

        // Each blob is bound on its own. Rewrite the row as a real coding
        // session, then put back one chat-sealed blob at a time: the row
        // fails authentication whichever blob is the chat one.
        store.upsert_session(&session_kind_request(Some("coding"))).await.unwrap();
        let (coding_summary, coding_payload) = session_blobs(&db, id).await;
        let coding_row = store.get_session(id).await.unwrap().expect("coding session reads");
        assert_eq!(coding_row.session_kind(), SessionKind::Coding);

        set_session_blobs(&db, id, &chat_summary, &coding_payload).await;
        let chat_summary_result = store.get_session(id).await;
        assert!(
            is_authentication_failure(&chat_summary_result),
            "a chat-sealed summary under a coding column must fail authentication, \
             got {chat_summary_result:?}"
        );

        set_session_blobs(&db, id, &coding_summary, &chat_payload).await;
        let chat_payload_result = store.get_session(id).await;
        assert!(
            is_authentication_failure(&chat_payload_result),
            "a chat-sealed payload under a coding column must fail authentication, \
             got {chat_payload_result:?}"
        );

        // Control: the coding row's own blobs read again.
        set_session_blobs(&db, id, &coding_summary, &coding_payload).await;
        assert!(store.get_session(id).await.unwrap().is_some());
    }

    /// Spec § 3.1: a row sealed under the `v1` AAD (before `session_kind`
    /// was bound) still opens, and its next write re-seals both blobs under
    /// `v2`, after which they open only under `v2`.
    #[tokio::test]
    async fn v1_sealed_session_opens_and_is_resealed_under_v2() {
        let db = Database::open_in_memory().await.unwrap();
        let store = EncryptedChatHistoryStore::open_with_master_key(
            db.pool().clone(),
            SymmetricKey::generate(),
        )
        .await
        .unwrap();
        let id = "sess-kind-1";
        let request = session_kind_request(None);
        store.upsert_session(&request).await.unwrap();

        let dek = store.keys.conversation_dek(id);
        let v2 = |role: &str| build_session_aad(role, id, "human", "chat", "mistral", 1);
        let v1 = |role: &str| build_session_aad_v1(role, id, "human", "mistral", 1);

        // Re-seal the stored blobs under `v1`, as a store written before
        // `v2` holds them.
        let (summary, payload) = session_blobs(&db, id).await;
        let reseal_v1 = |blob: &[u8], role: &str| {
            let plain = decrypt_and_decompress_bytes(&dek, blob, &v2(role)).unwrap();
            compress_and_encrypt_bytes(ChatAeadCipher::Aes256Gcm, &dek, &plain, &v1(role))
                .unwrap()
                .0
        };
        let v1_summary = reseal_v1(&summary, "summary");
        let v1_payload = reseal_v1(&payload, "payload");
        assert!(decrypt_and_decompress_bytes(&dek, &v1_summary, &v2("summary")).is_err());
        assert!(decrypt_and_decompress_bytes(&dek, &v1_payload, &v2("payload")).is_err());
        set_session_blobs(&db, id, &v1_summary, &v1_payload).await;

        // The `v1` row still opens: the full read and the summary-only read.
        let opened = store.get_session(id).await.unwrap().expect("v1 row opens");
        assert_eq!(opened.payload.title, request.payload.title);
        assert!(facets_count_probe_model(&store, &ChatModelFacetCache::new()).await);

        // Its next write re-seals it under `v2` only.
        store.upsert_session(&request).await.unwrap();
        let (summary, payload) = session_blobs(&db, id).await;
        for (role, blob) in [("summary", &summary), ("payload", &payload)] {
            assert!(
                decrypt_and_decompress_bytes(&dek, blob, &v2(role)).is_ok(),
                "the rewritten {role} opens under v2"
            );
            assert!(
                decrypt_and_decompress_bytes(&dek, blob, &v1(role)).is_err(),
                "the rewritten {role} no longer opens under v1"
            );
        }
        assert!(store.get_session(id).await.unwrap().is_some());
    }
}
