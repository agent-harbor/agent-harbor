// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `AHRE` recipient envelope for `.ahr` recordings — Sensitive Data
//! Sources SDS4.
//!
//! Normative text: `specs/Encrypted-Chat-History-Database.md` § 3.2 ("`.ahr`
//! Recording Archive Encryption at Rest (`AHRE` v1 Envelope)") and §
//! "Lockable history key".
//!
//! **Status: library only.** No writer calls [`seal_recording`]: every
//! recording is written as a plain `AHRC` stream, and no production code
//! provisions a recipient key (the same spec's § "Known Defects", item 6).
//! Only `crate::coding_transcript` reads through [`open_recording`]. The
//! envelope seals a complete stream in one call, so a writer that appends
//! blocks while a session runs cannot use it as it stands.
//!
//! Two more limits stand in the way of reading through it as it is:
//! - [`open_recording`] reads the whole file into memory with no bound, and
//!   [`unseal_recording`] then copies a plain file again (or holds the
//!   ciphertext and the plaintext together), before any length limit of the
//!   `AHRC` reader applies. A sealed reader must read and authenticate block
//!   by block instead.
//! - [`unseal_recording`] passes any plain `AHRC` file through. That keeps old
//!   recordings readable, and it is also the downgrade path: once recordings
//!   are sealed, a reader that expects a sealed recording must refuse a plain
//!   one, or a planted `AHRC` file reads as genuine.
//!
//! An `.ahr` recording is a stream of Brotli-compressed blocks, each prefixed
//! with the `AHRC` magic (`crate::format::AHR_MAGIC`). SDS4 seals a recording
//! **to the history database's X25519 recipient public key** rather than to a
//! symmetric key, so a recorder that writes while history is locked never
//! holds a key that could decrypt a past recording — it has only the public
//! key. The sealed file is wrapped in an `AHRE` envelope:
//!
//! ```text
//! ┌──────────────┬────────────┬──────────────────────────────────────────────┐
//! │ magic:"AHRE" │ version: 1 │ wrap::seal_to_recipient blob over AHRC stream │
//! │   (4 bytes)  │  (1 byte)  │  (u32 wrapped_len || wrapped_dek || aead_blob)│
//! └──────────────┴────────────┴──────────────────────────────────────────────┘
//! ```
//!
//! The reader **dispatches on the first four bytes**: `AHRE` is unsealed with
//! the recipient private key; `AHRC` (the legacy, unsealed recording) is
//! returned unchanged, so old recordings replay without any migration. This is
//! the recipient-keyed sibling of the symmetric `AHRE` envelope in
//! `ah-local-db`'s `chat_history` module (which seals to a per-session DEK);
//! the two share the magic and the "dispatch on magic, pass legacy through"
//! contract but seal to different key kinds.

use std::io::Cursor;
use std::path::Path;

use ah_vault_crypto::wrap::{self, RecipientKeypair, RecipientPublicKey};

use crate::reader::AhrReader;

/// The `AHRE` envelope magic, ASCII `"AHRE"`. The legacy recording magic
/// `AHRC` is `crate::format::AHR_MAGIC` written little-endian, i.e. the ASCII
/// bytes below with a `C` last byte.
pub const AHRE_MAGIC: [u8; 4] = *b"AHRE";
/// The legacy (unsealed) recording magic, ASCII `"AHRC"`.
pub const AHRC_MAGIC: [u8; 4] = *b"AHRC";
/// The `AHRE` envelope version this module writes and accepts.
pub const AHRE_VERSION: u8 = 1;

/// AEAD additional-authenticated-data binding a sealed recording to its
/// purpose, so a blob sealed for another purpose cannot be replayed as a
/// recording. Pass-through for legacy files does not use it.
const AHRE_AAD: &[u8] = b"AH/chat-history/ahr-recipient/v1";

/// Errors of the `AHRE` recipient envelope.
#[derive(Debug, thiserror::Error)]
pub enum RecordingSealError {
    /// The recording bytes are too short or carry an unknown magic/version.
    #[error("malformed recording envelope: {0}")]
    Malformed(String),
    /// Sealing or opening under the recipient key failed (wrong key or tamper).
    #[error("recording envelope crypto error: {0}")]
    Crypto(#[from] ah_vault_crypto::error::CryptoError),
    /// Reading the recording file failed.
    #[error("recording I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result alias for the `AHRE` recipient envelope.
pub type RecordingSealResult<T> = Result<T, RecordingSealError>;

/// Seal a raw `AHRC` recording stream to a recipient public key, producing an
/// `AHRE` envelope.
///
/// `raw_ahrc_bytes` must be a complete `AHRC` block stream (what the recorder
/// writes). The caller holds only the public key while history is locked.
pub fn seal_recording(
    recipient: &RecipientPublicKey,
    raw_ahrc_bytes: &[u8],
) -> RecordingSealResult<Vec<u8>> {
    let sealed = wrap::seal_to_recipient(recipient, raw_ahrc_bytes, AHRE_AAD)?;
    let mut out = Vec::with_capacity(5 + sealed.len());
    out.extend_from_slice(&AHRE_MAGIC);
    out.push(AHRE_VERSION);
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Whether `bytes` begin with the `AHRE` envelope magic.
pub fn is_sealed(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[..4] == AHRE_MAGIC
}

/// Return the raw `AHRC` recording stream from `bytes`, dispatching on magic:
///
/// - `AHRE`: unseal with `recipient` (required; a sealed recording cannot be
///   read without the private key, which needs the passphrase to recover).
/// - `AHRC` (or empty): return the bytes unchanged — legacy recordings replay
///   without migration.
///
/// Fails closed on an `AHRE` file when no `recipient` is supplied or the key is
/// wrong, and on an unknown magic.
pub fn unseal_recording(
    bytes: &[u8],
    recipient: Option<&RecipientKeypair>,
) -> RecordingSealResult<Vec<u8>> {
    // Legacy, unsealed recording (or an empty stream): pass through unchanged,
    // so old `AHRC` recordings replay without any migration.
    if bytes.is_empty() || (bytes.len() >= 4 && bytes[..4] == AHRC_MAGIC) {
        return Ok(bytes.to_vec());
    }
    if !is_sealed(bytes) {
        return Err(RecordingSealError::Malformed(format!(
            "unrecognized recording magic (expected AHRC or AHRE); got {:02x?}",
            &bytes[..4.min(bytes.len())]
        )));
    }
    if bytes.len() < 5 {
        return Err(RecordingSealError::Malformed(
            "truncated AHRE header (< 5 bytes)".to_string(),
        ));
    }
    let version = bytes[4];
    if version != AHRE_VERSION {
        return Err(RecordingSealError::Malformed(format!(
            "unsupported AHRE version {version}"
        )));
    }
    let recipient = recipient.ok_or_else(|| {
        RecordingSealError::Malformed(
            "a sealed AHRE recording needs the recipient private key (history is locked)"
                .to_string(),
        )
    })?;
    let plaintext = wrap::open_sealed(recipient, &bytes[5..], AHRE_AAD)?;
    Ok(plaintext)
}

/// Read a recording file, dispatching on magic, and return an [`AhrReader`]
/// over the (possibly unsealed) `AHRC` stream. Legacy `AHRC` files read
/// exactly as before; an `AHRE` file is unsealed in memory with `recipient`.
pub fn open_recording(
    path: &Path,
    recipient: Option<&RecipientKeypair>,
) -> RecordingSealResult<AhrReader<Cursor<Vec<u8>>>> {
    let bytes = std::fs::read(path)?;
    let ahrc = unseal_recording(&bytes, recipient)?;
    Ok(AhrReader::from_reader(Cursor::new(ahrc)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{RecData, Record};
    use crate::reader::AhrReader;
    use crate::writer::{AhrWriter, WriterConfig};
    use std::io::Write as _;

    /// Build a tiny real `AHRC` recording (one data record) in a temp file and
    /// return its raw bytes.
    fn make_ahrc_recording(payload: &[u8]) -> (tempfile::TempDir, std::path::PathBuf, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recording.ahr");
        {
            let mut writer = AhrWriter::create(&path, WriterConfig::default()).unwrap();
            writer
                .append_record(Record::Data(RecData::new(1, 0, payload.to_vec())))
                .unwrap();
            writer.finalize().unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        // Sanity: the recorder wrote the legacy AHRC magic first.
        assert_eq!(&bytes[..4], &AHRC_MAGIC, "fixture must start with AHRC");
        (dir, path, bytes)
    }

    /// The decoded event-data bytes of a recording (every `Data` record's
    /// payload concatenated). The `.ahr` block stream is Brotli-compressed, so
    /// the plaintext is recovered by the reader, not by scanning raw bytes.
    fn decoded_data(path: &std::path::Path, recipient: Option<&RecipientKeypair>) -> Vec<u8> {
        let mut reader = open_recording(path, recipient).unwrap();
        let mut out = Vec::new();
        for event in reader.read_all_events().unwrap() {
            if let crate::ahr_events::AhrEvent::Data { data, .. } = event {
                out.extend_from_slice(&data);
            }
        }
        out
    }

    #[test]
    fn sealed_recording_hides_plaintext_and_opens_with_the_recipient() {
        let secret = b"the-grey-heron-stalks-a-fish-SECRET";
        let (dir, path, raw) = make_ahrc_recording(secret);

        // Non-vacuous baseline: a legacy AHRC recording exposes the event bytes
        // to anyone who can read the file (the Brotli stream decompresses to
        // the plaintext the reader returns).
        assert!(
            contains(&decoded_data(&path, None), secret),
            "a legacy recording must expose the payload through the reader"
        );

        let recipient = RecipientKeypair::generate();
        let sealed = seal_recording(&recipient.public(), &raw).unwrap();
        let sealed_path = dir.path().join("recording.ahre");
        std::fs::File::create(&sealed_path).unwrap().write_all(&sealed).unwrap();

        // Envelope shape.
        assert_eq!(&sealed[..4], &AHRE_MAGIC);
        assert_eq!(sealed[4], AHRE_VERSION);
        assert!(is_sealed(&sealed));

        // Ciphertext at rest: neither the compressed stream nor the secret
        // appears in the sealed envelope — the sealed bytes are not the AHRC
        // stream, and the (post-decompression) secret is absent.
        assert!(
            !contains(&sealed, secret),
            "sealed recording must not leak the payload"
        );
        assert!(
            !contains(&sealed, &raw[8..raw.len().min(40)]),
            "sealed bytes must not be the plaintext AHRC block stream"
        );

        // Without the key, the sealed recording cannot even be opened, so its
        // events are unreachable (the real at-rest protection).
        assert!(open_recording(&sealed_path, None).is_err());
        let other = RecipientKeypair::generate();
        assert!(open_recording(&sealed_path, Some(&other)).is_err());

        // The intended recipient unseals to exactly the original AHRC stream,
        // and the reader then yields the original event bytes.
        let opened = unseal_recording(&sealed, Some(&recipient)).unwrap();
        assert_eq!(opened, raw);
        assert!(
            contains(&decoded_data(&sealed_path, Some(&recipient)), secret),
            "the recipient recovers the original event bytes"
        );
    }

    #[test]
    fn legacy_ahrc_reads_through_the_same_reader_unchanged() {
        let (dir, path, raw) = make_ahrc_recording(b"legacy body");

        // unseal_recording passes a legacy AHRC file through unchanged, with or
        // without a recipient.
        assert_eq!(unseal_recording(&raw, None).unwrap(), raw);
        let recipient = RecipientKeypair::generate();
        assert_eq!(unseal_recording(&raw, Some(&recipient)).unwrap(), raw);

        // open_recording over the legacy file yields the same records as the
        // plain file reader.
        let mut via_open = open_recording(&path, None).unwrap();
        let events_open = via_open.read_all_events().unwrap();
        let mut via_file = AhrReader::new(&path).unwrap();
        let events_file = via_file.read_all_events().unwrap();
        assert_eq!(events_open.len(), events_file.len());
        assert!(
            !events_open.is_empty(),
            "the fixture has at least one event"
        );

        // And a sealed copy of the same recording, once unsealed, replays to
        // the same events.
        let sealed = seal_recording(&recipient.public(), &raw).unwrap();
        let sealed_path = dir.path().join("recording.ahre");
        std::fs::File::create(&sealed_path).unwrap().write_all(&sealed).unwrap();
        let mut via_sealed = open_recording(&sealed_path, Some(&recipient)).unwrap();
        let events_sealed = via_sealed.read_all_events().unwrap();
        assert_eq!(events_sealed.len(), events_file.len());
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }
}
