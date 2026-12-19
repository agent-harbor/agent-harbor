// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit SEC-720: every child the daemon spawns carries the `pre_exec` hook
//! that marks the descriptors it would inherit above stdio close-on-exec.
//!
//! The hook is installed in one place, `daemon_std_command` in
//! `src/supervisor_process.rs` (`daemon_command` is its tokio form). This
//! source scan fails when any file under `src/` constructs a process command
//! another way, so a new helper spawn cannot bypass the hook. A justified
//! exception must be named in [`ALLOWED`].

use std::path::{Path, PathBuf};

/// Spellings that construct a process command. An alias (`Command as X`)
/// would hide a later `X::new(` from the scan, so it is rejected too.
const NEEDLES: &[&str] = &["Command::new(", "Command::from(", "Command as "];

/// The only allowed constructions (file under `src/`, trimmed line): the
/// helper itself. Each must occur exactly once.
const ALLOWED: &[(&str, &str)] = &[
    (
        "supervisor_process.rs",
        "let mut command = std::process::Command::new(program);",
    ),
    (
        "supervisor_process.rs",
        "Command::from(daemon_std_command(program))",
    ),
];

fn log_path(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&dir).expect("create test log directory");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| entry.expect("read directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn contain_fd_every_daemon_child_is_created_through_the_hooked_helper() {
    let log = log_path("contain-fd-every-daemon-child-is-created-through-the-hooked-helper");
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_sources(&src, &mut files);

    let mut violations = Vec::new();
    let mut allowed_hits = vec![0_usize; ALLOWED.len()];
    let mut helper_body = None;
    for file in &files {
        let relative = file
            .strip_prefix(&src)
            .expect("source under src/")
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        if relative == "supervisor_process.rs" {
            helper_body = text
                .split_once("fn daemon_std_command")
                .and_then(|(_, rest)| rest.split_once("\n}\n").map(|(body, _)| body.to_string()));
        }
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") || !NEEDLES.iter().any(|n| trimmed.contains(n)) {
                continue;
            }
            match ALLOWED.iter().position(|(f, l)| *f == relative && *l == trimmed) {
                Some(allowed) => allowed_hits[allowed] += 1,
                None => violations.push(format!("src/{relative}:{}: {trimmed}", index + 1)),
            }
        }
    }

    let diagnostics = format!(
        "files={}\nviolations={violations:#?}\nallowed_hits={allowed_hits:?}\nhelper_body={helper_body:?}\n",
        files.len()
    );
    std::fs::write(&log, diagnostics).expect("write scan diagnostics");
    let context = format!("log={}", log.display());

    assert!(
        violations.is_empty(),
        "spawn sites that bypass daemon_std_command/daemon_command (and so the SEC-720 \
         descriptor hook):\n{}\n{context}",
        violations.join("\n")
    );
    assert!(
        allowed_hits.iter().all(|hits| *hits == 1),
        "each allowed construction must occur exactly once; hits={allowed_hits:?}; {context}"
    );
    let helper_body = helper_body.expect("daemon_std_command is defined in supervisor_process.rs");
    assert!(
        helper_body.contains(".pre_exec(") && helper_body.contains("mark_inherited_fds_cloexec("),
        "daemon_std_command no longer installs the descriptor hook; {context}"
    );
}
