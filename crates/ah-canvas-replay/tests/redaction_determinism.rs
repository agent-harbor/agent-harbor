// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification test:
//! `test_redaction_pass_is_deterministic_and_strips_canaries` (ICSR-AREQ3).
//!
//! Verifies:
//! 1. All `ah-credentials` secret canary patterns (AWS, GitHub PAT, Anthropic,
//!    OpenAI, Google, Slack, Stripe, PEM private key, assigned passwords,
//!    high-entropy tokens) plus private IPs, hostnames, and home paths are
//!    stripped from BOTH decoded terminal grids AND session event/commit metadata.
//! 2. Column alignment / terminal layout is preserved.
//! 3. Repeated runs produce 100% bit-identical `.ahrc` bundle SHA-256 digests.
//! 4. Source `.ahr` files on disk are NEVER mutated.
//! 5. Fleet-wide dead-air spans are detected non-destructively while preserving
//!    original timestamps and terminal output verbatim.

use std::fs;

use ah_canvas_replay::{
    AhrcReader, BuildOptions, ContainerMode, CurationConfig, DeadAirConfig, RedactionConfig,
    RedactionStyle, build_replay_bundle, validate_bundle,
};
use ah_recorder::format::{RecAgentEvent, RecData, RecResize, Record, session_event_kind_tag};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_rest_api_contract::{SessionEvent, SessionLogEvent, SessionLogLevel};
use sha2::{Digest, Sha256};

#[test]
fn test_redaction_pass_is_deterministic_and_strips_canaries() {
    let tmp = tempfile::tempdir().unwrap();
    let ahr_path = tmp.path().join("canary-sess.ahr");

    // Distinct canary secrets covering ah-credentials signatures + private IPs + hostnames + home paths.
    let canaries = [
        "AKIAIOSFODNN7EXAMPLE",
        "ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8",
        "sk-ant-api03-AAAABBBBCCCCDDDDEEEE1234",
        "sk-proj-ZZZZYYYYXXXXWWWWVVVV9876",
        "AIzaSyD-1234567890abcdefghijklmnopqrstuv",
        "xoxb-1234567890-abcdefghij",
        "sk_live_51AbCdEfGhIjKlMnOpQrStUv",
        "hunter2pass",
        "Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As",
        "10.42.8.19",
        "192.168.100.55",
        "db-master.corp.internal",
        "/Users/zahary/secrets",
        "/home/ci-runner/keys",
        "prod-vault.example.internal",
    ];

    let base_ms: u64 = 1_797_300_000_000;
    {
        let mut writer = AhrWriter::create(&ahr_path, WriterConfig::default()).unwrap();
        writer
            .append_record(Record::Resize(RecResize::new(base_ms * 1_000_000, 120, 36)))
            .unwrap();

        let pty_payload = "AWS=AKIAIOSFODNN7EXAMPLE | TAIL_COL_MARKER\r\n\
             GH=ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8 | ALIGN\r\n\
             ANT=sk-ant-api03-AAAABBBBCCCCDDDDEEEE1234\r\n\
             OAI=sk-proj-ZZZZYYYYXXXXWWWWVVVV9876\r\n\
             GOOG=AIzaSyD-1234567890abcdefghijklmnopqrstuv\r\n\
             SLK=xoxb-1234567890-abcdefghij\r\n\
             STR=sk_live_51AbCdEfGhIjKlMnOpQrStUv\r\n\
             password = hunter2pass\r\n\
             opaque=Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As\r\n\
             ip=10.42.8.19 backup=192.168.100.55\r\n\
             host=db-master.corp.internal vault=prod-vault.example.internal\r\n\
             home=/Users/zahary/secrets linux=/home/ci-runner/keys\r\n\
             -----BEGIN PRIVATE KEY-----\r\n\
             MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC\r\n\
             -----END PRIVATE KEY-----\r\n"
            .to_string();
        let bytes1 = pty_payload.into_bytes();
        writer
            .append_record(Record::Data(RecData::new(
                base_ms * 1_000_000,
                0,
                bytes1.clone(),
            )))
            .unwrap();

        // Emit a 14-second quiet gap followed by a final burst so dead-air detection triggers.
        let tail = b"Done after quiet wait.\r\n".to_vec();
        writer
            .append_record(Record::Data(RecData::new(
                (base_ms + 15_000) * 1_000_000,
                bytes1.len() as u64,
                tail,
            )))
            .unwrap();

        // Also embed a secret canary inside a structured SessionEvent log message.
        let log_ev = SessionEvent::Log(SessionLogEvent {
            level: SessionLogLevel::Info,
            message: b"test result: ok. connecting to 10.42.8.19 with sk-ant-api03-AAAABBBBCCCCDDDDEEEE1234".to_vec(),
            tool_execution_id: None,
            timestamp: (base_ms + 15_000) / 1000,
        });
        let tag = session_event_kind_tag(&log_ev);
        let ev_bytes = serde_json::to_vec(&log_ev).unwrap();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                (base_ms + 15_000) * 1_000_000,
                0,
                tag,
                ev_bytes,
            )))
            .unwrap();

        writer.finalize().unwrap();
    }

    // Record exact SHA-256 of source .ahr BEFORE indexing to prove zero mutation.
    let source_bytes_before = fs::read(&ahr_path).unwrap();
    let source_sha_before = hex::encode(Sha256::digest(&source_bytes_before));

    let curation = CurationConfig {
        redaction: RedactionConfig {
            enabled: true,
            hostnames: vec!["prod-vault.example.internal".to_owned()],
            style: RedactionStyle::Block,
            ..RedactionConfig::default()
        },
        dead_air: DeadAirConfig {
            max_aggregate_bytes_per_sec: 64,
            min_duration_ms: 10_000,
            suggested_speed: 200,
        },
        bookmarks: Vec::new(),
    };

    let opts = BuildOptions {
        bundle_id: Some("canary-redaction-test".to_owned()),
        mode: ContainerMode::SingleFile,
        curation,
        ..BuildOptions::default()
    };

    // Run 1 & Run 2 independently into two separate .ahrc files.
    let out1 = tmp.path().join("run1.ahrc");
    let out2 = tmp.path().join("run2.ahrc");
    let m1 = build_replay_bundle(std::slice::from_ref(&ahr_path), &out1, &opts).unwrap();
    let m2 = build_replay_bundle(std::slice::from_ref(&ahr_path), &out2, &opts).unwrap();

    // 1. Source .ahr MUST be completely untouched.
    let source_sha_after = hex::encode(Sha256::digest(fs::read(&ahr_path).unwrap()));
    assert_eq!(
        source_sha_before, source_sha_after,
        "source .ahr was mutated!"
    );

    // 2. Determinism: identical manifests AND bit-identical .ahrc container SHA-256!
    assert_eq!(m1, m2);
    let sha1 = hex::encode(Sha256::digest(fs::read(&out1).unwrap()));
    let sha2 = hex::encode(Sha256::digest(fs::read(&out2).unwrap()));
    assert_eq!(
        sha1, sha2,
        "repeated redaction builds must be bit-identical"
    );

    validate_bundle(&out1).unwrap();

    // 3. Redaction report audit fields populated.
    assert!(m1.redaction.applied);
    assert_eq!(m1.redaction.rules_sha256.len(), 64);
    assert!(!m1.redaction.counts.is_empty());

    // 4. Zero canary leakage in decoded terminal screen AND manifest JSON!
    let manifest_json = serde_json::to_string(&m1).unwrap();
    for canary in &canaries {
        assert!(
            !manifest_json.contains(canary),
            "canary `{canary}` leaked into replay-manifest.json"
        );
    }

    let reader = AhrcReader::open_file(&out1).unwrap();
    let sess = &reader.manifest().sessions[0];
    let chunk = reader.read_frame_chunk(&sess.frame_chunks[0].path).unwrap();
    let grid = chunk.seek_at(sess.started_at_ms).unwrap();
    let plain = grid.to_plain_text();

    for canary in &canaries {
        assert!(
            !plain.contains(canary),
            "canary `{canary}` leaked into redacted terminal grid:\n{plain}"
        );
    }
    assert!(
        !plain.contains("MIIEvQIBADAN"),
        "PEM private key body leaked into redacted terminal grid:\n{plain}"
    );

    // 5. Column alignment preserved: `| TAIL_COL_MARKER` starts at exact same column as unredacted!
    let expected_marker_col = "AWS=AKIAIOSFODNN7EXAMPLE ".len();
    let first_line = plain.lines().next().unwrap();
    let actual_marker_col = first_line.chars().take_while(|&c| c != '|').count();
    assert_eq!(
        actual_marker_col, expected_marker_col,
        "redaction shifted column alignment on line: {first_line}"
    );

    // 6. Dead-air span detected non-destructively (final burst at +15 s still intact!).
    assert!(
        !m1.dead_air_spans.is_empty(),
        "expected >= 1 dead_air_span during 14 s quiet interval"
    );
    assert_eq!(sess.ended_at_ms, base_ms + 15_000);
    let final_grid = chunk.seek_at(base_ms + 15_000).unwrap();
    assert!(final_grid.to_plain_text().contains("Done after quiet wait."));
}
