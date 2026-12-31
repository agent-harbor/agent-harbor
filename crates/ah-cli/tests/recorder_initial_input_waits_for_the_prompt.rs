// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent record --initial-input` types into the recorded program only
//! once the program's prompt takes keys as typed: it reads its terminal key
//! by key, and it has turned bracketed paste on.
//!
//! An interactive agent starts in a terminal that is still in line
//! (canonical) mode, and takes it out of line mode when its UI starts:
//! Cursor's TUI about 2.5 s after it starts. Input typed before that is
//! handled by the terminal itself: it is echoed, and the carriage return
//! that should submit the prompt is translated into a line feed (`ICRNL`,
//! <https://man7.org/linux/man-pages/man3/termios.3.html>). The agent then
//! reads `text\n`, which a TUI takes as a newline in its composer, not as
//! Enter, and the prompt is never submitted. Keys that arrive after that but
//! before the composer is listening are lost; Cursor's text input turns
//! bracketed paste on when it mounts
//! (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>, mode 2004).
//!
//! The stand-in agents are shell scripts that behave that way and write out,
//! in hex, the bytes their prompt reads. No mock is involved: the recorder,
//! its PTY and the terminal line discipline are the real ones.

#![cfg(unix)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long a stand-in takes to start its prompt: longer than the injection
/// delay below, so input sent on that delay alone arrives before it.
const STARTUP_SECONDS: u32 = 2;
/// [`STARTUP_SECONDS`] in the tenths of a second `stty time` takes.
const STARTUP_DECISECONDS: u32 = STARTUP_SECONDS * 10;

fn test_dir(name: &str) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ah-cli manifest lives under workspace/crates/ah-cli");
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos();
    let dir = workspace
        .join("target")
        .join("test-logs")
        .join("ah-cli")
        .join("recorder-initial-input")
        .join(format!("{name}-{}-{unique}", std::process::id()));
    fs::create_dir_all(&dir).expect("create the test directory");
    dir
}

/// Record `script` with `--initial-input`, wait for the recorder to exit,
/// and return what the script wrote to `received`.
fn record_with_initial_input(dir: &Path, script: &str, initial_input: &str) -> String {
    record_agent_with_initial_input(dir, None, script, initial_input)
}

/// [`record_with_initial_input`], with `script` recorded as the agent
/// `agent_software`.
fn record_agent_with_initial_input(
    dir: &Path,
    agent_software: Option<&str>,
    script: &str,
    initial_input: &str,
) -> String {
    let script_path = dir.join("agent.sh");
    let received = dir.join("received");
    fs::write(&script_path, script).expect("write the stand-in agent");
    let stderr = dir.join("recorder.stderr");

    let mut recorder = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["agent", "record", "--headless", "--no-monitoring"])
        .arg("--initial-input")
        .arg(initial_input)
        .args([
            "--initial-input-delay-ms",
            "100",
            "--initial-input-submit-delay-ms",
            "200",
        ])
        .args(agent_software.map(|agent| format!("--agent-software={agent}")))
        .arg("--out-file")
        .arg(dir.join("recording.ahr"))
        .arg("--")
        .arg("sh")
        .arg(&script_path)
        .arg(&received)
        .current_dir(dir)
        .env("AH_HOME", dir.join("ah-home"))
        .env("AH_LOG_FILE", dir.join("recorder.log"))
        .env_remove("AH_RECORD_INITIAL_INPUT")
        .env_remove("AH_RECORD_INITIAL_INPUT_DELAY_MS")
        .env_remove("AH_RECORD_INITIAL_INPUT_SUBMIT_DELAY_MS")
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .env_remove("AH_CMDTRACE_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(File::create(&stderr).expect("recorder stderr"))
        .spawn()
        .expect("spawn ah agent record");

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = recorder.try_wait().expect("poll the recorder") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = recorder.kill();
            let _ = recorder.wait();
            panic!(
                "the recorder did not exit within 60 s; see {}",
                dir.display()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let received = fs::read_to_string(&received).unwrap_or_else(|error| {
        panic!(
            "the stand-in agent wrote nothing ({error}); recorder exited {status}; \
             stderr:\n{}",
            fs::read_to_string(&stderr).unwrap_or_default()
        )
    });
    received.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The submit key reaches an agent that leaves line mode late as the
/// carriage return it was sent as, after the text. This one turns bracketed
/// paste on first, so only the wait for key-by-key reading protects it.
#[test]
fn the_initial_input_reaches_an_agent_that_leaves_line_mode_late_as_typed() {
    let dir = test_dir("late-raw-mode");
    let script = format!(
        "printf '\\033[?2004h'\n\
         sleep {STARTUP_SECONDS}\n\
         stty raw -echo\n\
         dd bs=1 count=4 2>/dev/null | od -An -tx1 > \"$1\"\n"
    );
    let received = record_with_initial_input(&dir, &script, "abc\\r");
    assert_eq!(
        received,
        "61 62 63 0d",
        "the agent must read `abc` and then the carriage return, not the line feed \
         the terminal makes of it in line mode; see {}",
        dir.display()
    );
}

/// An agent that leaves line mode at once but whose prompt starts listening
/// later gets the input when it does: what arrives before is lost, as keys
/// read by a TUI before its composer is mounted are. Its `cat` reads and
/// drops input until the terminal has been quiet for the startup time
/// (`stty min 0 time`, portable where `timeout --foreground` is not); its
/// `dd` then waits up to 25.5 s for each byte.
#[test]
fn the_initial_input_waits_for_the_agent_to_turn_bracketed_paste_on() {
    let dir = test_dir("late-bracketed-paste");
    let script = format!(
        "stty raw -echo\n\
         stty min 0 time {STARTUP_DECISECONDS}\n\
         cat > /dev/null\n\
         printf '\\033[?2004h'\n\
         stty min 0 time 255\n\
         dd bs=1 count=4 2>/dev/null | od -An -tx1 > \"$1\"\n"
    );
    let received = record_with_initial_input(&dir, &script, "abc\\r");
    assert_eq!(
        received,
        "61 62 63 0d",
        "the input must be typed after the agent turns bracketed paste on, not into \
         the startup that discards it; see {}",
        dir.display()
    );
}

/// A program that never leaves line mode still gets the input, as a line.
#[test]
fn the_initial_input_still_reaches_a_program_that_reads_lines() {
    let dir = test_dir("line-mode");
    let script = "IFS= read -r line\nprintf '%s' \"$line\" | od -An -tx1 > \"$1\"\n";
    let received = record_with_initial_input(&dir, script, "abc\\r");
    assert_eq!(received, "61 62 63", "see {}", dir.display());
}

/// How long the stand-in's consent dialog must have had no key before it goes:
/// longer than the input's delays and the recorder's looks at the screen.
const DIALOG_DECISECONDS: u32 = 30;

/// An agent that opens on a data-consent dialog gets nothing typed into it
/// (`specs/Agent-Question-Automation.md` § Data-Consent Dialogs): the input
/// arrives, text first and then the submit key, once the dialog is gone and
/// the agent shows its prompt. The dialog is agy's; it writes down every byte
/// it reads and leaves after a quiet while, as if the person had answered it.
#[test]
fn the_initial_input_waits_for_a_data_consent_dialog_to_go() {
    let dir = test_dir("data-consent-dialog");
    let into_dialog = dir.join("received.into-dialog");
    let script = format!(
        "stty raw -echo\n\
         stty min 0 time {DIALOG_DECISECONDS}\n\
         printf '\\033[2J\\033[HTerms of Service & Data Use\\r\\n\\r\\n\
         \u{20} > [x] Yes, I agree to help improve Antigravity CLI\\r\\n\
         \u{20}   [Previous]      [Done]\\r\\n\
         \u{20} Navigate  enter Toggle\\r\\n\\033[?2004h'\n\
         cat > \"$1.into-dialog\"\n\
         printf '\\033[2J\\033[H> '\n\
         stty min 0 time 255\n\
         dd bs=1 count=4 2>/dev/null | od -An -tx1 > \"$1\"\n"
    );
    let received = record_agent_with_initial_input(&dir, Some("agy"), &script, "abc\\r");
    assert_eq!(
        fs::read(&into_dialog).expect("the dialog was shown"),
        b"",
        "nothing may be typed into the dialog; see {}",
        dir.display()
    );
    assert_eq!(
        received,
        "61 62 63 0d",
        "the input must arrive at the prompt after the dialog; see {}",
        dir.display()
    );
}
