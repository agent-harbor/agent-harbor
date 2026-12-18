// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification test: `test_ahcf_seek_matches_full_vt100_replay` (ICSR-AREQ2).
//!
//! Proves bit-exact cell-grid equivalence between seeking via `AHCF` v1
//! keyframes + sparse row deltas and fresh byte-0 `vt100::Parser` replay
//! across:
//! 1. Real recorded `claude.ahr` and `codex.ahr` fixtures in the repository.
//! 2. A synthetic ANSI torture fixture covering 24-bit TrueColor, 256-color,
//!    bold/dim/italic/underline/inverse SGR attributes, `\r` overwrites,
//!    alternate screen (`DECSET 1049`), wide CJK/emoji/combining grapheme
//!    clusters, vertical scrolling, and mid-session `RecResize`.

use std::path::PathBuf;

use ah_canvas_replay::{
    AhcfChunk, CompressionKind, EncodedFrameChunk, IngestedSession, RawPtyEvent, RedactionConfig,
    Redactor, ScreenGrid, SessionRole, VtIndexConfig, discover_sessions, index_session,
    ingest_session, reference_vt100_replay_at,
};
use ah_recorder::format::{RecData, RecResize, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig};

fn seek_across_chunks(
    chunks: &[EncodedFrameChunk],
    compression: CompressionKind,
    target_ms: u64,
) -> ScreenGrid {
    assert!(!chunks.is_empty());
    let idx = chunks.partition_point(|c| c.meta.start_ms <= target_ms).saturating_sub(1);
    let ahcf = AhcfChunk::from_compressed(&chunks[idx].compressed_bytes, compression)
        .expect("chunk decompress + parse");
    ahcf.seek_at(target_ms).expect("seek_at")
}

fn verify_50_timestamps(label: &str, session: &IngestedSession, config: VtIndexConfig) {
    let redactor = Redactor::new(RedactionConfig::none()).unwrap();
    let indexed = index_session(session, 0, config, &redactor).expect("index_session");
    assert!(
        !indexed.frame_chunks.is_empty(),
        "{label}: no chunks emitted"
    );

    let start_ms = session.raw_started_at_ms;
    let end_ms = session.raw_ended_at_ms.max(start_ms + 1);
    let span = end_ms - start_ms;

    // 50 evenly spaced + exact event boundary timestamps across the session.
    let mut targets: Vec<u64> = (0..50).map(|k| start_ms + (span.saturating_mul(k)) / 49).collect();
    // Also include exact timestamps of every resize event so resize transitions are checked.
    for ev in &session.pty_events {
        if matches!(ev, RawPtyEvent::Resize { .. }) {
            targets.push(ev.raw_ts_ns() / 1_000_000);
        }
    }
    targets.sort();
    targets.dedup();

    for (idx, &t_ms) in targets.iter().enumerate() {
        let from_ahcf = seek_across_chunks(&indexed.frame_chunks, config.compression, t_ms);
        let from_vt100 = reference_vt100_replay_at(session, 0, t_ms);
        assert!(
            from_ahcf.semantic_eq(&from_vt100),
            "{label} mismatch at sample #{idx} (t_ms={t_ms}):\n\
             ahcf size={}x{} cursor=({},{}) flags=({:#x},{:#x})\n\
             vt100 size={}x{} cursor=({},{}) flags=({:#x},{:#x})\n\
             --- AHCF text ---\n{}\n--- VT100 text ---\n{}",
            from_ahcf.cols,
            from_ahcf.rows,
            from_ahcf.cursor_col,
            from_ahcf.cursor_row,
            from_ahcf.cursor_flags,
            from_ahcf.mode_flags,
            from_vt100.cols,
            from_vt100.rows,
            from_vt100.cursor_col,
            from_vt100.cursor_row,
            from_vt100.cursor_flags,
            from_vt100.mode_flags,
            from_ahcf.to_plain_text(),
            from_vt100.to_plain_text()
        );
    }
}

#[test]
fn test_ahcf_seek_matches_full_vt100_replay() {
    // 1. Real recorded Claude & Codex .ahr fixtures from the workspace.
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let fixture_dir = workspace_root.join("crates/ah-tui/tests/fixtures/dual_ui");
    let claude_ahr = fixture_dir.join("claude.ahr");
    let codex_ahr = fixture_dir.join("codex.ahr");
    assert!(claude_ahr.is_file(), "missing {}", claude_ahr.display());
    assert!(codex_ahr.is_file(), "missing {}", codex_ahr.display());

    // Millisecond-exact indexing (frame_quantum_ms = 0) guarantees arbitrary-ms equivalence.
    let exact_cfg = VtIndexConfig {
        keyframe_interval_ms: 500,
        keyframe_interval_bytes: 2048,
        frame_quantum_ms: 0,
        chunk_duration_ms: 5_000,
        compression: CompressionKind::Zstd,
        include_med_lod_raster: true,
        throughput_bucket_ms: 250,
    };

    for fixture in [&claude_ahr, &codex_ahr] {
        let discovered = discover_sessions(std::slice::from_ref(fixture)).unwrap();
        assert_eq!(discovered.len(), 1);
        let session = ingest_session(&discovered[0], None, None).unwrap();
        verify_50_timestamps(&session.session_id, &session, exact_cfg);
    }

    // 2. Comprehensive synthetic torture .ahr fixture covering:
    //    - 24-bit TrueColor fg & bg + 256-color + ANSI 16 + all SGR attributes
    //    - \r progress-bar overwrites
    //    - wide CJK + emoji + VS16 + combining accents
    //    - alternate screen entry & exit (DECSET 1049)
    //    - rapid vertical scroll-up
    //    - mid-session RecResize (80x24 -> 100x30 -> 60x18)
    let tmp = tempfile::tempdir().unwrap();
    let torture_path = tmp.path().join("torture.ahr");
    {
        let mut writer = AhrWriter::create(&torture_path, WriterConfig::default()).unwrap();
        let base_ms: u64 = 1_797_300_000_000;
        let mut byte_off: u64 = 0;

        writer
            .append_record(Record::Resize(RecResize::new(base_ms * 1_000_000, 80, 24)))
            .unwrap();

        let frames: Vec<(u64, Vec<u8>)> = vec![
            (
                0,
                b"\x1b[1;3;4;38;2;255;128;32;48;2;12;24;48mTrueColor Header\x1b[0m\r\n".to_vec(),
            ),
            (
                100,
                b"\x1b[2;7;38;5;208mDim+Inverse 256-color\x1b[0m   \r\n".to_vec(),
            ),
            (
                200,
                "Wide CJK: \u{65e5}\u{672c}\u{8a9e}  Emoji: \u{26a0}\u{fe0f} \u{1f525}  Combine: e\u{0301}\r\n"
                    .as_bytes()
                    .to_vec(),
            ),
            (300, b"Progress: [==>       ]  25%".to_vec()),
            (400, b"\rProgress: [=====>    ]  60%".to_vec()),
            (500, b"\rProgress: [==========] 100%\r\n".to_vec()),
            // Enter alternate screen with hidden cursor
            (
                700,
                b"\x1b[?1049h\x1b[?25l\x1b[2J\x1b[H\x1b[38;2;16;185;129mALT SCREEN TUI\x1b[0m\r\nStatus: running".to_vec(),
            ),
            // Exit alternate screen and restore cursor
            (1_100, b"\x1b[?25h\x1b[?1049lBack on main screen\r\n".to_vec()),
        ];

        for (dt_ms, payload) in frames {
            writer
                .append_record(Record::Data(RecData::new(
                    (base_ms + dt_ms) * 1_000_000,
                    byte_off,
                    payload.clone(),
                )))
                .unwrap();
            byte_off += payload.len() as u64;
        }

        // Scroll burst (35 lines, 80 ms apart)
        for line in 0..35u64 {
            let dt = 1_300 + line * 80;
            let s = format!(
                "\x1b[38;5;{}mCompiling module_{line:02} ... OK\x1b[0m\r\n",
                30 + (line % 180)
            )
            .into_bytes();
            writer
                .append_record(Record::Data(RecData::new(
                    (base_ms + dt) * 1_000_000,
                    byte_off,
                    s.clone(),
                )))
                .unwrap();
            byte_off += s.len() as u64;
        }

        // Mid-session resize #1
        writer
            .append_record(Record::Resize(RecResize::new(
                (base_ms + 4_300) * 1_000_000,
                100,
                30,
            )))
            .unwrap();
        let after_resize1 = b"\x1b[1;32mResized to 100x30\x1b[0m\r\n".to_vec();
        writer
            .append_record(Record::Data(RecData::new(
                (base_ms + 4_400) * 1_000_000,
                byte_off,
                after_resize1.clone(),
            )))
            .unwrap();
        byte_off += after_resize1.len() as u64;

        // Mid-session resize #2
        writer
            .append_record(Record::Resize(RecResize::new(
                (base_ms + 5_500) * 1_000_000,
                60,
                18,
            )))
            .unwrap();
        let after_resize2 = b"\x1b[38;2;244;63;94mCompact 60x18 final frame\x1b[0m\r\n".to_vec();
        writer
            .append_record(Record::Data(RecData::new(
                (base_ms + 5_700) * 1_000_000,
                byte_off,
                after_resize2,
            )))
            .unwrap();
        writer.finalize().unwrap();
    }

    let discovered = discover_sessions(&[torture_path]).unwrap();
    let mut torture = ingest_session(&discovered[0], None, None).unwrap();
    torture.role = SessionRole::Impl;

    // Verify with BOTH default 16 ms coalescing (all records here are >= 80 ms apart)
    // AND exact mode across both Zstd and Gzip compression codecs!
    verify_50_timestamps(
        "torture-zstd-16ms",
        &torture,
        VtIndexConfig {
            keyframe_interval_ms: 1_000,
            chunk_duration_ms: 3_000,
            frame_quantum_ms: 16,
            compression: CompressionKind::Zstd,
            ..VtIndexConfig::default()
        },
    );
    verify_50_timestamps(
        "torture-gzip-exact",
        &torture,
        VtIndexConfig {
            keyframe_interval_ms: 1_000,
            chunk_duration_ms: 3_000,
            frame_quantum_ms: 0,
            compression: CompressionKind::Gzip,
            ..VtIndexConfig::default()
        },
    );
}
