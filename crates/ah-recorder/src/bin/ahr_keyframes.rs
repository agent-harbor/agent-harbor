// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ahr_keyframes <pty-sse.json> <keyframes.json>`: the keyframes of a
//! recorded session's terminal, for the WebUI stand-ins' scrub of the TUI
//! view (TDP-AREQ7). `scripts/record-webui-fixtures.sh` runs it when it
//! records a scenario, over the PTY frames it exported (the same bytes the
//! stand-in replays, so the keyframes' byte offsets count those bytes), with
//! the server's builder and intervals (`ah_recorder::keyframes`).

use std::process::ExitCode;

use ah_recorder::AhrEvent;
use ah_recorder::keyframes::{KEYFRAME_INTERVAL_BYTES, KEYFRAME_INTERVAL_NS, build_keyframes};
use serde_json::{Value, json};

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn run(input: &str, output: &str) -> Result<usize, String> {
    let text = std::fs::read_to_string(input).map_err(|e| format!("{input}: {e}"))?;
    let frames: Vec<Value> = serde_json::from_str(&text).map_err(|e| format!("{input}: {e}"))?;
    let mut events = Vec::new();
    let mut size: Option<(u16, u16)> = None;
    let mut off = 0u64;
    for frame in &frames {
        let ts_ns = frame["timestamp"].as_u64().unwrap_or(0).saturating_mul(1_000_000);
        match frame["type"].as_str() {
            Some("terminal_resize") => {
                let cols = frame["cols"].as_u64().unwrap_or(0) as u16;
                let rows = frame["rows"].as_u64().unwrap_or(0) as u16;
                size.get_or_insert((cols, rows));
                events.push(AhrEvent::Resize { ts_ns, cols, rows });
            }
            Some("terminal") => {
                let data = decode_base64(frame["data"].as_str().unwrap_or(""))
                    .ok_or_else(|| format!("{input}: a frame is not base64"))?;
                let len = data.len() as u64;
                events.push(AhrEvent::Data {
                    ts_ns,
                    start_byte_off: off,
                    data,
                });
                off += len;
            }
            _ => {}
        }
    }
    let (cols, rows) = size.unwrap_or((80, 24));
    let index = build_keyframes(
        &events,
        cols,
        rows,
        KEYFRAME_INTERVAL_NS,
        KEYFRAME_INTERVAL_BYTES,
    );
    let keyframes: Vec<Value> = index
        .keyframes
        .iter()
        .map(|k| {
            json!({
                "index": k.index,
                "tMs": k.ts_ns / 1_000_000,
                "byteOff": k.byte_off,
                "cols": k.cols,
                "rows": k.rows,
                "screen": k.screen,
            })
        })
        .collect();
    let count = keyframes.len();
    let document = json!({
        "intervalMs": index.interval_ns / 1_000_000,
        "intervalBytes": index.interval_bytes,
        "keyframes": keyframes,
    });
    std::fs::write(output, document.to_string()).map_err(|e| format!("{output}: {e}"))?;
    Ok(count)
}

/// A line on stderr: the tool's whole output (its result is the file).
fn report(line: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "{line}");
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output] = args.as_slice() else {
        report(format_args!(
            "usage: ahr_keyframes <pty-sse.json> <keyframes.json>"
        ));
        return ExitCode::from(2);
    };
    match run(input, output) {
        Ok(count) => {
            report(format_args!("ahr_keyframes: {count} keyframes"));
            ExitCode::SUCCESS
        }
        Err(error) => {
            report(format_args!("ahr_keyframes: {error}"));
            ExitCode::FAILURE
        }
    }
}
