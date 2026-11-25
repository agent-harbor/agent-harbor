// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real `ah` binary's `server hub-select`: exit status, stderr and the
//! absence of the command from `--help`. The in-crate tests cover the
//! decisions; this proves the wiring a systemd unit depends on (a refusal is a
//! non-zero exit with the message on stderr, nothing else is written).
//!
//! Nothing is mocked: the binary runs for real over a temporary directory
//! whose `mountinfo` file names the state directory as a mount point.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_ah(home: &Path, args: &[String]) -> Run {
    let out = home.join("stdout.txt");
    let err = home.join("stderr.txt");
    let status = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state-home"))
        .env_remove("AH_HUB_STATE_DIR")
        .stdin(Stdio::null())
        .stdout(fs::File::create(&out).unwrap())
        .stderr(fs::File::create(&err).unwrap())
        .status()
        .unwrap();
    Run {
        code: status.code(),
        stdout: fs::read_to_string(out).unwrap(),
        stderr: fs::read_to_string(err).unwrap(),
    }
}

struct Hub {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Hub {
    fn new(env: &str) -> Hub {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("state")).unwrap();
        fs::write(
            root.join("mountinfo"),
            format!(
                "100 1 8:16 / {} rw - ext4 /dev/vdb rw\n",
                root.join("state").display()
            ),
        )
        .unwrap();
        fs::write(root.join("hub-launcher.env"), env).unwrap();
        Hub { _tmp: tmp, root }
    }

    fn args(&self) -> Vec<String> {
        let p = |name: &str| self.root.join(name).display().to_string();
        [
            "server",
            "hub-select",
            "--launcher-env",
            &p("hub-launcher.env"),
            "--tls-env",
            &p("hub-tls.env"),
            "--state-dir",
            &p("state"),
            "--runtime-dir",
            &p("run"),
            "--mountinfo",
            &p("mountinfo"),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }
}

#[test]
fn a_valid_launcher_file_exits_zero_and_records_the_choice() {
    let hub = Hub::new("AH_PUBLIC_DOMAIN=hub.example.com\nAH_ACME_EMAIL=ops@example.com\n");
    let run = run_ah(&hub.root, &hub.args());
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run.stdout.contains("tls acme"), "{}", run.stdout);
    assert!(hub.root.join("state/config/hub-selection.toml").exists());
    assert!(hub.root.join("run/selection/tls-acme").exists());
}

#[test]
fn a_refusal_exits_non_zero_with_the_message_on_stderr_and_writes_nothing() {
    let hub = Hub::new("AH_TLS_MODE=acme\nAH_ACME_EMAIL=ops@example.com\n");
    let run = run_ah(&hub.root, &hub.args());
    assert!(
        matches!(run.code, Some(code) if code != 0),
        "{:?}",
        run.code
    );
    assert!(
        run.stderr.contains("AH_PUBLIC_DOMAIN"),
        "stderr: {}",
        run.stderr
    );
    assert!(run.stderr.contains("refused"), "stderr: {}", run.stderr);
    assert!(!hub.root.join("state/config").exists());
    assert_eq!(
        fs::read_dir(hub.root.join("run/selection")).unwrap().count(),
        1,
        "only the refusal marker"
    );
    assert!(hub.root.join("run/selection/refusal").exists());
}

#[test]
fn the_command_is_hidden_from_help() {
    let hub = Hub::new("");
    let run = run_ah(&hub.root, &["server".to_string(), "--help".to_string()]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(!run.stdout.contains("hub-select"), "{}", run.stdout);
    assert!(
        run.stdout.contains("bootstrap-token"),
        "sanity: help lists the visible commands"
    );
}

fn reset_args(hub: &Hub) -> Vec<String> {
    let mut args = hub.args();
    args.push("--reset".to_string());
    args
}

#[test]
fn reset_removes_the_record_and_the_next_run_selects_again() {
    let hub = Hub::new("");
    assert_eq!(run_ah(&hub.root, &hub.args()).code, Some(0));
    let record = hub.root.join("state/config/hub-selection.toml");
    assert!(record.exists());

    let run = run_ah(&hub.root, &reset_args(&hub));
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run.stdout.contains("removed"), "{}", run.stdout);
    assert!(!record.exists());

    // The launcher file changes on purpose; the new run honours it.
    fs::write(
        hub.root.join("hub-launcher.env"),
        "AH_PUBLIC_DOMAIN=hub.example.com\nAH_ACME_EMAIL=ops@example.com\n",
    )
    .unwrap();
    let run = run_ah(&hub.root, &hub.args());
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(run.stdout.contains("tls acme"), "{}", run.stdout);
}

#[test]
fn reset_exits_non_zero_while_the_hub_runs_and_keeps_the_record() {
    let hub = Hub::new("");
    assert_eq!(run_ah(&hub.root, &hub.args()).code, Some(0));
    // A real live process stands for the hub: a sleeping child.
    let mut hub_process = Command::new("sleep").arg("60").spawn().unwrap();
    fs::write(
        hub.root.join("state/server.pid"),
        format!(
            r#"{{"pid":{},"version":"0","started_at":"x","control_sock":"/tmp/x"}}"#,
            hub_process.id()
        ),
    )
    .unwrap();

    let run = run_ah(&hub.root, &reset_args(&hub));
    let _ = hub_process.kill();
    let _ = hub_process.wait();

    assert!(
        matches!(run.code, Some(code) if code != 0),
        "{:?}",
        run.code
    );
    assert!(run.stderr.contains("running"), "stderr: {}", run.stderr);
    assert!(hub.root.join("state/config/hub-selection.toml").exists());
}
