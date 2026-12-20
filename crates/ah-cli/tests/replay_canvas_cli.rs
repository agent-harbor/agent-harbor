// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for `ah replay canvas build`, `validate`, and the local
//! HTTP `Range` + zstd static server (`ICSR-AREQ11`).

use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Command;

use ah_canvas_replay::{
    AhrcReader, ReplayManifest, SyntheticFleetConfig, write_synthetic_ahr_corpus,
};
use ah_cli::replay_canvas_export::{CanvasStaticServer, StaticServerConfig, ViewerSource};
use ah_process_output::ReliableOutput as _;
use tempfile::TempDir;

fn ah_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ah")
}

#[test]
fn test_cli_replay_canvas_build_and_validate() {
    let tmp = TempDir::new().expect("create tempdir");
    let corpus_dir = tmp.path().join("corpus");

    let cfg = SyntheticFleetConfig {
        seed: 202_604,
        session_count: 6,
        host_count: 2,
        campaign_duration_ms: 15_000,
        bursts_per_session: 8,
        inject_host_skew_ms: vec![0, -1_500],
        include_dead_air_gap: false,
        ..SyntheticFleetConfig::default()
    };
    write_synthetic_ahr_corpus(&cfg, &corpus_dir).expect("write synthetic .ahr corpus");

    // 1. Build unpacked static directory bundle via `ah replay canvas build`
    let dir_out = tmp.path().join("bundle-dir");
    let build_dir = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "build",
            "--bundle-mode",
            "dir",
            "--out",
            dir_out.to_str().unwrap(),
            corpus_dir.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run ah replay canvas build (dir)");
    assert!(
        build_dir.status.success(),
        "build (dir) failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build_dir.stdout),
        String::from_utf8_lossy(&build_dir.stderr)
    );
    assert!(dir_out.join("replay-manifest.json").is_file());

    // 2. Validate directory bundle -> exit 0
    let val_dir = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "validate",
            "--bundle",
            dir_out.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run ah replay canvas validate (dir)");
    assert!(
        val_dir.status.success(),
        "validate (dir) failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&val_dir.stdout),
        String::from_utf8_lossy(&val_dir.stderr)
    );

    // 3. Validate with valid & invalid choreography YAML against manifest
    let manifest: ReplayManifest = serde_json::from_slice(
        &fs::read(dir_out.join("replay-manifest.json")).expect("read manifest"),
    )
    .expect("parse manifest");
    let first_sess = &manifest.sessions[0].session_id;
    let first_ms = &manifest.milestones[0].id;

    let valid_choreo = tmp.path().join("valid.yaml");
    fs::write(
        &valid_choreo,
        format!(
            r#"
schema_version: 1
title: "CLI Validate Cut"
duration_s: 2.0
fps: 60
initial_layout: milestone_cluster
start_replay_ms: {}
time_warp:
  - at_s: 0.0
    speed: 2.0
    ease: linear
  - at_s: 2.0
    speed: 2.0
    ease: linear
camera:
  - at_s: 0.0
    target: {{ kind: fit_milestone, milestone: "{first_ms}" }}
  - at_s: 1.0
    target: {{ kind: focus_session, session_id: "{first_sess}", zoom: 1.2 }}
    spotlight_dim: 0.3
"#,
            manifest.time_range.start_ms
        ),
    )
    .unwrap();

    let val_choreo_ok = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "validate",
            "--bundle",
            dir_out.to_str().unwrap(),
            "--choreography",
            valid_choreo.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run validate with valid choreography");
    assert!(
        val_choreo_ok.status.success(),
        "validate with valid choreography failed:\nstderr={}",
        String::from_utf8_lossy(&val_choreo_ok.stderr)
    );

    let bad_choreo = tmp.path().join("bad.yaml");
    fs::write(
        &bad_choreo,
        r#"
schema_version: 1
duration_s: 2.0
time_warp:
  - at_s: 0.0
    speed: 1.0
camera:
  - at_s: 0.0
    target: { kind: focus_session, session_id: "non-existent-session" }
"#,
    )
    .unwrap();
    let val_choreo_bad = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "validate",
            "--bundle",
            dir_out.to_str().unwrap(),
            "--choreography",
            bad_choreo.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run validate with invalid choreography");
    assert!(
        !val_choreo_bad.status.success(),
        "validate must exit non-zero on unknown session_id in choreography"
    );

    // 4. Corrupt one byte of a directory chunk -> validate MUST exit non-zero
    let first_chunk_path = dir_out.join(&manifest.sessions[0].frame_chunks[0].path);
    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&first_chunk_path)
            .expect("open chunk for corruption");
        let mut byte = [0u8; 1];
        f.read_exact(&mut byte).unwrap();
        byte[0] ^= 0xFF;
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&byte).unwrap();
    }
    let val_dir_corrupt = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "validate",
            "--bundle",
            dir_out.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run validate on corrupted dir bundle");
    assert!(
        !val_dir_corrupt.status.success(),
        "validate must fail on corrupted directory chunk"
    );

    // 5. Build single-file `.ahrc` bundle via `ah replay canvas build`
    let ahrc_out = tmp.path().join("bundle.ahrc");
    let build_ahrc = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "build",
            "--bundle-mode",
            "ahrc",
            "--out",
            ahrc_out.to_str().unwrap(),
            corpus_dir.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run ah replay canvas build (ahrc)");
    assert!(
        build_ahrc.status.success(),
        "build (ahrc) failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&build_ahrc.stdout),
        String::from_utf8_lossy(&build_ahrc.stderr)
    );
    assert!(ahrc_out.is_file());

    // 6. Validate `.ahrc` bundle -> exit 0
    let val_ahrc = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "validate",
            "--bundle",
            ahrc_out.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run validate (ahrc)");
    assert!(
        val_ahrc.status.success(),
        "validate (ahrc) failed:\nstderr={}",
        String::from_utf8_lossy(&val_ahrc.stderr)
    );

    // 7. Corrupt one byte inside the first `.ahrc` chunk payload -> validate MUST exit non-zero
    let reader = AhrcReader::open_file(&ahrc_out).expect("open valid ahrc");
    let first_entry_offset = reader.toc().entries.values().next().expect("non-empty toc").offset;
    drop(reader);

    {
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&ahrc_out)
            .expect("open ahrc for corruption");
        f.seek(SeekFrom::Start(first_entry_offset)).unwrap();
        let mut byte = [0u8; 1];
        f.read_exact(&mut byte).unwrap();
        byte[0] ^= 0xAA;
        f.seek(SeekFrom::Start(first_entry_offset)).unwrap();
        f.write_all(&byte).unwrap();
    }

    let val_ahrc_corrupt = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "validate",
            "--bundle",
            ahrc_out.to_str().unwrap(),
        ])
        .reliable_output()
        .expect("run validate on corrupted ahrc");
    assert!(
        !val_ahrc_corrupt.status.success(),
        "validate must exit non-zero on corrupted .ahrc chunk"
    );
}

#[tokio::test]
async fn test_static_server_honors_http_range_and_zstd_endpoint() {
    let tmp = TempDir::new().expect("create tempdir");
    let corpus_dir = tmp.path().join("corpus");
    write_synthetic_ahr_corpus(
        &SyntheticFleetConfig {
            seed: 91,
            session_count: 2,
            campaign_duration_ms: 4_000,
            bursts_per_session: 4,
            ..SyntheticFleetConfig::default()
        },
        &corpus_dir,
    )
    .unwrap();

    let ahrc_path = tmp.path().join("serve.ahrc");
    let build = Command::new(ah_bin())
        .args([
            "replay",
            "canvas",
            "build",
            "--bundle-mode",
            "ahrc",
            "--out",
            ahrc_path.to_str().unwrap(),
            corpus_dir.to_str().unwrap(),
        ])
        .reliable_output()
        .unwrap();
    assert!(build.status.success());

    let server = CanvasStaticServer::start(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        StaticServerConfig {
            bundle_path: ahrc_path.clone(),
            is_ahrc_file: true,
            choreography_json: None,
            viewer: ViewerSource::EmbeddedFallback,
        },
    )
    .await
    .expect("start loopback static server");

    let client = reqwest::Client::new();

    // Verify exact 24-byte AHCR header via HTTP Range (206 Partial Content)
    let resp = client
        .get(format!("{}/bundle.ahrc", server.base_url()))
        .header("Range", "bytes=0-23")
        .send()
        .await
        .expect("send Range request");
    assert_eq!(resp.status(), 206);
    assert_eq!(
        resp.headers().get("accept-ranges").and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    let bytes = resp.bytes().await.unwrap();
    assert_eq!(bytes.len(), 24);
    assert_eq!(&bytes[..4], b"AHCR");

    // Verify 416 on out-of-bounds range
    let bad_range = client
        .get(format!("{}/bundle.ahrc", server.base_url()))
        .header("Range", "bytes=999999999-1000000000")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_range.status(), 416);

    // Verify native zstd decompression endpoint
    let payload = b"hello infinite canvas zstd test payload!";
    let compressed =
        ah_canvas_replay::compress_bytes(payload, ah_canvas_replay::CompressionKind::Zstd).unwrap();
    let dec_resp = client
        .post(format!("{}/__ah_decompress/zstd", server.base_url()))
        .body(compressed)
        .send()
        .await
        .unwrap();
    assert_eq!(dec_resp.status(), 200);
    assert_eq!(dec_resp.bytes().await.unwrap().as_ref(), payload);

    server.shutdown().await;
}
