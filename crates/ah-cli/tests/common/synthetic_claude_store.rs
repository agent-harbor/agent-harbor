// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: a deterministic synthetic Claude Code store for FSA13's
//! import tests (`session_import_load`, `session_index_memory`). Generated
//! transcripts of a chosen size, never real ones: rounds of a message, a Bash
//! tool call and its code-like output, drawn Zipf-like from a synthetic
//! vocabulary.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::Path;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

/// splitmix64: a deterministic generator, so the workload is the same on
/// every run.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub const SYLLABLES: &[&str] = &[
    "ka", "ro", "mi", "ten", "sa", "lo", "vex", "dri", "pan", "qu", "zel", "mor", "fi", "gan",
    "tor", "bel", "nis", "ux", "par", "sel", "cor", "dat", "ex", "im", "lin", "pre", "str", "ack",
    "ent", "ion", "ure", "ble", "ist", "ope", "rat", "ver", "che", "and", "ing", "ord", "tab",
    "hub", "net", "fs", "io", "db", "sync", "path", "cfg", "ses", "rec", "idx", "tok", "map",
];

/// A synthetic vocabulary word (`index` picks it deterministically).
pub fn word(index: usize) -> String {
    let mut rng = Rng(index as u64 ^ 0x5eed);
    let parts = 2 + rng.below(3);
    (0..parts).map(|_| SYLLABLES[rng.below(SYLLABLES.len())]).collect()
}

/// A word drawn Zipf-like from a vocabulary of `vocab` words.
pub fn draw(rng: &mut Rng, vocab: usize) -> String {
    let u = rng.unit();
    word((u * u * u * vocab as f64) as usize)
}

pub fn code_line(rng: &mut Rng, vocab: usize) -> String {
    match rng.below(4) {
        0 => format!(
            "    let {}_{} = {}::{}({}, {});",
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            rng.below(10_000)
        ),
        1 => format!(
            "src/{}/{}.rs:{}: warning: unused {} `{}`",
            draw(rng, vocab),
            draw(rng, vocab),
            rng.below(2000),
            draw(rng, vocab),
            draw(rng, vocab)
        ),
        2 => format!(
            "// {} the {} before {} {}",
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab)
        ),
        _ => format!(
            "fn {}(&self, {}: {}) -> Result<{}> {{",
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab),
            draw(rng, vocab)
        ),
    }
}

pub fn timestamp(second: usize) -> String {
    let base = chrono::DateTime::parse_from_rfc3339("2026-10-02T08:00:00Z").expect("base");
    (base + chrono::Duration::seconds(second as i64))
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn claude_record(session: &str, fields: Value) -> String {
    let mut record = json!({
        "parentUuid": null, "isSidechain": false, "userType": "external",
        "cwd": "/home/dev/fsa13", "sessionId": session, "version": "9.9.6",
        "gitBranch": "fsa13-branch",
    });
    for (key, value) in fields.as_object().expect("object") {
        record[key] = value.clone();
    }
    record.to_string()
}

/// A synthetic Claude Code transcript of about `bytes` bytes: rounds of a
/// message, a Bash tool call and its code-like output.
pub fn write_session(path: &Path, id: &str, bytes: usize, seed: u64, vocab: usize) {
    use std::io::Write as _;
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let mut file = std::io::BufWriter::new(std::fs::File::create(path).expect("create"));
    let mut rng = Rng(seed);
    let mut written = 0usize;
    let mut round = 0usize;
    while written < bytes {
        let second = round * 4;
        let question: Vec<String> = (0..20).map(|_| draw(&mut rng, vocab)).collect();
        let answer: Vec<String> = (0..60).map(|_| draw(&mut rng, vocab)).collect();
        let output_lines = 20 + rng.below(200);
        let output: Vec<String> = (0..output_lines).map(|_| code_line(&mut rng, vocab)).collect();
        let tool_id = format!("toolu_fsa13_{round}");
        let lines = [
            claude_record(
                id,
                json!({"type": "user", "uuid": format!("u{round}"), "timestamp": timestamp(second),
                       "message": {"role": "user", "content": question.join(" ")}}),
            ),
            claude_record(
                id,
                json!({"type": "assistant", "uuid": format!("a{round}"),
                       "parentUuid": format!("u{round}"), "timestamp": timestamp(second + 1),
                       "message": {"role": "assistant", "model": "claude-synthetic-6",
                                   "content": [{"type": "text", "text": answer.join(" ")},
                                               {"type": "tool_use", "id": tool_id, "name": "Bash",
                                                "input": {"command": format!("cargo check -p {}", draw(&mut rng, vocab))}}]}}),
            ),
            claude_record(
                id,
                json!({"type": "user", "uuid": format!("t{round}"),
                       "parentUuid": format!("a{round}"), "timestamp": timestamp(second + 2),
                       "message": {"role": "user",
                                   "content": [{"type": "tool_result", "tool_use_id": tool_id,
                                                "content": output.join("\n")}]}}),
            ),
        ];
        for line in lines {
            written += line.len() + 1;
            writeln!(file, "{line}").expect("write");
        }
        round += 1;
    }
    file.flush().expect("flush");
    drop(file);
    let file = std::fs::OpenOptions::new().write(true).open(path).expect("open");
    file.set_modified(SystemTime::now() - Duration::from_secs(600)).expect("mtime");
}
