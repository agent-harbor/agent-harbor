// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests of the Screen Activity Archive store (SDS16).
//!
//! # Mock justification
//!
//! None. These tests run against the real filesystem (`tempfile`), the real
//! `ah-vault-crypto` sealing, and the real page-encrypted SQLCipher index —
//! no mock, stub or fake. The only invented material is fixture text and
//! passphrases (no real account names, emails, keys or tokens). The index
//! databases live in a `TempDir`, never the real `$HOME`/XDG state, and no
//! real daemon, keyring or session bus is touched.

use ah_screen_archive::{
    Archive, ChainBreak, ScreenActivityIndex, ScreenEntry, TrustMode, chunk, ingest,
};
use ah_vault_crypto::wrap::RecipientKeypair;
use chrono::{DateTime, Duration, Utc};

/// A test-only passphrase. Invented; not a real credential.
const PASSPHRASE: &[u8] = b"sds16-archive-test-passphrase-not-a-real-secret";

fn entry(text: &str, title: &str, when: DateTime<Utc>) -> ScreenEntry {
    ScreenEntry {
        entry_id: ScreenEntry::random_id(),
        captured_at: when,
        app_id: Some("org.example.Fixture".into()),
        app_name: "Fixture".into(),
        window_title: Some(title.into()),
        url: None,
        text: text.into(),
        text_source: ah_screen_archive::EntryTextSource::Accessibility,
        session: None,
        preceding_action: None,
        keyframe_png: None,
    }
}

/// Append one chunk holding a single entry whose text and title are `word`.
fn append_word(writer: &mut ah_screen_archive::ChunkWriter, word: &str) {
    let now = Utc::now();
    let entries = [entry(word, word, now)];
    writer.append(&entries, now, now).expect("append chunk");
}

/// SAA-AREQ4 / SDS16 test 1: the capture process, holding only the archive
/// public key, cannot decrypt a chunk it wrote; the daemon, after unlock, can.
///
/// Non-vacuous: the daemon decrypt is asserted to recover the fixture secret.
/// Falsifying mutation (verified during development, then reverted): replacing
/// the capture-side keypair with the real `unlocked.recipient` makes the
/// `is_err()` assertion fail — i.e. handing the private key to the capture
/// process would let it decrypt.
#[test]
fn test_capture_process_cannot_decrypt_own_chunks() {
    let base = tempfile::tempdir().unwrap();
    let archive = Archive::create(base.path(), TrustMode::Personal, PASSPHRASE).unwrap();

    // The capture process holds ONLY the public key.
    let public = archive.recipient_public();
    let mut writer = archive.writer().unwrap();
    const SECRET: &str = "capture-side-secret-onyx-7731";
    let now = Utc::now();
    writer.append(&[entry(SECRET, "note", now)], now, now).unwrap();

    let chunk_path = archive.chunks_dir().join(chunk::chunk_file_name(0));
    let bytes = std::fs::read(&chunk_path).unwrap();

    // The strongest thing the capture process can attempt with only the public
    // key is to treat the 32 public bytes as a secret — a different keypair
    // that cannot open the chunk. A freshly generated keypair also cannot.
    let public_as_secret = RecipientKeypair::from_secret_bytes(public.to_bytes());
    assert!(
        chunk::open_chunk(&public_as_secret, &bytes).is_err(),
        "capture process opened its own chunk with only the public key"
    );
    assert!(
        chunk::open_chunk(&RecipientKeypair::generate(), &bytes).is_err(),
        "an unrelated keypair opened the chunk"
    );

    // The daemon, after unlock, CAN decrypt — and recovers the secret.
    let unlocked = archive.unlock(PASSPHRASE).unwrap();
    let (_header, entries) = chunk::open_chunk(&unlocked.recipient, &bytes).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].text, SECRET);
}

/// SDS16 test 2a: deleting a chunk file is reported on ingest, and nothing
/// after the gap is ingested.
#[tokio::test]
async fn test_chunk_deletion_detected() {
    let base = tempfile::tempdir().unwrap();
    let archive = Archive::create(base.path(), TrustMode::Personal, PASSPHRASE).unwrap();
    let mut writer = archive.writer().unwrap();
    for word in ["alpha", "bravo", "charlie", "delta", "echo"] {
        append_word(&mut writer, word);
    }

    // Delete chunk 2 ("charlie").
    std::fs::remove_file(archive.chunks_dir().join(chunk::chunk_file_name(2))).unwrap();

    let unlocked = archive.unlock(PASSPHRASE).unwrap();
    let index = ScreenActivityIndex::open(&archive.index_path(), unlocked.history_key.clone())
        .await
        .unwrap();
    let error = ingest::ingest_pending(&archive, &unlocked, &index)
        .await
        .expect_err("a deleted chunk must be reported");
    assert!(
        matches!(
            error,
            ah_screen_archive::ArchiveError::Chain(ChainBreak::MissingChunk {
                expected: 2,
                found: 3
            })
        ),
        "unexpected error: {error}"
    );

    // Chunks before the gap are ingested; nothing after it is.
    assert_eq!(index.search("alpha").await.unwrap().len(), 1);
    assert_eq!(index.search("bravo").await.unwrap().len(), 1);
    assert!(index.search("charlie").await.unwrap().is_empty());
    assert!(
        index.search("delta").await.unwrap().is_empty(),
        "an entry after the gap was silently accepted"
    );
    assert!(index.search("echo").await.unwrap().is_empty());
}

/// SDS16 test 2b: reordering chunk files is reported on ingest.
#[tokio::test]
async fn test_chunk_reordering_detected() {
    let base = tempfile::tempdir().unwrap();
    let archive = Archive::create(base.path(), TrustMode::Personal, PASSPHRASE).unwrap();
    let mut writer = archive.writer().unwrap();
    for word in ["alpha", "bravo", "charlie", "delta", "echo"] {
        append_word(&mut writer, word);
    }

    // Swap the bytes of chunk 1 and chunk 3: each now sits in the other's slot.
    let p1 = archive.chunks_dir().join(chunk::chunk_file_name(1));
    let p3 = archive.chunks_dir().join(chunk::chunk_file_name(3));
    let b1 = std::fs::read(&p1).unwrap();
    let b3 = std::fs::read(&p3).unwrap();
    std::fs::write(&p1, &b3).unwrap();
    std::fs::write(&p3, &b1).unwrap();

    let unlocked = archive.unlock(PASSPHRASE).unwrap();
    let index = ScreenActivityIndex::open(&archive.index_path(), unlocked.history_key.clone())
        .await
        .unwrap();
    let error = ingest::ingest_pending(&archive, &unlocked, &index)
        .await
        .expect_err("reordered chunks must be reported");
    assert!(
        matches!(
            error,
            ah_screen_archive::ArchiveError::Chain(
                ChainBreak::ReorderedChunk { .. } | ChainBreak::BrokenLink { .. }
            )
        ),
        "unexpected error: {error}"
    );

    // Only chunk 0 (before the first swapped slot) was ingested.
    assert_eq!(index.search("alpha").await.unwrap().len(), 1);
    assert!(index.search("charlie").await.unwrap().is_empty());
    assert!(index.search("echo").await.unwrap().is_empty());
}

/// SDS16 test 3: retention removes whole chunks past the age or size limit,
/// from disk AND from the search index.
#[tokio::test]
async fn test_retention_removes_chunks_and_index_rows() {
    // --- Age retention ---
    let base = tempfile::tempdir().unwrap();
    let archive = Archive::create(base.path(), TrustMode::Personal, PASSPHRASE).unwrap();
    let mut writer = archive.writer().unwrap();
    // Chunk 0 is old; chunks 1-2 are recent.
    let old = Utc::now() - Duration::days(100);
    let recent = Utc::now();
    writer.append(&[entry("ancientword", "old", old)], old, old).unwrap();
    writer.append(&[entry("freshword", "new1", recent)], recent, recent).unwrap();
    writer.append(&[entry("newestword", "new2", recent)], recent, recent).unwrap();

    let unlocked = archive.unlock(PASSPHRASE).unwrap();
    let index = ScreenActivityIndex::open(&archive.index_path(), unlocked.history_key.clone())
        .await
        .unwrap();
    ingest::ingest_pending(&archive, &unlocked, &index).await.unwrap();
    assert_eq!(index.entry_count().await.unwrap(), 3);
    assert_eq!(index.search("ancientword").await.unwrap().len(), 1);

    let report = ingest::sweep(
        &archive,
        &index,
        ah_screen_archive::RetentionPolicy {
            max_age: Some(Duration::days(30)),
            max_total_bytes: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(report.evicted_chunks, vec![0]);
    assert_eq!(report.removed_entries, 1);
    // Gone from disk.
    assert!(!archive.chunks_dir().join(chunk::chunk_file_name(0)).exists());
    assert!(archive.chunks_dir().join(chunk::chunk_file_name(1)).exists());
    // Gone from search; the recent entries remain.
    assert!(index.search("ancientword").await.unwrap().is_empty());
    assert_eq!(index.search("freshword").await.unwrap().len(), 1);
    assert_eq!(index.search("newestword").await.unwrap().len(), 1);

    // Re-ingest after retention must not resurrect the retired chunk nor fail
    // the chain (the retained-from anchor covers the retired prefix).
    let again = ingest::ingest_pending(&archive, &unlocked, &index).await.unwrap();
    assert_eq!(again.applied, 0);
    assert_eq!(index.entry_count().await.unwrap(), 2);

    // --- Size retention ---
    let base2 = tempfile::tempdir().unwrap();
    let archive2 = Archive::create(base2.path(), TrustMode::Personal, PASSPHRASE).unwrap();
    let mut writer2 = archive2.writer().unwrap();
    let now = Utc::now();
    for word in ["size0", "size1", "size2", "size3"] {
        writer2.append(&[entry(word, word, now)], now, now).unwrap();
    }
    // Budget for the two newest chunks only, forcing the two oldest out.
    let sizes: Vec<u64> = (0..4)
        .map(|seq| {
            std::fs::metadata(archive2.chunks_dir().join(chunk::chunk_file_name(seq)))
                .unwrap()
                .len()
        })
        .collect();
    let budget = sizes[2] + sizes[3];

    let unlocked2 = archive2.unlock(PASSPHRASE).unwrap();
    let index2 = ScreenActivityIndex::open(&archive2.index_path(), unlocked2.history_key.clone())
        .await
        .unwrap();
    ingest::ingest_pending(&archive2, &unlocked2, &index2).await.unwrap();

    let report2 = ingest::sweep(
        &archive2,
        &index2,
        ah_screen_archive::RetentionPolicy {
            max_age: None,
            max_total_bytes: Some(budget),
        },
    )
    .await
    .unwrap();
    assert_eq!(report2.evicted_chunks, vec![0, 1]);
    assert!(!archive2.chunks_dir().join(chunk::chunk_file_name(0)).exists());
    assert!(!archive2.chunks_dir().join(chunk::chunk_file_name(1)).exists());
    assert!(archive2.chunks_dir().join(chunk::chunk_file_name(2)).exists());
    assert!(index2.search("size0").await.unwrap().is_empty());
    assert!(index2.search("size1").await.unwrap().is_empty());
    assert_eq!(index2.search("size2").await.unwrap().len(), 1);
    assert_eq!(index2.search("size3").await.unwrap().len(), 1);
}

/// SDS16 ciphertext-at-rest: an invented secret written into a chunk appears
/// nowhere in the chunk's bytes (neither the sealed body nor the plaintext
/// header). Non-vacuous: the same secret IS recovered after unlock.
#[test]
fn test_secret_is_ciphertext_at_rest() {
    let base = tempfile::tempdir().unwrap();
    let archive = Archive::create(base.path(), TrustMode::Personal, PASSPHRASE).unwrap();
    let mut writer = archive.writer().unwrap();
    const SECRET: &str = "ciphertext-at-rest-secret-indigo-9042";
    let now = Utc::now();
    writer.append(&[entry(SECRET, SECRET, now)], now, now).unwrap();

    let bytes = std::fs::read(archive.chunks_dir().join(chunk::chunk_file_name(0))).unwrap();
    assert!(
        !contains(&bytes, SECRET.as_bytes()),
        "the fixture secret is in the chunk at rest"
    );

    // Non-vacuous: the daemon recovers it after unlock.
    let unlocked = archive.unlock(PASSPHRASE).unwrap();
    let (_h, entries) = chunk::open_chunk(&unlocked.recipient, &bytes).unwrap();
    assert_eq!(entries[0].text, SECRET);
}

/// SDS16: per-trust-mode archives use distinct keys and are mutually
/// unreadable. A key minted for one mode cannot open another's chunk.
#[test]
fn test_trust_modes_use_distinct_keys_and_are_mutually_unreadable() {
    let base = tempfile::tempdir().unwrap();
    let personal = Archive::create(base.path(), TrustMode::Personal, b"pass-personal").unwrap();
    let agent = Archive::create(base.path(), TrustMode::AgentSession, b"pass-agent").unwrap();
    let org = Archive::create(base.path(), TrustMode::OrgMonitored, b"pass-org").unwrap();

    // Distinct public keys.
    let keys = [
        personal.recipient_public_bytes(),
        agent.recipient_public_bytes(),
        org.recipient_public_bytes(),
    ];
    assert_ne!(keys[0], keys[1]);
    assert_ne!(keys[0], keys[2]);
    assert_ne!(keys[1], keys[2]);

    // Write one chunk to each archive.
    let now = Utc::now();
    for (archive, word) in [
        (&personal, "personalword"),
        (&agent, "agentword"),
        (&org, "orgword"),
    ] {
        let mut writer = archive.writer().unwrap();
        writer.append(&[entry(word, word, now)], now, now).unwrap();
    }

    let personal_chunk =
        std::fs::read(personal.chunks_dir().join(chunk::chunk_file_name(0))).unwrap();
    let agent_chunk = std::fs::read(agent.chunks_dir().join(chunk::chunk_file_name(0))).unwrap();

    let personal_keys = personal.unlock(b"pass-personal").unwrap();
    let agent_keys = agent.unlock(b"pass-agent").unwrap();
    let org_keys = org.unlock(b"pass-org").unwrap();

    // The owner opens its own chunk.
    assert!(chunk::open_chunk(&personal_keys.recipient, &personal_chunk).is_ok());

    // No other mode's key opens the personal chunk.
    assert!(chunk::open_chunk(&agent_keys.recipient, &personal_chunk).is_err());
    assert!(chunk::open_chunk(&org_keys.recipient, &personal_chunk).is_err());
    // And the personal key cannot open the agent chunk.
    assert!(chunk::open_chunk(&personal_keys.recipient, &agent_chunk).is_err());
}

/// A naive substring search over bytes.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}
