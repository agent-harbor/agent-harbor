// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent replay --fast --at <TIME>` prints the terminal as it was at that
//! moment rather than at the end (`specs/ah-agent-record.md`, `replay`;
//! `specs/LLM-Traffic-Visualizer.md` § "Terminal at an exchange").
//!
//! The recording is a real AHR file written with the recorder's own writer;
//! no mock objects.

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_recorder::format::{RecData, RecResize, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig};

/// Unix milliseconds of the first write.
const T0_MS: u64 = 1_762_246_800_000;

fn ns(ms: u64) -> u64 {
    ms * 1_000_000
}

/// Three lines written one second apart.
fn write_recording(path: &Path) {
    let config = WriterConfig::default().with_max_block_size(1024 * 1024).with_brotli_quality(0);
    let mut writer = AhrWriter::create(path, config).expect("create the recording");
    writer
        .append_record(Record::Resize(RecResize::new(ns(T0_MS), 40, 6)))
        .expect("resize");
    let mut offset = 0_u64;
    for (second, text) in ["first line\r\n", "second line\r\n", "third line\r\n"].iter().enumerate()
    {
        writer
            .append_record(Record::Data(RecData::new(
                ns(T0_MS + second as u64 * 1000),
                offset,
                text.as_bytes().to_vec(),
            )))
            .expect("write");
        offset += text.len() as u64;
    }
    writer.finalize().expect("finalize the recording");
}

fn replay(home: &Path, recording: &Path, extra: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["agent", "replay", "--fast", "--no-colors"])
        .args(extra)
        .arg(recording)
        .env("HOME", home)
        .env("AH_HOME", home.join("ah"))
        .env("AH_LOG_FILE", home.join("ah.log"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("AH_INSTANCE_NAME")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .reliable_output()
        .expect("run ah agent replay");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// @tag llm-traffic
/// @tag cli
#[test]
fn agent_replay_at_prints_the_terminal_as_it_was_then() {
    let home = tempfile::tempdir().expect("home");
    let recording = home.path().join("session.ahr");
    write_recording(&recording);

    let (ok, all, stderr) = replay(home.path(), &recording, &[]);
    assert!(ok, "{stderr}");
    assert!(all.contains("third line"), "{all}");

    // Unix milliseconds: one second in, the second line is there, not the third.
    let at = (T0_MS + 1_000).to_string();
    let (ok, then, stderr) = replay(home.path(), &recording, &["--at", &at]);
    assert!(ok, "{stderr}");
    assert!(
        then.contains("first line") && then.contains("second line"),
        "{then}"
    );
    assert!(!then.contains("third line"), "{then}");

    // RFC 3339, the same moment.
    let (ok, rfc, stderr) = replay(home.path(), &recording, &["--at", "2025-11-04T09:00:01Z"]);
    assert!(ok, "{stderr}");
    assert_eq!(rfc, then);

    // A time that is neither is refused with a reason.
    let (ok, _, stderr) = replay(home.path(), &recording, &["--at", "yesterday"]);
    assert!(!ok);
    assert!(stderr.contains("--at"), "{stderr}");
}
