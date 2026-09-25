// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real-amp end-to-end: the amp-poc-backend drives a REAL amp-cli to its native
//! "Approval Required" dialog, AH answers "Allow Once", amp runs the gated tool,
//! and the marker lands.
//!
//! This is the honest round-trip proof for the Amp POC. It is `#[ignore]`d
//! because it needs the real `amp` binary on PATH and drives it under a PTY
//! (via `crates/amp-poc-backend/drive_amp.py`); run it explicitly:
//!
//! ```text
//! repro exec . -- scripts/run-test-suite.sh cargo nextest run \
//!     -p amp-poc-backend --run-ignored all -E 'test(real_amp_approval_roundtrip)'
//! ```
//!
//! What it asserts (decoded FIRST-HAND from the recording, never a self-approval):
//!   1. real amp rendered the native `╭─ Approval Required ─╮` dialog for the
//!      server-leased `Bash: touch <marker>` tool (permission rule → `ask`);
//!   2. the driver selected "Allow Once" (the recording carries the marker);
//!   3. amp itself RAN the gated tool → the marker file exists;
//!   4. amp reported `executor_tool_result {status:"done"}` back to the server.

use std::path::PathBuf;
use std::process::Command;

/// Strip terminal escape sequences from a raw PTY capture so plain text can be
/// grepped. Mirrors the ANSI stripping in `run.sh`.
fn strip_ansi(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    // CSI / OSC / charset / DCS / lone control bytes.
    let patterns = [
        r"\x1b\[[0-9;?]*[A-Za-z]",
        r"\x1b\][0-9;]*[^\x07\x1b]*\x07?",
        r"\x1b[()][AB0]",
        r"\x1bP[^\\]*\\",
        r"[\x00-\x08\x0b-\x1f]",
    ];
    let mut out = s.into_owned();
    for p in patterns {
        let re = regex_lite(p);
        out = re.replace_all(&out, "");
    }
    out
}

/// Tiny hand-rolled replacement so this test needs no regex crate: only the five
/// fixed escape-class patterns above are supported.
mod regexlite {
    pub struct R {
        pat: &'static str,
    }
    pub fn compile(pat: &'static str) -> R {
        R { pat }
    }
    impl R {
        pub fn replace_all(&self, input: &str, _with: &str) -> String {
            // Delegate to a byte scanner keyed on the ESC (0x1b) sequences plus a
            // control-byte class. This is sufficient for the five fixed patterns.
            let bytes = input.as_bytes();
            let mut out = Vec::with_capacity(bytes.len());
            let mut i = 0;
            let is_ctrl = self.pat.starts_with("[\\x00");
            while i < bytes.len() {
                let b = bytes[i];
                if is_ctrl {
                    // Drop C0 controls except \t (0x09), \n (0x0a).
                    if (b <= 0x08) || (0x0b..=0x1f).contains(&b) {
                        i += 1;
                        continue;
                    }
                    out.push(b);
                    i += 1;
                    continue;
                }
                if b == 0x1b && i + 1 < bytes.len() {
                    let n = bytes[i + 1];
                    match n {
                        b'[' => {
                            // CSI: ESC [ params letter
                            let mut j = i + 2;
                            while j < bytes.len() && matches!(bytes[j], b'0'..=b'9' | b';' | b'?') {
                                j += 1;
                            }
                            if j < bytes.len() && bytes[j].is_ascii_alphabetic() {
                                i = j + 1;
                                continue;
                            }
                        }
                        b']' => {
                            // OSC: ESC ] ... BEL
                            let mut j = i + 2;
                            while j < bytes.len() && bytes[j] != 0x07 && bytes[j] != 0x1b {
                                j += 1;
                            }
                            if j < bytes.len() && bytes[j] == 0x07 {
                                j += 1;
                            }
                            i = j;
                            continue;
                        }
                        b'(' | b')' => {
                            if i + 2 < bytes.len() && matches!(bytes[i + 2], b'A' | b'B' | b'0') {
                                i += 3;
                                continue;
                            }
                        }
                        b'P' => {
                            // DCS: ESC P ... ESC \
                            let mut j = i + 2;
                            while j + 1 < bytes.len()
                                && !(bytes[j] == 0x1b && bytes[j + 1] == b'\\')
                            {
                                j += 1;
                            }
                            i = (j + 2).min(bytes.len());
                            continue;
                        }
                        _ => {}
                    }
                }
                out.push(b);
                i += 1;
            }
            String::from_utf8_lossy(&out).into_owned()
        }
    }
}
use regexlite::compile as regex_lite;

fn workspace_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = <root>/crates/amp-poc-backend
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.pop();
    p.pop();
    p
}

fn amp_on_path() -> bool {
    Command::new("sh")
        .arg("-c")
        .arg("command -v amp")
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

#[test]
#[ignore = "requires the real `amp` binary on PATH; drives it under a PTY (run explicitly)"]
fn real_amp_approval_roundtrip() {
    if !amp_on_path() {
        tracing::info!("SKIP: `amp` not on PATH");
        return;
    }
    let root = workspace_root();
    let work = PathBuf::from("/tmp/amp-poc");

    // Drive real amp against the POC backend via the committed harness. run.sh
    // builds the backend, starts it, drives amp under a PTY, and captures the
    // recording (amp.cap), the wire frames (framelog.jsonl) and the marker.
    let status = Command::new("bash")
        .arg(root.join("crates/amp-poc-backend/run.sh"))
        .current_dir(&root)
        .status()
        .expect("run amp POC harness");
    assert!(status.success(), "run.sh exited non-zero");

    // (3) amp itself RAN the gated tool → the marker exists.
    let marker = work.join("marker");
    assert!(
        marker.exists(),
        "marker not created — amp did not run the approved tool"
    );

    // (1)+(2) Decode the recording FIRST-HAND: the native dialog rendered, it
    // named the leased command, and the driver selected "Allow Once".
    let cap = std::fs::read(work.join("amp.cap")).expect("read amp.cap recording");
    let screen = strip_ansi(&cap);
    assert!(
        screen.contains("Approval Required"),
        "recording lacks the native 'Approval Required' dialog"
    );
    assert!(
        screen.contains("Allow Once"),
        "recording lacks the 'Allow Once' option"
    );
    assert!(
        screen.contains("touch /tmp/amp-poc/marker"),
        "dialog did not show the leased Bash command"
    );
    assert!(
        screen.contains("DROVE: pressed Enter for Allow Once"),
        "driver did not answer the dialog with 'Allow Once'"
    );

    // (4) amp reported the tool result back to the server (proof it executed the
    // tool after approval, not a self-approval/auto-reject).
    let framelog =
        std::fs::read_to_string(work.join("framelog.jsonl")).expect("read framelog.jsonl");
    let ran_tool = framelog.lines().any(|l| {
        serde_json::from_str::<serde_json::Value>(l)
            .ok()
            .and_then(|v| {
                let f = v.get("frame")?;
                let is_result = f.get("method").and_then(|m| m.as_str())
                    == Some("executor_tool_result")
                    || f.get("type").and_then(|m| m.as_str()) == Some("executor_tool_result");
                let done = f
                    .pointer("/params/run/status")
                    .or_else(|| f.pointer("/run/status"))
                    .and_then(|s| s.as_str())
                    == Some("done");
                Some(is_result && done)
            })
            .unwrap_or(false)
    });
    assert!(
        ran_tool,
        "amp never sent executor_tool_result{{status:done}} — no genuine tool run"
    );
}
