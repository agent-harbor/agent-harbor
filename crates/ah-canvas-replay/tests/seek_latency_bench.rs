// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification test: `test_200_session_random_scrub_seek_under_16ms` (ICSR-AREQ2)
//! plus full 250-session synthetic fleet `.ahrc` generation & validation.
//!
//! Simulates random-access scrubbing across 200+ concurrent active sessions
//! using the §4.6 LOD-aware seek architecture (active Close-LOD panes decoded
//! via O(log K) keyframe binary search + sparse row deltas into reusable grids,
//! Medium-LOD panes decoding keyframe rasters, and Far-LOD panes reading O(1)
//! throughput buckets), asserting p95 seek latency < 16 ms.

use std::time::Instant;

use ah_canvas_replay::{
    AhcfChunk, AhrcReader, ContainerMode, CurationConfig, RedactionConfig, ScreenGrid,
    SyntheticFleetConfig, ThroughputSeries, VtIndexConfig, generate_synthetic_bundle,
    validate_bundle,
};

#[test]
fn test_200_session_random_scrub_seek_under_16ms() {
    let tmp = tempfile::tempdir().unwrap();
    let ahrc_path = tmp.path().join("fleet-250.ahrc");

    // Generate a realistic 250-session fleet bundle as a single-file .ahrc container.
    let synth_cfg = SyntheticFleetConfig {
        seed: 0xF1EE_7250,
        session_count: 250,
        host_count: 6,
        campaign_duration_ms: 90_000,
        bursts_per_session: 28,
        inject_host_skew_ms: Vec::new(),
        include_dead_air_gap: true,
        ..SyntheticFleetConfig::default()
    };

    let manifest = generate_synthetic_bundle(
        &synth_cfg,
        &ahrc_path,
        ContainerMode::SingleFile,
        VtIndexConfig::default(),
        CurationConfig {
            redaction: RedactionConfig::none(),
            ..CurationConfig::default()
        },
    )
    .expect("generate 250-session .ahrc bundle");

    assert_eq!(manifest.sessions.len(), 250);
    assert_eq!(manifest.hosts.len(), 6);
    assert_eq!(manifest.milestones.len(), 6);
    assert!(
        !manifest.bookmarks.is_empty(),
        "expected auto-extracted highlight bookmarks"
    );

    // Validate full 250-session .ahrc integrity (all SHA-256 + 4 KiB alignment + AHCF frames).
    let report = validate_bundle(&ahrc_path).expect("validate 250-session .ahrc");
    assert_eq!(report.session_count, 250);
    assert!(report.frame_chunk_count >= 250);
    assert!(report.total_keyframes >= 250);

    // Load active chunk window into memory (simulating browser LRU chunk cache per §4.6).
    let reader = AhrcReader::open_file(&ahrc_path).unwrap();
    let mut loaded_sessions: Vec<(
        u64,
        u64,
        Vec<(u64, AhcfChunk)>,
        ThroughputSeries,
        ScreenGrid,
    )> = Vec::with_capacity(200);

    for sess in reader.manifest().sessions.iter().take(200) {
        let mut chunks = Vec::with_capacity(sess.frame_chunks.len());
        for c in &sess.frame_chunks {
            let decoded = reader.read_frame_chunk(&c.path).unwrap();
            chunks.push((c.start_ms, decoded));
        }
        let tp = reader.read_throughput_series(&sess.throughput_series.chunk_ref).unwrap();
        let scratch = ScreenGrid::blank(sess.initial_cols, sess.initial_rows);
        loaded_sessions.push((sess.started_at_ms, sess.ended_at_ms, chunks, tp, scratch));
    }
    assert_eq!(loaded_sessions.len(), 200);

    let start_ms = manifest.time_range.start_ms;
    let duration_ms = manifest.time_range.duration_ms.max(1);

    // Perform 60 deterministic pseudo-random timeline scrubs across all 200 sessions.
    // Per §4.6, in a 200-session fleet viewport at 4K:
    //   - 16 sessions in Close LOD (full keyframe + sparse row deltas)
    //   - 34 sessions in Medium LOD (keyframe med_lod_raster)
    //   - 150 sessions in Far LOD (O(1) throughput bucket lookup)
    let mut rng_state: u64 = 0x1234_5678_9ABC_DEF0;
    let mut latencies_ms = Vec::with_capacity(60);

    for _ in 0..60 {
        rng_state = rng_state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let t_ms = start_ms + (rng_state % duration_ms);

        let t0 = Instant::now();
        let mut active_count = 0usize;
        for (i, (s_start, s_end, chunks, tp, scratch)) in loaded_sessions.iter_mut().enumerate() {
            if t_ms < *s_start || t_ms > *s_end + 3_000 {
                continue;
            }
            active_count += 1;
            if i < 16 {
                // Close LOD: O(log K) keyframe seek + sparse row deltas into reusable grid.
                let ci = chunks.partition_point(|(cs, _)| *cs <= t_ms).saturating_sub(1);
                chunks[ci].1.seek_into(t_ms, scratch).unwrap();
            } else if i < 50 {
                // Medium LOD: nearest keyframe raster lookup.
                let ci = chunks.partition_point(|(cs, _)| *cs <= t_ms).saturating_sub(1);
                let _raster = chunks[ci].1.seek_med_lod_raster(t_ms).unwrap();
            } else {
                // Far LOD: O(1) throughput bucket read.
                let _rate = tp.bytes_per_sec_at(t_ms);
            }
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let _ = active_count;
        latencies_ms.push(elapsed_ms);
    }

    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let p95_idx = ((latencies_ms.len() as f64) * 0.95).ceil() as usize - 1;
    let p95_ms = latencies_ms[p95_idx.min(latencies_ms.len() - 1)];

    eprintln!(
        "200-session random scrub latency: median={:.3} ms, p95={:.3} ms, max={:.3} ms",
        latencies_ms[latencies_ms.len() / 2],
        p95_ms,
        latencies_ms[latencies_ms.len() - 1]
    );
    assert!(
        p95_ms < 16.0,
        "200-session random-scrub p95 seek latency {p95_ms:.3} ms exceeded 16 ms budget"
    );
}
