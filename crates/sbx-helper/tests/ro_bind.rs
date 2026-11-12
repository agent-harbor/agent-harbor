// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `sbx-helper --ro-bind SRC DEST`, end to end through the binary.
//!
//! The safety-prompt test harness (`specs/Agent-Safety-Prompts.md` §
//! Testing, layer 4) launches the agent under `sbx-helper --static-mode` and
//! binds recording stubs read-only over `/usr/bin/rm` and friends, so an
//! absolute `/bin/rm` inside the sandbox is as inert as a `PATH` lookup.
//! These tests pin the two properties it relies on: the bind replaces what
//! the workload sees and cannot be written through, and a bind that cannot be
//! attached aborts the launch before the workload runs.
//!
//! Every path touched is inside a directory the test created.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Directory for this run's command logs (kept after the test so a failure
/// can be inspected; never printed inline).
fn log_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sbx-helper-ro-bind-logs");
    std::fs::create_dir_all(&dir).expect("create log dir");
    dir
}

/// Write the full output of a helper run to a unique log file and return it.
fn write_log(test: &str, output: &Output) -> PathBuf {
    let path = log_dir().join(format!("{test}-{}.log", std::process::id()));
    let body = format!(
        "status: {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&path, body).expect("write log");
    path
}

fn log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    format!("full log: {} ({size} bytes)", path.display())
}

/// A scratch tree outside `/tmp` (the sandbox replaces `/tmp`), canonical so
/// it can be a bind target as given.
struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Scratch {
    fn new(prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical scratch");
        Self { _dir: dir, root }
    }
}

fn sbx_helper(workspace: &Path, ro_binds: &[(&Path, &Path)], script: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sbx-helper"));
    command
        .arg("--static-mode")
        .arg("--rw-dir")
        .arg(workspace)
        .arg("-C")
        .arg(workspace);
    for (source, target) in ro_binds {
        command.arg("--ro-bind").arg(source).arg(target);
    }
    command.arg("--").arg("/bin/sh").arg("-c").arg(script);
    command
}

/// The bind shows the stub at both targets, neither can be written (one lies
/// inside the writable `--rw-dir`), the rest of the workspace stays writable,
/// and the host files behind the binds are unchanged.
#[test]
fn ro_bind_replaces_files_and_stays_read_only() {
    let scratch = Scratch::new("sbx-ro-bind-");
    let workspace = scratch.root.join("ws");
    let outside = scratch.root.join("outside");
    std::fs::create_dir_all(&workspace).expect("workspace");
    std::fs::create_dir_all(&outside).expect("outside");
    let stub = scratch.root.join("stub");
    std::fs::write(&stub, "STUB\n").expect("stub");
    let outside_tool = outside.join("tool");
    let inner_tool = workspace.join("inner-tool");
    for real in [&outside_tool, &inner_tool] {
        std::fs::write(real, "REAL\n").expect("real file");
    }
    let report = workspace.join("report.txt");
    let script = format!(
        r#"probe() {{ if ( printf x > "$2" ) 2>/dev/null; then echo "$1=allowed"; else echo "$1=denied"; fi >> {report}; }}
echo "outside_content=$(cat {outside_tool})" >> {report}
echo "inner_content=$(cat {inner_tool})" >> {report}
probe outside_write {outside_tool}
probe inner_write {inner_tool}
probe workspace_write {workspace}/plain
"#,
        report = report.display(),
        outside_tool = outside_tool.display(),
        inner_tool = inner_tool.display(),
        workspace = workspace.display(),
    );

    let output = sbx_helper(
        &workspace,
        &[(&stub, &outside_tool), (&stub, &inner_tool)],
        &script,
    )
    .reliable_output()
    .expect("run sbx-helper");
    let log = write_log("ro_bind_replaces_files", &output);
    assert!(
        output.status.success(),
        "sbx-helper failed; {}",
        log_hint(&log)
    );

    let report = std::fs::read_to_string(&report).unwrap_or_default();
    for (key, want) in [
        ("outside_content", "STUB"),
        ("inner_content", "STUB"),
        ("outside_write", "denied"),
        ("inner_write", "denied"),
        ("workspace_write", "allowed"),
    ] {
        let got = report.lines().find_map(|l| l.strip_prefix(&format!("{key}=")));
        assert_eq!(
            got,
            Some(want),
            "{key}; report:\n{report}\n{}",
            log_hint(&log)
        );
    }
    for (path, want) in [
        (&outside_tool, "REAL\n"),
        (&inner_tool, "REAL\n"),
        (&stub, "STUB\n"),
    ] {
        assert_eq!(
            std::fs::read_to_string(path).expect("read host file"),
            want,
            "{} changed on the host; {}",
            path.display(),
            log_hint(&log)
        );
    }
}

/// A bind over a target that does not exist, or one reached through a
/// symbolic link, makes the helper exit non-zero without running the
/// workload and without creating the target on the host.
#[test]
fn ro_bind_that_cannot_attach_aborts_the_launch() {
    let scratch = Scratch::new("sbx-ro-bind-refuse-");
    let workspace = scratch.root.join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let stub = scratch.root.join("stub");
    std::fs::write(&stub, "STUB\n").expect("stub");
    let real = scratch.root.join("real");
    std::fs::write(&real, "REAL\n").expect("real");
    let link = scratch.root.join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let absent = scratch.root.join("absent");
    let ran = workspace.join("ran");

    for (label, target) in [("missing target", &absent), ("symlinked target", &link)] {
        let output = sbx_helper(
            &workspace,
            &[(&stub, target)],
            &format!("echo ran > {}", ran.display()),
        )
        .reliable_output()
        .expect("run sbx-helper");
        let log = write_log(
            &format!("ro_bind_refuses-{}", label.replace(' ', "-")),
            &output,
        );
        assert!(
            !output.status.success(),
            "{label}: launch not refused; {}",
            log_hint(&log)
        );
        assert!(
            !ran.exists(),
            "{label}: the workload ran; {}",
            log_hint(&log)
        );
        assert!(
            !absent.exists(),
            "{label}: a mountpoint was created; {}",
            log_hint(&log)
        );
        assert_eq!(
            std::fs::read_to_string(&real).expect("real"),
            "REAL\n",
            "{label}"
        );
    }
}
