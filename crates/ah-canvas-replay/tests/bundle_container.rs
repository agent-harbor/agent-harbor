// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification test: `test_ahrc_single_file_range_roundtrip` (ICSR-AREQ1, ICSR-AREQ2).
//!
//! Verifies:
//! 1. Multi-session ingestion mixing standalone `.ahr`, split
//!    `recording.ahr`+`events.ahr`, and `AHRE` v1 sealed recordings (both
//!    successful unseal with recipient key and fail-closed without key).
//! 2. Packing into an unpacked static directory AND a portable 4 KiB-aligned
//!    `.ahrc` (`AHCR` v1) single-file container.
//! 3. Reading manifest + every frame chunk + every throughput series via
//!    HTTP-Range-style byte slices (`SliceRangeSource`) matches unpacked
//!    directory assets bit-for-bit and validates all SHA-256 digests.
//! 4. Corruption detection in `validate_bundle`.

use std::fs;
use std::path::PathBuf;

use ah_canvas_replay::{
    AHCR_CHUNK_ALIGN, AhrcReader, BuildOptions, BundleError, ContainerMode, CurationConfig,
    RedactionConfig, SliceRangeSource, SyntheticFleetConfig, assemble_replay_bundle,
    build_replay_bundle, validate_bundle, write_ahrc_bundle, write_directory_bundle,
    write_synthetic_ahr_corpus,
};
use ah_recorder::format::{RecData, Record};
use ah_recorder::recording_seal::{is_sealed, seal_recording};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_vault_crypto::wrap::RecipientKeypair;

#[test]
fn test_ahrc_single_file_range_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let corpus_dir = tmp.path().join("corpus");

    // Generate a 12-session real .ahr corpus (half split dirs, half standalone .ahr).
    let synth_cfg = SyntheticFleetConfig {
        seed: 42,
        session_count: 12,
        host_count: 3,
        campaign_duration_ms: 60_000,
        bursts_per_session: 18,
        ..SyntheticFleetConfig::default()
    };
    let sidecar_path = write_synthetic_ahr_corpus(&synth_cfg, &corpus_dir).unwrap();
    assert!(sidecar_path.is_file());

    let opts = BuildOptions {
        mode: ContainerMode::Directory,
        sidecar_path: Some(sidecar_path),
        curation: CurationConfig {
            redaction: RedactionConfig::none(),
            ..CurationConfig::default()
        },
        ..BuildOptions::default()
    };

    let assembled = assemble_replay_bundle(&[corpus_dir], &opts).unwrap();
    assert_eq!(assembled.manifest.sessions.len(), 12);

    // Write both unpacked directory and single-file .ahrc from the exact same assembled bundle.
    let dir_out = tmp.path().join("bundle-dir");
    let ahrc_out = tmp.path().join("bundle.ahrc");
    let dir_manifest = write_directory_bundle(&assembled, &dir_out).unwrap();
    let ahrc_manifest = write_ahrc_bundle(&assembled, &ahrc_out).unwrap();

    // Validate both with validate_bundle.
    let dir_report = validate_bundle(&dir_out).unwrap();
    let ahrc_report = validate_bundle(&ahrc_out).unwrap();
    assert_eq!(dir_report.mode, ContainerMode::Directory);
    assert_eq!(ahrc_report.mode, ContainerMode::SingleFile);
    assert_eq!(dir_report.session_count, 12);
    assert_eq!(ahrc_report.session_count, 12);
    assert_eq!(dir_report.frame_chunk_count, ahrc_report.frame_chunk_count);
    assert_eq!(dir_report.total_keyframes, ahrc_report.total_keyframes);
    assert_eq!(dir_report.total_deltas, ahrc_report.total_deltas);

    // Read the .ahrc via pure HTTP Range-style slice reads and compare every
    // single chunk and throughput file bit-for-bit against the unpacked directory.
    let ahrc_bytes = fs::read(&ahrc_out).unwrap();
    let reader = AhrcReader::open(SliceRangeSource(&ahrc_bytes)).unwrap();
    assert_eq!(reader.manifest(), &ahrc_manifest);
    assert_eq!(
        reader.manifest().sessions.len(),
        dir_manifest.sessions.len()
    );

    // Confirm 4 KiB alignment on every asset in the container.
    assert_eq!(reader.toc().manifest_offset % AHCR_CHUNK_ALIGN, 0);
    for (rel_path, entry) in &reader.toc().entries {
        assert_eq!(
            entry.offset % AHCR_CHUNK_ALIGN,
            0,
            "{rel_path} offset {} not 4 KiB aligned",
            entry.offset
        );
        let from_range = reader.read_asset(rel_path).unwrap();
        let from_dir = fs::read(dir_out.join(rel_path)).unwrap();
        assert_eq!(
            from_range, from_dir,
            "bit-for-bit mismatch for asset {rel_path}"
        );
    }

    // Verify seeking through the .ahrc reader produces valid screen grids.
    let first_sess = &reader.manifest().sessions[0];
    let first_chunk = reader.read_frame_chunk(&first_sess.frame_chunks[0].path).unwrap();
    let grid = first_chunk.seek_at(first_sess.started_at_ms).unwrap();
    assert!(
        grid.to_plain_text().contains(&first_sess.session_id),
        "expected session id in initial frame text: {}",
        grid.to_plain_text()
    );

    // Verify tamper/corruption detection in validate_bundle.
    let corrupt_path = tmp.path().join("corrupt.ahrc");
    let mut corrupted = ahrc_bytes.clone();
    let first_entry = reader.toc().entries.values().next().unwrap();
    let flip_pos = first_entry.offset as usize + 4;
    corrupted[flip_pos] ^= 0xFF;
    fs::write(&corrupt_path, &corrupted).unwrap();
    let err = validate_bundle(&corrupt_path).unwrap_err();
    assert!(
        matches!(err, BundleError::ChecksumMismatch { .. }),
        "expected ChecksumMismatch on corrupted .ahrc, got {err:?}"
    );
}

#[test]
fn test_ahre_sealed_recording_unseals_with_key_and_fails_closed_without() {
    let tmp = tempfile::tempdir().unwrap();
    let plain_path = tmp.path().join("plain.ahr");
    {
        let mut writer = AhrWriter::create(&plain_path, WriterConfig::default()).unwrap();
        writer
            .append_record(Record::Data(RecData::new(
                1_797_300_000_000_000_000,
                0,
                b"Sealed session payload: F* proof verified\r\n".to_vec(),
            )))
            .unwrap();
        writer.finalize().unwrap();
    }

    let raw_ahrc = fs::read(&plain_path).unwrap();
    let keypair = RecipientKeypair::generate();
    let sealed_bytes = seal_recording(&keypair.public(), &raw_ahrc).unwrap();
    assert!(is_sealed(&sealed_bytes));

    let sealed_path = tmp.path().join("sealed-sess.ahre");
    fs::write(&sealed_path, &sealed_bytes).unwrap();

    // 1. Without recipient key -> MUST fail closed.
    let out_fail = tmp.path().join("out-fail.ahrc");
    let no_key_opts = BuildOptions {
        mode: ContainerMode::SingleFile,
        recipient_key: None,
        ..BuildOptions::default()
    };
    let err = build_replay_bundle(std::slice::from_ref(&sealed_path), &out_fail, &no_key_opts)
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("AHRE") || msg.contains("recipient key"),
        "expected actionable AHRE key error, got: {msg}"
    );

    // 2. With correct recipient key -> unseals in memory and produces valid .ahrc bundle.
    let out_ok = tmp.path().join("out-ok.ahrc");
    let key_opts = BuildOptions {
        mode: ContainerMode::SingleFile,
        recipient_key: Some(keypair),
        curation: CurationConfig {
            redaction: RedactionConfig::none(),
            ..CurationConfig::default()
        },
        ..BuildOptions::default()
    };
    let manifest = build_replay_bundle(&[PathBuf::from(&sealed_path)], &out_ok, &key_opts).unwrap();
    assert_eq!(manifest.sessions.len(), 1);
    validate_bundle(&out_ok).unwrap();

    let reader = AhrcReader::open_file(&out_ok).unwrap();
    let chunk = reader.read_frame_chunk(&manifest.sessions[0].frame_chunks[0].path).unwrap();
    let grid = chunk.seek_at(manifest.sessions[0].started_at_ms).unwrap();
    assert!(grid.to_plain_text().contains("F* proof verified"));
}
