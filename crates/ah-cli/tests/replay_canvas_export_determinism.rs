// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end deterministic 4K60 video exporter verification (`ICSR-AREQ11`).
//!
//! Runs `ah replay canvas export --export-4k60` twice on a 2-second (120-frame)
//! choreographed `.ahrc` bundle, verifies exact `3840x2160` resolution and
//! exact `120` output frames via `ffprobe`, and asserts 100% identical
//! per-frame RGBA and scene-state SHA-256 hashes across both independent runs.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use ah_canvas_replay::{AhrcReader, SyntheticFleetConfig, write_synthetic_ahr_corpus};
use ah_cli::replay_canvas_export::FrameHashesManifest;
use ah_process_output::ReliableOutput as _;
use serde_json::Value;
use tempfile::TempDir;

fn ah_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ah")
}

fn ffprobe_video_stream(path: &Path) -> (u32, u32, u32) {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,nb_read_frames",
            "-of",
            "json",
            path.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("invoke ffprobe on exported video");
    assert!(
        out.status.success(),
        "ffprobe failed on {}:\nstderr={}",
        path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).expect("parse ffprobe JSON");
    let stream = parsed.pointer("/streams/0").expect("ffprobe output must include stream 0");
    let width = stream.get("width").and_then(Value::as_u64).unwrap() as u32;
    let height = stream.get("height").and_then(Value::as_u64).unwrap() as u32;
    let frames = stream
        .get("nb_read_frames")
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u32>().ok())
                .or_else(|| v.as_u64().map(|n| n as u32))
        })
        .expect("ffprobe output must include nb_read_frames");
    (width, height, frames)
}

fn build_fixture_bundle_and_choreography(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let corpus_dir = tmp.join("corpus");
    let cfg = SyntheticFleetConfig {
        seed: 4242,
        session_count: 6,
        host_count: 2,
        campaign_duration_ms: 12_000,
        bursts_per_session: 6,
        ..SyntheticFleetConfig::default()
    };
    write_synthetic_ahr_corpus(&cfg, &corpus_dir).expect("generate synthetic .ahr corpus");

    let bundle_path = tmp.join("fixture.ahrc");
    let build = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "build",
            "--bundle-mode",
            "ahrc",
            "--out",
            bundle_path.to_str().unwrap(),
            corpus_dir.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run ah replay canvas build");
    assert!(
        build.status.success(),
        "build failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let reader = AhrcReader::open_file(&bundle_path).expect("open built .ahrc");
    let manifest = reader.manifest();
    let start_ms = manifest.time_range.start_ms;
    let focus_session = &manifest.sessions[0].session_id;

    let choreo_path = tmp.join("choreography.yaml");
    let choreo_yaml = format!(
        r#"
schema_version: 1
title: "4K60 Determinism Cut"
duration_s: 2.0
fps: 60
initial_layout: milestone_cluster
ended_mode: tombstone
linger_presentation_s: 1.5
start_replay_ms: {start_ms}
time_warp:
  - at_s: 0.0
    speed: 4.0
    ease: linear
  - at_s: 1.0
    speed: 1.0
    ease: ease_in_out_cubic
  - at_s: 2.0
    speed: 6.0
    ease: ease_in_out_expo
camera:
  - at_s: 0.0
    target:
      kind: fit_all
      padding: 120
    ease: linear
  - at_s: 1.2
    target:
      kind: focus_session
      session_id: "{focus_session}"
      zoom: 1.35
    spotlight_dim: 0.28
    ease: ease_in_out_cubic
captions:
  - start_s: 0.25
    end_s: 1.75
    badge: "ICSR · M4"
    title: "Deterministic 4K60 Export"
    subtitle: "Bit-identical frames across independent headless Chromium runs"
hud:
  show_clock: true
  show_speed_badge: true
  show_fleet_counters: true
  show_scrubber: false
"#
    );
    fs::write(&choreo_path, choreo_yaml).expect("write choreography.yaml");
    (bundle_path, choreo_path)
}

#[test]
fn e2e_export_4k60_deterministic_frame_hashes() {
    let tmp = TempDir::new().expect("create tempdir");
    let (bundle_path, choreo_path) = build_fixture_bundle_and_choreography(tmp.path());

    let out1 = tmp.path().join("run1-4k60.mp4");
    let hashes1_path = tmp.path().join("hashes1.json");
    let out2 = tmp.path().join("run2-4k60.mp4");
    let hashes2_path = tmp.path().join("hashes2.json");

    for (label, out_mp4, hashes_json) in [
        ("run1", &out1, &hashes1_path),
        ("run2", &out2, &hashes2_path),
    ] {
        let output = Command::new(ah_bin())
            .args([
                "replay",
                "canvas",
                "export",
                "--export-4k60",
                "--bundle",
                bundle_path.to_str().unwrap(),
                "--choreography",
                choreo_path.to_str().unwrap(),
                "--out",
                out_mp4.to_str().unwrap(),
                "--crf",
                "14",
                "--preset",
                "ultrafast",
                "--frame-hashes-out",
                hashes_json.to_str().unwrap(),
            ])
            .reliable_output()
            .unwrap_or_else(|e| panic!("failed to run export ({label}): {e}"));
        assert!(
            output.status.success(),
            "ah replay canvas export ({label}) failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Verify exact 3840x2160 resolution and exact 120 frames via ffprobe for both outputs
    assert_eq!(ffprobe_video_stream(&out1), (3840, 2160, 120));
    assert_eq!(ffprobe_video_stream(&out2), (3840, 2160, 120));

    let manifest1: FrameHashesManifest =
        serde_json::from_slice(&fs::read(&hashes1_path).expect("read hashes1.json"))
            .expect("parse hashes1.json");
    let manifest2: FrameHashesManifest =
        serde_json::from_slice(&fs::read(&hashes2_path).expect("read hashes2.json"))
            .expect("parse hashes2.json");

    assert_eq!(manifest1.width, 3840);
    assert_eq!(manifest1.height, 2160);
    assert_eq!(manifest1.fps, 60);
    assert_eq!(manifest1.total_frames, 120);
    assert_eq!(manifest1.frames.len(), 120);
    assert_eq!(manifest2.frames.len(), 120);

    // 100% identical per-frame RGBA AND scene-state SHA-256 digests across both runs!
    for (f1, f2) in manifest1.frames.iter().zip(manifest2.frames.iter()) {
        assert_eq!(f1.index, f2.index);
        assert_eq!(
            f1.rgba_sha256, f2.rgba_sha256,
            "RGBA SHA-256 diverged at frame {}",
            f1.index
        );
        assert_eq!(
            f1.state_sha256, f2.state_sha256,
            "state SHA-256 diverged at frame {}",
            f1.index
        );
    }

    // Ensure the render actually animated (non-trivial distinct frames over 2s flight)
    let distinct_rgba: BTreeSet<&str> =
        manifest1.frames.iter().map(|f| f.rgba_sha256.as_str()).collect();
    assert!(
        distinct_rgba.len() > 20,
        "expected animated scene with >20 distinct frame hashes across 120 frames, got {}",
        distinct_rgba.len()
    );
}

#[test]
fn test_export_verify_determinism_flag_passes() {
    let tmp = TempDir::new().expect("create tempdir");
    let (bundle_path, choreo_path) = build_fixture_bundle_and_choreography(tmp.path());

    let out_mp4 = tmp.path().join("verified-preview.mp4");
    let hashes_path = tmp.path().join("verified-hashes.json");

    let output = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "export",
            "--bundle",
            bundle_path.to_str().unwrap(),
            "--choreography",
            choreo_path.to_str().unwrap(),
            "--out",
            out_mp4.to_str().unwrap(),
            "--width",
            "640",
            "--height",
            "360",
            "--fps",
            "10",
            "--start-s",
            "0.0",
            "--end-s",
            "0.5",
            "--preset",
            "ultrafast",
            "--verify-determinism",
            "--frame-hashes-out",
            hashes_path.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run ah replay canvas export --verify-determinism");

    assert!(
        output.status.success(),
        "export --verify-determinism failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(ffprobe_video_stream(&out_mp4), (640, 360, 5));

    let manifest: FrameHashesManifest =
        serde_json::from_slice(&fs::read(&hashes_path).unwrap()).unwrap();
    assert!(manifest.verified_determinism);
    assert_eq!(manifest.frames.len(), 5);
}
