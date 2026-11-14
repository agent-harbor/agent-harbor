// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent replay --fast` prints the recording's final state with the
//! agent's colours and attributes, and `--no-colors` prints the same text
//! without any escape (`specs/ah-agent-record.md`, `replay`, `--fast` and
//! `--no-colors`).

use ah_process_output::ReliableOutput;
use std::path::Path;
use std::process::Command;

use ah_recorder::format::{RecData, RecResize, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};

/// Agent output with a red run and a dim run, each reset by the agent.
const RED_AND_DIM: &[u8] =
    b"plain start\r\n\x1b[31mred words\x1b[0m then plain\r\n\x1b[2mdim hint\x1b[0m\r\n";

/// Write a 40x6 recording whose only output is `data`.
fn write_recording(path: &Path, data: &[u8]) {
    let config = WriterConfig::default().with_max_block_size(1024 * 1024).with_brotli_quality(0);
    let mut writer = AhrWriter::create(path, config).expect("create the recording");
    let ts = now_ns();
    writer
        .append_record(Record::Resize(RecResize::new(ts, 40, 6)))
        .expect("write the resize");
    writer
        .append_record(Record::Data(RecData::new(ts + 1, 0, data.to_vec())))
        .expect("write the output");
    writer.finalize().expect("finalize the recording");
}

/// `ah agent replay --fast [extra] <recording>` confined to `home`: HOME, the
/// XDG directories and the log file all point into it, and no ambient tmux
/// session, instance name or log file of the caller is inherited.
fn replay_fast_command(home: &Path, recording: &Path, extra: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .args(["agent", "replay", "--fast"])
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
        .env_remove("TMUX_PANE");
    command
}

/// Run `ah agent replay --fast [extra] <recording>` in an isolated home and
/// return its stdout.
fn replay_fast(home: &Path, recording: &Path, extra: &[&str]) -> String {
    let output = replay_fast_command(home, recording, extra)
        .reliable_output()
        .expect("run ah agent replay");
    assert!(
        output.status.success(),
        "ah agent replay --fast {extra:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("replay output is UTF-8")
}

/// `--fast` carries the recording's red and dim to stdout, and every line
/// ends in an SGR reset; `--no-colors` prints the same text with no escape.
///
/// @tag recorder
/// @tag cli
/// @spec specs/ah-agent-record.md#--fast
/// @spec specs/ah-agent-record.md#--no-colors
#[test]
fn replay_fast_prints_colours_and_no_colors_prints_the_same_text_plain() {
    let dir = tempfile::tempdir().expect("temp dir");
    let recording = dir.path().join("colours.ahr");
    write_recording(&recording, RED_AND_DIM);

    let coloured = replay_fast(dir.path(), &recording, &[]);
    assert!(
        coloured.contains("\x1b[31mred words"),
        "red must reach stdout: {coloured:?}"
    );
    assert!(
        coloured.contains("\x1b[2mdim hint"),
        "dim must reach stdout: {coloured:?}"
    );
    for line in coloured.split_terminator('\n') {
        assert!(
            line.ends_with("\x1b[0m"),
            "every line ends in a reset: {line:?}"
        );
    }

    let plain = replay_fast(dir.path(), &recording, &["--no-colors"]);
    assert!(
        !plain.contains('\x1b'),
        "--no-colors emits no escape: {plain:?}"
    );
    assert_eq!(plain, "plain start\nred words then plain\ndim hint\n\n\n\n");
    assert_eq!(
        strip_sgr(&coloured),
        plain,
        "colours are the only difference"
    );
}

/// A recording longer than its 6-row screen prints every line it output,
/// ending with the final screen, not only its first screenful.
///
/// @tag recorder
/// @tag cli
/// @spec specs/ah-agent-record.md#--fast
#[test]
fn replay_fast_prints_a_recording_longer_than_the_screen_through_its_last_line() {
    let dir = tempfile::tempdir().expect("temp dir");
    let recording = dir.path().join("long.ahr");
    let data: String = (0..20).map(|n| format!("line {n}\r\n")).collect();
    write_recording(&recording, data.as_bytes());

    let expected: String = (0..20).map(|n| format!("line {n}\n")).chain(["\n".into()]).collect();
    let plain = replay_fast(dir.path(), &recording, &["--no-colors"]);
    assert_eq!(plain, expected);
    assert_eq!(
        strip_sgr(&replay_fast(dir.path(), &recording, &[])),
        expected
    );
}

/// When stdout's reader has gone (`ah agent replay --fast | head -1`), the
/// replay ends silently by SIGPIPE, as every other `ah` command does.
///
/// @tag recorder
/// @tag cli
/// @spec specs/ah-agent-record.md#--fast
#[cfg(unix)]
#[test]
fn replay_fast_into_a_closed_pipe_ends_silently_by_sigpipe() {
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;

    let dir = tempfile::tempdir().expect("temp dir");
    let recording = dir.path().join("colours.ahr");
    write_recording(&recording, RED_AND_DIM);

    for extra in [&[][..], &["--no-colors"][..]] {
        let (reader, writer) = nix::unistd::pipe().expect("create the stdout pipe");
        // With the reader closed before the child starts, its first stdout
        // write fails with EPIPE.
        drop(reader);
        let output = replay_fast_command(dir.path(), &recording, extra)
            .stdin(Stdio::null())
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped())
            .reliable_output()
            .expect("run ah agent replay");
        assert_eq!(
            output.status.signal(),
            Some(libc::SIGPIPE),
            "{extra:?}: {output:?}"
        );
        assert!(
            output.stderr.is_empty(),
            "{extra:?} prints nothing on stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// `text` without its SGR sequences (`ESC [ ... m`), the only escapes these
/// recordings' final states carry.
fn strip_sgr(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            assert_eq!(
                chars.next(),
                Some('['),
                "only CSI sequences expected: {text:?}"
            );
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    assert_eq!(c, 'm', "only SGR sequences expected: {text:?}");
                    break;
                }
            }
        } else {
            plain.push(ch);
        }
    }
    plain
}
