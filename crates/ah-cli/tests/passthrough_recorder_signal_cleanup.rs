// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

use std::fs::OpenOptions;
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn process_exists(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 probes process existence without delivering a signal.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn sigterm_stops_passthrough_recorder_and_pty_process_group() {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root");
    let log_dir = workspace.join("target/test-logs/ah-cli");
    std::fs::create_dir_all(&log_dir).expect("create recorder signal test log directory");
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time after UNIX epoch")
        .as_nanos();
    let log_path = log_dir.join(format!(
        "passthrough-recorder-signal-cleanup-{}-{timestamp}.log",
        std::process::id()
    ));
    let log_file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&log_path)
        .expect("create recorder signal test log");

    let temp = tempfile::TempDir::new().expect("create recorder signal fixture");
    let session_socket = temp.path().join("session.sock");
    let recording = temp.path().join("session.ahr");
    let grandchild_pid_file = temp.path().join("grandchild.pid");
    let mut recorder = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(["agent", "record", "--headless", "--passthrough"])
        .arg("--session-socket")
        .arg(&session_socket)
        .arg("--out-file")
        .arg(&recording)
        .arg("--env")
        .arg(format!(
            "AH_TEST_GRANDCHILD_PID_FILE={}",
            grandchild_pid_file.display()
        ))
        .arg("--")
        .args([
            "sh",
            "-c",
            "sleep 300 & echo $! > \"$AH_TEST_GRANDCHILD_PID_FILE\"; wait",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            log_file.try_clone().expect("clone recorder signal stdout log"),
        ))
        .stderr(Stdio::from(log_file))
        .spawn()
        .expect("spawn passthrough recorder signal fixture");
    let recorder_pid = recorder.id() as libc::pid_t;

    let startup_deadline = Instant::now() + Duration::from_secs(10);
    while !grandchild_pid_file.exists() {
        if let Some(status) = recorder.try_wait().expect("poll passthrough recorder startup") {
            panic!(
                "passthrough recorder exited before child PID publication: {status}; log={} ({} bytes)",
                log_path.display(),
                std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < startup_deadline,
            "passthrough recorder did not publish child PID; log={} ({} bytes)",
            log_path.display(),
            std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let grandchild_pid: libc::pid_t = std::fs::read_to_string(&grandchild_pid_file)
        .expect("read passthrough grandchild PID")
        .trim()
        .parse()
        .expect("parse passthrough grandchild PID");

    // SAFETY: recorder_pid identifies the child process spawned above.
    assert_eq!(unsafe { libc::kill(recorder_pid, libc::SIGTERM) }, 0);
    let shutdown_deadline = Instant::now() + Duration::from_secs(10);
    let recorder_status = loop {
        if let Some(status) = recorder.try_wait().expect("poll passthrough recorder shutdown") {
            break Some(status);
        }
        if Instant::now() >= shutdown_deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    let grandchild_deadline = Instant::now() + Duration::from_secs(3);
    while process_exists(grandchild_pid) && Instant::now() < grandchild_deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    let grandchild_exited = !process_exists(grandchild_pid);

    if recorder_status.is_none() {
        let _ = recorder.kill();
        let _ = recorder.wait();
    }
    if !grandchild_exited {
        // SAFETY: fail-safe cleanup for the dedicated fixture PID.
        unsafe {
            libc::kill(grandchild_pid, libc::SIGKILL);
        }
    }

    let mut log = OpenOptions::new()
        .append(true)
        .open(&log_path)
        .expect("reopen recorder signal test log");
    writeln!(
        log,
        "recorder_pid={recorder_pid}\ngrandchild_pid={grandchild_pid}\n\
         recorder_status={recorder_status:?}\ngrandchild_exited={grandchild_exited}"
    )
    .expect("append recorder signal test result");
    drop(log);

    assert!(
        recorder_status.is_some(),
        "SIGTERM did not stop passthrough recorder; log={} ({} bytes)",
        log_path.display(),
        std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
    );
    assert!(
        grandchild_exited,
        "SIGTERM left passthrough PTY process-group member alive; log={} ({} bytes)",
        log_path.display(),
        std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or_default()
    );
}
