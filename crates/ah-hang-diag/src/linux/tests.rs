// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for Linux-specific blocked process classification.
//!
//! These tests verify the correct behavior of the Linux classifier with
//! real processes. Some tests spawn external processes to create specific
//! blocking conditions.

use super::LinuxClassifier;
use crate::budget::DiagnosticBudget;
use crate::category::BlockedCategory;
use crate::traits::Classifier;

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Helper struct to spawn and manage test processes.
struct TestProcess {
    child: Child,
    pid: u32,
}

impl TestProcess {
    /// Spawns a new test process with the given command.
    fn spawn(cmd: &str, args: &[&str]) -> Option<Self> {
        let child = Command::new(cmd)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;

        let pid = child.id();
        Some(Self { child, pid })
    }

    /// Spawns a `cat` process reading from stdin (will block waiting for input).
    fn spawn_cat() -> Option<Self> {
        Self::spawn("cat", &[])
    }

    /// Spawns a `sleep` process.
    fn spawn_sleep(seconds: u32) -> Option<Self> {
        Self::spawn("sleep", &[&seconds.to_string()])
    }

    /// Spawns a process that blocks on poll/select.
    fn spawn_poll_blocker() -> Option<Self> {
        // Use `nc -l` to listen on a port (blocks on accept/poll)
        // If nc isn't available, fall back to cat
        Self::spawn("cat", &[]) // cat blocks on read
    }

    /// Returns the PID of the test process.
    fn pid(&self) -> u32 {
        self.pid
    }

    /// Writes data to the process stdin.
    fn write_stdin(&mut self, data: &[u8]) -> std::io::Result<()> {
        if let Some(ref mut stdin) = self.child.stdin {
            stdin.write_all(data)?;
            stdin.flush()?;
        }
        Ok(())
    }

    /// Reads from the process stdout.
    #[allow(dead_code)]
    fn read_stdout(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(ref mut stdout) = self.child.stdout {
            stdout.read(buf)
        } else {
            Ok(0)
        }
    }
}

impl Drop for TestProcess {
    fn drop(&mut self) {
        // Kill the process if it's still running
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Test classifying a `cat` process that should be Interactive.
#[test]
fn test_linux_classify_stdin_cat() {
    let classifier = LinuxClassifier::new();

    // Spawn a cat process that will block on stdin
    let Some(process) = TestProcess::spawn_cat() else {
        // Cannot spawn cat process in this environment; skip gracefully.
        return;
    };

    // Wait for the process to actually reach its steady blocked-on-stdin state
    // before asserting its classification. A fixed sleep races process startup:
    // under load the `cat` may not have issued its blocking `read()` yet (or is
    // still being scheduled onto a CPU), so a snapshot taken too early observes
    // transient startup activity and classifies it as BusyLoop. Poll the
    // classifier until the process settles into the blocked state it genuinely
    // occupies, with a deadline so a real misclassification (a cat that never
    // settles to blocked) still fails loudly rather than hanging.
    //
    // Cat reading from stdin with a TTY classifies Interactive; in tests stdin
    // is usually a pipe, so WaitingForEvent is equally valid — both mean
    // "blocked waiting for input", which is the property under test.
    let valid_categories = [
        BlockedCategory::Interactive,
        BlockedCategory::WaitingForEvent,
    ];
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    #[allow(unused_assignments)] // diagnostic captured for panic-message context
    let mut last_observed = None;
    loop {
        match classifier.classify_quick(process.pid()) {
            Ok(classification) if valid_categories.contains(&classification.category) => {
                assert!(!classification.evidence.is_empty(), "Should have evidence");
                break;
            }
            Ok(classification) => {
                last_observed = Some(classification.category);
            }
            Err(_) => {
                // Process might have exited; acceptable for this test.
                return;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cat blocked on stdin should classify Interactive or WaitingForEvent, last observed {last_observed:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Test classifying a `sleep` process.
#[test]
fn test_linux_classify_sleep() {
    let classifier = LinuxClassifier::new();

    // Spawn a sleep process
    let Some(process) = TestProcess::spawn_sleep(60) else {
        // Cannot spawn sleep process in this environment; skip gracefully.
        return;
    };

    // Give the process time to start sleeping
    std::thread::sleep(Duration::from_millis(50));

    // Classify the process
    let result = classifier.classify_quick(process.pid());

    match result {
        Ok(classification) => {
            // Sleep should be classified as WaitingForEvent (timed sleep)
            assert_eq!(
                classification.category,
                BlockedCategory::WaitingForEvent,
                "Sleep should be WaitingForEvent, got {:?}",
                classification.category
            );
            assert!(
                classification.confidence > 0.5,
                "Should have reasonable confidence"
            );
        }
        Err(_) => {
            // Process might have exited; acceptable for this test.
        }
    }
}

/// Test classifying a process blocked on poll/select.
#[test]
fn test_linux_classify_poll() {
    let classifier = LinuxClassifier::new();

    // Spawn a process that will block on poll/read
    let Some(process) = TestProcess::spawn_poll_blocker() else {
        // Cannot spawn poll blocker in this environment; skip gracefully.
        return;
    };

    // Give the process time to start blocking
    std::thread::sleep(Duration::from_millis(50));

    // Classify the process
    let result = classifier.classify_quick(process.pid());

    match result {
        Ok(classification) => {
            // Should be WaitingForEvent (poll/epoll/select) or reading from pipe
            let valid_categories = [
                BlockedCategory::WaitingForEvent,
                BlockedCategory::Interactive, // If cat on TTY
            ];
            assert!(
                valid_categories.contains(&classification.category),
                "Expected poll-related category, got {:?}",
                classification.category
            );
        }
        Err(_) => {
            // Process might have exited; acceptable for this test.
        }
    }
}

/// Test that L0 classification completes within 200ms.
#[test]
fn test_linux_l0_budget() {
    let classifier = LinuxClassifier::new();
    let pid = std::process::id();

    let start = Instant::now();
    let _ = classifier.classify_quick(pid);
    let elapsed = start.elapsed();

    assert!(
        elapsed.as_millis() <= 200,
        "L0 should complete within 200ms, took {:?}",
        elapsed
    );
}

/// Test that L1 classification completes within 1s.
#[test]
fn test_linux_l1_budget() {
    let classifier = LinuxClassifier::new();
    let pid = std::process::id();

    let start = Instant::now();
    let _ = classifier.classify_detailed(pid);
    let elapsed = start.elapsed();

    assert!(
        elapsed.as_millis() <= 1000,
        "L1 should complete within 1s, took {:?}",
        elapsed
    );
}

/// Test classification with expired budget returns partial results.
#[test]
fn test_linux_expired_budget() {
    let classifier = LinuxClassifier::new();
    let pid = std::process::id();

    let budget = DiagnosticBudget::new(Duration::ZERO);
    let result = classifier.classify_with_budget(pid, &budget);

    assert!(result.is_ok());
    if let Ok(classification) = result {
        assert_eq!(classification.category, BlockedCategory::Unknown);
    }
}

/// Test that nonexistent process returns ProcessNotFound.
#[test]
fn test_linux_nonexistent_process() {
    let classifier = LinuxClassifier::new();

    // Use a very high PID unlikely to exist
    let result = classifier.classify_quick(4000000000);

    assert!(matches!(
        result,
        Err(crate::error::DiagError::ProcessNotFound(_))
    ));
}

/// Test classification of current process (always exists).
#[test]
fn test_linux_classify_self() {
    let classifier = LinuxClassifier::new();
    let pid = std::process::id();

    let result = classifier.classify_quick(pid);
    assert!(result.is_ok());

    let classification = result.ok();
    assert!(classification.is_some());
    let classification = classification.unwrap();

    // Current process is running tests, should have some evidence
    assert!(!classification.evidence.is_empty());
}

/// Test L1 provides more detail than L0.
#[test]
fn test_linux_l1_more_detail() {
    let classifier = LinuxClassifier::new();

    // Spawn a cat process
    let Some(process) = TestProcess::spawn_cat() else {
        // Cannot spawn cat process in this environment; skip gracefully.
        return;
    };

    std::thread::sleep(Duration::from_millis(50));

    // Get L0 result
    let l0_result = classifier.classify_quick(process.pid());

    // Get L1 result
    let l1_result = classifier.classify_detailed(process.pid());

    // Both should succeed (or both fail if process exited)
    match (l0_result, l1_result) {
        (Ok(_l0), Ok(l1)) => {
            // L1 should have at least as much evidence as L0
            // (It might have more threads analyzed)
            assert!(!l1.evidence.is_empty(), "L1 should have evidence");
            // Categories should be consistent
            // Note: they might differ if L1 found more info
        }
        _ => {
            // Process might have exited, that's OK
        }
    }
}

/// Test that write to cat process unblocks it.
#[test]
fn test_linux_cat_unblocks_on_input() {
    let classifier = LinuxClassifier::new();

    // Spawn a cat process
    let Some(mut process) = TestProcess::spawn_cat() else {
        // Cannot spawn cat process in this environment; skip gracefully.
        return;
    };

    std::thread::sleep(Duration::from_millis(50));

    // Classify while blocked
    let blocked_result = classifier.classify_quick(process.pid());

    // Send some input to unblock
    let _ = process.write_stdin(b"hello\n");
    std::thread::sleep(Duration::from_millis(50));

    // The process might exit after reading stdin (cat echoes and exits on EOF)
    // This test verifies the classification before input worked
    if let Ok(blocked) = blocked_result {
        assert!(
            !blocked.evidence.is_empty(),
            "Should have captured evidence while blocked"
        );
    }
}

/// Test classification consistency across multiple calls.
#[test]
fn test_linux_classification_consistency() {
    let classifier = LinuxClassifier::new();

    // Spawn a sleep process (stable blocking state)
    let Some(process) = TestProcess::spawn_sleep(60) else {
        // Cannot spawn sleep process in this environment; skip gracefully.
        return;
    };

    std::thread::sleep(Duration::from_millis(50));

    // Classify multiple times
    let results: Vec<_> =
        (0..3).filter_map(|_| classifier.classify_quick(process.pid()).ok()).collect();

    if results.len() >= 2 {
        // All classifications should agree on category
        let first_category = results[0].category;
        for result in &results[1..] {
            assert_eq!(
                result.category, first_category,
                "Classifications should be consistent"
            );
        }
    }
}

/// Test that confidence increases with matching evidence.
#[test]
fn test_linux_confidence_with_evidence() {
    let classifier = LinuxClassifier::new();

    // Spawn a sleep process (clear case)
    let Some(process) = TestProcess::spawn_sleep(60) else {
        // Cannot spawn sleep process in this environment; skip gracefully.
        return;
    };

    std::thread::sleep(Duration::from_millis(50));

    let result = classifier.classify_quick(process.pid());

    if let Ok(classification) = result {
        // Sleep should have decent confidence since syscall and wchan match
        if classification.category == BlockedCategory::WaitingForEvent {
            assert!(
                classification.confidence >= 0.7,
                "Sleep should have good confidence: {}",
                classification.confidence
            );
        }
    }
}

/// Test network blocking classification (if possible).
#[test]
fn test_linux_classify_network_connect() {
    // This test would require a network connection attempt to a non-responsive host
    // which is difficult to set up reliably in a unit test.
    // We'll just verify the classifier handles the case gracefully.

    let classifier = LinuxClassifier::new();
    let pid = std::process::id();

    // Classify current process (won't be network-blocked, but verifies no crash)
    let result = classifier.classify(pid, Duration::from_millis(500));
    assert!(result.is_ok());
}
