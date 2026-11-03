// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent is a POSIX shell script on a Unix PTY.
#![cfg(unix)]

//! Input written to a recorded agent's PTY while the agent is not reading is
//! held, in order, and delivered once it reads
//! (`specs/ah-agent-record.md` § "Relay guarantees").
//!
//! The recorder sets `O_NONBLOCK` on the PTY master's file description when
//! it starts capturing, so a write the slave's input queue has no room for
//! fails with `EAGAIN`. Before the fix `RecordingSession::write_input` wrote
//! straight to that descriptor: once the agent had left about 64 KiB unread,
//! every further keystroke failed and the live viewer discarded the error.
//!
//! * `input_written_while_the_agent_is_not_reading_arrives_in_order`: the
//!   stand-in agent puts its terminal in raw mode and does not read until the
//!   test lets it; meanwhile 256 KiB of input is written in keystroke-sized
//!   pieces. Every write must be accepted, and once the agent reads it must
//!   receive every byte, in order.
//!
//! @tag ah-recorder recorder-relay
//! @spec specs/ah-agent-record.md

use ah_recorder::{PtyEvent, PtyRecorder, PtyRecorderConfig, RecordingSession};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Much more than the kernel buffers for a PTY's input (4 KiB of line
/// discipline plus 64 KiB of flip buffer on Linux), so the writes overrun it.
const INPUT_BYTES: usize = 256 * 1024;
/// The size of one write: a burst of typed keys.
const PIECE: usize = 64;

/// A stand-in agent: raw mode (no line editing, no echo), then waits for the
/// file `$GO` before reading exactly `$COUNT` bytes of input into `$OUT`.
const NOT_READING_AGENT: &str = r#"stty raw -echo
echo READY
while [ ! -e "$GO" ]; do sleep 0.05; done
head -c "$COUNT" > "$OUT"
echo DONE
"#;

struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_recorder_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

/// Printable input whose position is recoverable from its content: piece `i`
/// is `<i>` in decimal followed by letters, so a reordered or missing piece
/// shows where it went wrong.
fn input_pattern() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(INPUT_BYTES);
    for piece in 0..INPUT_BYTES / PIECE {
        let mut chunk = format!("<{piece}>").into_bytes();
        let fill = b"abcdefghijklmnopqrstuvwxyz";
        while chunk.len() < PIECE {
            chunk.push(fill[chunk.len() % fill.len()]);
        }
        bytes.extend_from_slice(&chunk);
    }
    bytes
}

/// Receive PTY events until the agent's output contains `marker`, or the
/// deadline passes. Returns the output seen.
async fn wait_for_output(
    session: &mut RecordingSession,
    output: &mut String,
    marker: &str,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    while !output.contains(marker) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        match tokio::time::timeout(remaining, session.next_event()).await {
            Ok(Some(PtyEvent::Data(data))) => output.push_str(&String::from_utf8_lossy(&data)),
            Ok(Some(PtyEvent::Exit { .. })) | Ok(None) => return output.contains(marker),
            Ok(Some(_)) => {}
            Err(_) => return false,
        }
    }
    true
}

#[tokio::test(flavor = "current_thread")]
async fn input_written_while_the_agent_is_not_reading_arrives_in_order() {
    let name = "input_written_while_the_agent_is_not_reading_arrives_in_order";
    let mut log = TestLog::new(name);
    let dir = tempfile::tempdir().expect("tempdir");
    let go = dir.path().join("go");
    let out = dir.path().join("received");
    let config = PtyRecorderConfig {
        env_vars: vec![
            ("GO".into(), go.display().to_string()),
            ("OUT".into(), out.display().to_string()),
            ("COUNT".into(), INPUT_BYTES.to_string()),
        ],
        ..PtyRecorderConfig::default()
    };
    let (mut recorder, rx) = PtyRecorder::spawn(
        "sh",
        &["-c".to_string(), NOT_READING_AGENT.to_string()],
        config,
    )
    .expect("spawn the stand-in agent");
    let writer = recorder.take_writer();
    let (capture, killer, _controller) = recorder.start_capture_and_get_killer();
    let mut session = RecordingSession::new(writer, capture, killer, rx, None, None);

    let mut output = String::new();
    assert!(
        wait_for_output(&mut session, &mut output, "READY", Duration::from_secs(30)).await,
        "the stand-in never became ready; output: {output:?}; log: {}",
        log.path.display()
    );

    // The agent is not reading: write it all, a burst of keys at a time.
    let input = input_pattern();
    let mut refused = Vec::new();
    for (index, piece) in input.chunks(PIECE).enumerate() {
        if let Err(error) = session.write_input(piece) {
            refused.push((index, error.to_string()));
        }
    }
    log.line(format!(
        "{} of {} writes refused",
        refused.len(),
        INPUT_BYTES / PIECE
    ));
    if let Some((index, error)) = refused.first() {
        log.line(format!("first refused write: piece {index}: {error}"));
    }

    // Now the agent reads.
    std::fs::write(&go, b"").expect("let the agent read");
    let done = wait_for_output(&mut session, &mut output, "DONE", Duration::from_secs(60)).await;
    let received = std::fs::read(&out).unwrap_or_default();
    log.line(format!(
        "agent received {} of {INPUT_BYTES} bytes",
        received.len()
    ));
    if !done {
        let _ = session.kill_child();
    }
    assert!(
        refused.is_empty(),
        "{} of {} writes to a PTY whose agent was not reading were refused (first: {:?}); \
         the agent received {} of {INPUT_BYTES} bytes; log: {}",
        refused.len(),
        INPUT_BYTES / PIECE,
        refused.first(),
        received.len(),
        log.path.display()
    );
    assert!(
        done,
        "the agent never received all {INPUT_BYTES} bytes (it got {}); log: {}",
        received.len(),
        log.path.display()
    );
    if let Some(at) = received.iter().zip(&input).position(|(got, sent)| got != sent) {
        let context = |bytes: &[u8]| {
            String::from_utf8_lossy(&bytes[at.saturating_sub(16)..(at + 48).min(bytes.len())])
                .into_owned()
        };
        log.line(format!("first difference at byte {at}"));
        panic!(
            "the agent's input differs from what was written at byte {at}: got {:?}, \
             sent {:?}; log: {}",
            context(&received),
            context(&input),
            log.path.display()
        );
    }
    assert_eq!(received.len(), input.len(), "log: {}", log.path.display());
}
