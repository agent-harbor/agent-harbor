// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server set-password` names the server it sets the password for, and
//! refuses to write a hash nothing reads (`specs/CLI/server.md` SETPW-AREQ1).
//!
//! The defect (the operator's report of 2026-11-05): run on a workstation, the
//! command wrote the hash into that workstation's own state, which no hub
//! reads, and said nothing about it; the hub then refused every sign-in.
//!
//! # Mocks
//!
//! None: the real `ah` binary, a real server started in a [`PrivateDaemon`]
//! namespace of the test's own (never the developer's or the suite's), and the
//! real password file. The passwords are invented.

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::read_pid_file_opt;
use ah_rest_server::webui_password::{PASSWORD_FILE_NAME, WebuiPasswordStore};
use private_daemon::PrivateDaemon;

const PASSWORD: &str = "an-invented-webui-password";
const READY_WITHIN: Duration = Duration::from_secs(150);

/// A short namespace root under `/tmp`: the control socket must fit `SUN_LEN`.
fn namespace_root() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("ah-spw-").tempdir_in("/tmp").expect("tempdir")
}

/// Scratch home directories, so nothing resolves into the developer's home.
fn isolate_home(command: &mut Command, root: &Path) {
    for dir in [
        "h",
        "xdg-config",
        "xdg-state",
        "xdg-data",
        "xdg-cache",
        "run",
    ] {
        std::fs::create_dir_all(root.join(dir)).expect("create a home directory");
    }
    command
        .env("HOME", root.join("h"))
        .env("XDG_CONFIG_HOME", root.join("xdg-config"))
        .env("XDG_STATE_HOME", root.join("xdg-state"))
        .env("XDG_DATA_HOME", root.join("xdg-data"))
        .env("XDG_CACHE_HOME", root.join("xdg-cache"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env_remove("TMUX");
}

fn run_with_stdin(mut command: Command, stdin: &str) -> Output {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn ah");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for ah")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// Every password file under `root`.
fn password_files(root: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().is_some_and(|name| name == PASSWORD_FILE_NAME) {
                found.push(path);
            }
        }
    }
    found
}

#[test]
fn set_password_without_a_hub_refuses() {
    let root = namespace_root();
    let mut command = Command::new(private_daemon::ah_binary());
    isolate_home(&mut command, root.path());
    for key in [
        "AH_HOME",
        "AH_DAEMON_DB_PATH",
        "AH_DAEMON_PID_FILE",
        "AH_DAEMON_CONTROL_SOCK",
        "AH_SOCKET_DIR",
    ] {
        command.env_remove(key);
    }
    command.current_dir(root.path()).args(["server", "set-password"]);
    let output = run_with_stdin(command, &format!("{PASSWORD}\n"));
    let stderr = text(&output.stderr);
    assert!(!output.status.success(), "it refuses: {stderr}");
    assert!(stderr.contains("would be read by nothing"), "{stderr}");
    assert!(
        stderr.contains("--server <name>"),
        "it names the way to the hub: {stderr}"
    );
    assert!(
        password_files(root.path()).is_empty(),
        "nothing was written"
    );
}

#[test]
fn set_password_targets_the_running_hub() {
    let root = namespace_root();
    let daemon = PrivateDaemon::new(root.path());

    // A real server of this namespace's own.
    let mut start = Command::new(private_daemon::ah_binary());
    daemon.configure(&mut start);
    isolate_home(&mut start, daemon.home());
    start
        .args(["server", "start", "--no-access-point-loop"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut server = start.spawn().expect("start the server");
    let deadline = Instant::now() + READY_WITHIN;
    let pid = loop {
        if let Ok(Some(record)) = read_pid_file_opt(&daemon.pid_file()) {
            if record.rest.is_some() {
                break record.pid;
            }
        }
        assert!(
            server.try_wait().ok().flatten().is_none(),
            "the server exited; see {}",
            daemon.log_file().display()
        );
        assert!(Instant::now() < deadline, "the server did not start");
        std::thread::sleep(Duration::from_millis(100));
    };

    let mut command = Command::new(private_daemon::ah_binary());
    daemon.configure(&mut command);
    isolate_home(&mut command, daemon.home());
    command.current_dir(daemon.home()).args(["server", "set-password"]);
    let output = run_with_stdin(command, &format!("{PASSWORD}\n"));
    let (stdout, stderr) = (text(&output.stdout), text(&output.stderr));
    let _ = server.kill();
    let _ = server.wait();
    assert!(
        output.status.success(),
        "stdout: {stdout}\nstderr: {stderr}"
    );

    assert!(
        stdout.contains(&format!("running on this computer (pid {pid}")),
        "it names the running server, before and after: {stdout}"
    );
    assert_eq!(stdout.matches(&format!("pid {pid}")).count(), 2, "{stdout}");
    assert!(
        stderr.contains("never asks for this password"),
        "a server without REST authentication is called out: {stderr}"
    );
    let file = daemon.home().join(PASSWORD_FILE_NAME);
    assert_eq!(password_files(daemon.home()), vec![file.clone()]);
    assert!(WebuiPasswordStore::new(Some(file)).verify(PASSWORD));
}
