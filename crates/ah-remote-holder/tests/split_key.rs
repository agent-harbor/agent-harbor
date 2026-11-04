// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS20 acceptance test `test_split_key_neither_share_alone_decrypts`.
//!
//! Neither the local share nor the holder share alone opens the archive; both
//! together do. This test uses no mocks: the read key, the 2-of-2 Shamir split,
//! the key-committing AEAD and the reconstruction are all the genuine landed
//! crypto. The sealed entry is written to a real file and read back (the real
//! filesystem), to exercise the at-rest path rather than only in-memory bytes.

use ah_remote_holder::split_key::{open_entry_with_shares, reconstruct, seal_entry_with_split_key};
use std::io::{Read, Write};

#[test]
fn test_split_key_neither_share_alone_decrypts() {
    // An invented archive-entry secret; never printed.
    let secret = b"an archive entry body with an invented sentinel: SDS20-split-key";
    let aad = b"AH/archive/entry/v1|fixture";

    // Seal the entry: a fresh read key seals it, then the read key is split
    // 2-of-2 into a local share and a holder share. The read key is dropped
    // inside `seal_entry_with_split_key` — only the two shares together recover
    // it.
    let (split, sealed) = seal_entry_with_split_key(secret, aad).expect("seal");

    // Round-trip the sealed bytes through a real file.
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("entry.sealed");
    {
        let mut f = std::fs::File::create(&path).expect("create");
        f.write_all(&sealed).expect("write");
        f.sync_all().ok();
    }
    let mut on_disk = Vec::new();
    std::fs::File::open(&path)
        .expect("open")
        .read_to_end(&mut on_disk)
        .expect("read");
    assert_eq!(on_disk, sealed, "the sealed bytes survive the round-trip");

    // The invented secret must not appear in the ciphertext at rest.
    assert!(
        !contains_subslice(&on_disk, secret),
        "the secret must not be present in the ciphertext"
    );

    // --- Positive control: both shares together open the entry ------------
    let opened = open_entry_with_shares(
        &[split.local_share.as_slice(), split.holder_share.as_slice()],
        &on_disk,
        aad,
    )
    .expect("both shares reconstruct the read key and open the entry");
    assert_eq!(opened, secret, "both shares recover the exact secret");

    // The true read key, reconstructed from both shares, for comparison below.
    let full_key = reconstruct(&[split.local_share.as_slice(), split.holder_share.as_slice()])
        .expect("full key");

    // --- Negative control (a): the LOCAL share alone cannot decrypt -------
    // Reconstructing from one 2-of-2 share yields a *different* key (not the
    // true read key), and the key-committing AEAD rejects it. We assert both:
    // the derived key genuinely differs (so the failure is not for some
    // unrelated reason), and opening fails closed.
    let local_only_key =
        reconstruct(&[split.local_share.as_slice()]).expect("single-share reconstruction");
    assert_ne!(
        local_only_key.as_bytes(),
        full_key.as_bytes(),
        "the local share alone must not reconstruct the true read key"
    );
    assert!(
        open_entry_with_shares(&[split.local_share.as_slice()], &on_disk, aad).is_err(),
        "the local share alone must not open the entry"
    );

    // --- Negative control (b): the HOLDER share alone cannot decrypt ------
    let holder_only_key =
        reconstruct(&[split.holder_share.as_slice()]).expect("single-share reconstruction");
    assert_ne!(
        holder_only_key.as_bytes(),
        full_key.as_bytes(),
        "the holder share alone must not reconstruct the true read key"
    );
    assert!(
        open_entry_with_shares(&[split.holder_share.as_slice()], &on_disk, aad).is_err(),
        "the holder share alone must not open the entry"
    );

    // Sanity: the two shares are distinct material.
    assert_ne!(split.local_share, split.holder_share);
}

/// Whether `haystack` contains `needle` as a contiguous subslice.
fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|window| window == needle)
}
