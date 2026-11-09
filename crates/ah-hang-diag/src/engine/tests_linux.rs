// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The progress verdict on Linux against real processes: a command whose
//! only work is writing a tmpfs file is progressing, and one writing only a
//! pipe shows no file I/O (`specs/Agent-Anti-Halting.md` §
//! "Implementation: `HangDiagnosticEngine`", "Progress").
//!
//! Nothing is mocked: the engine runs the production [`LinuxBackend`] on the
//! `progress_tmpfs_write` fixture.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ah_hang_diag_fixtures::{FixtureCommand, FixtureStdin};

use super::*;
use crate::test_support::TestLog;

/// One of the fixture's 4 KiB chunks. It writes one every 50 ms nominally,
/// but its sleeps overrun: on the aarch64 builder VM it managed 3 to 9 per
/// 400 ms progress window (12–36 KiB), so the bound is one chunk — "the
/// writes are seen at all", which is what the signal used to fail. Without
/// the tmpfs descriptors the window reads exactly 0.
const CHUNK_BYTES: u64 = 4096;

fn diagnose_writer(log: &mut TestLog, args: &[&str]) -> DiagnosisOutcome {
    let mut command = FixtureCommand::new("progress_tmpfs_write").stdin(FixtureStdin::Null);
    for arg in args {
        command = command.arg(*arg);
    }
    let process = command
        .spawn_ready(Duration::from_secs(10))
        .unwrap_or_else(|error| panic!("progress_tmpfs_write {args:?}: {error}"));
    let engine = HangDiagnosticEngine::new(Arc::new(LinuxBackend::new()), EngineConfig::default());
    let request = DiagnosisRequest::new(process.pid()).with_command("progress_tmpfs_write");
    let outcome = engine
        .diagnose(&request, &|_| {}, &AtomicBool::new(false))
        .unwrap_or_else(|error| panic!("diagnose progress_tmpfs_write {args:?}: {error}"));
    log.line(format!(
        "{args:?}: {:?}\n{:#?}",
        outcome.verdict, outcome.bundle.progress
    ));
    outcome
}

/// `write_bytes` is never charged for a tmpfs page, so before the sampler
/// read the descriptors' positions this command showed no file I/O and,
/// sleeping between chunks, was judged stalled.
#[test]
fn test_linux_engine_a_tmpfs_writer_is_progressing() {
    let mut log = TestLog::new("test_linux_engine_a_tmpfs_writer_is_progressing");
    let outcome = diagnose_writer(&mut log, &["/dev/shm"]);
    let progress = outcome.bundle.progress.clone().expect("progress evidence");
    assert!(
        progress.io_bytes >= CHUNK_BYTES,
        "the tmpfs writes are file I/O: {log}"
    );
    assert!(
        matches!(outcome.verdict, Verdict::Progressing { .. }),
        "a command writing a tmpfs file is making progress, but the verdict was {:?} ({} at \
         {:.2}): {log}",
        outcome.verdict,
        outcome.bundle.classification.category.code(),
        outcome.bundle.classification.confidence
    );
}

/// Pipe traffic is not file I/O, however steady: the same writer into a
/// pipe adds nothing to `io_bytes` (it is what `wchar` would have counted).
#[test]
fn test_linux_engine_a_pipe_writer_shows_no_file_io() {
    let mut log = TestLog::new("test_linux_engine_a_pipe_writer_shows_no_file_io");
    let outcome = diagnose_writer(&mut log, &["--pipe"]);
    let progress = outcome.bundle.progress.clone().expect("progress evidence");
    assert!(
        progress.window_ms >= 400,
        "the window spans several chunks: {log}"
    );
    assert!(
        progress.io_bytes < CHUNK_BYTES,
        "the pipe writes must not be taken for file I/O: {log}"
    );
}
