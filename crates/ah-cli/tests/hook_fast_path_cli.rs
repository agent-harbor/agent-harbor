// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RA-M2 (`specs/Auto-Daemonization.md` § "Work that runs once per host",
//! R5): a short-lived `ah` costs only what it does.
//!
//! The real `ah` binary, in a scratch home, against a real recorder IPC server
//! on a temporary socket. Nothing is mocked: what is observed is what the
//! command leaves on its stderr and in the lease directory, and what reaches
//! the socket. Two observations stand for "loaded the configuration" and
//! "swept the leases", and each is shown to fire on the ordinary path in the
//! same world:
//!
//! - An invalid configuration file is not fatal: loading it prints a
//!   `configuration_layer_invalid` warning on stderr and goes on. So a
//!   command that prints no such warning did not load the configuration.
//! - A sweep that looked at every lease stamps the lease directory
//!   (`.last-sweep`), so a stamp that appears, or changes its modification
//!   time, is a sweep. The leases are live sessions' (their owner is this
//!   test), which a sweep reads and leaves alone: a crashed session's lease
//!   would add a scan of every process on the host for its session tag, which
//!   on a busy host does not fit the 250 ms startup budget and would make the
//!   observation depend on the host's load.
//!
//! @tag integration

#![cfg(unix)]

#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, SystemTime};

use ah_background_proc::{ProcessIdentity, SessionLease};
use ah_process_output::ReliableWaitWithOutput as _;

/// What loading an invalid configuration layer prints.
const CONFIG_LOADED: &str = "configuration_layer_invalid";

/// The stamp a complete sweep leaves (`ah_background_proc::lease`).
const SWEEP_STAMP: &str = ".last-sweep";

fn ah() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// The test's own log file: every `ah` it runs, with its status and output.
/// Failures name it rather than print the output inline.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-hook-fast-path-{test}-{}.log",
            std::process::id()
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, args: &[&str], output: &Output) {
        let _ = writeln!(
            self.file,
            "$ ah {}\nstatus: {}\nstdout: {}\nstderr: {}\n",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Where to look, for a failure message.
    fn see(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        format!("see {} ({size} bytes)", self.path.display())
    }
}

/// The lease directory of the world's `AH_HOME`
/// (`ah_background_proc::lease::default_lease_dir`).
fn lease_dir(world: &scratch_home::ScratchWorld) -> PathBuf {
    world.ah_home().join("run").join("leases")
}

/// A live session's lease: its owner is this test process.
fn write_live_lease(dir: &Path, session_id: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("lease directory");
    let owner = ProcessIdentity::current().expect("own identity");
    let path = dir.join(format!("{session_id}.json"));
    std::fs::write(
        &path,
        serde_json::to_vec(&SessionLease::new(session_id, owner)).expect("serialize"),
    )
    .expect("write the lease");
    path
}

/// When the lease directory was last completely swept, if ever.
fn stamp_time(dir: &Path) -> Option<SystemTime> {
    std::fs::metadata(dir.join(SWEEP_STAMP)).and_then(|meta| meta.modified()).ok()
}

/// `ah args…` in the world, with no recorder socket unless `envs` names one,
/// and the fast path left at its default.
fn command(world: &scratch_home::ScratchWorld, args: &[&str], envs: &[(&str, &Path)]) -> Command {
    let mut command: Command = world.command(ah());
    command
        .args(args)
        .env_remove("AH_RECORDER_IPC_SOCKET")
        .env_remove(ah_cli::hook_fast_path::FAST_PATH_ENV);
    for (key, value) in envs {
        command.env(key, value);
    }
    command
}

/// Run `ah args…` with `input` on stdin, bounded, and record it in `log`.
fn run(
    world: &scratch_home::ScratchWorld,
    log: &mut TestLog,
    args: &[&str],
    envs: &[(&str, &Path)],
    input: &[u8],
) -> Output {
    let mut child = command(world, args, envs)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(input);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while child.try_wait().expect("wait").is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.reliable_wait_with_output().expect("output");
    log.record(args, &output);
    output
}

/// What a recorder heard.
#[derive(Debug, PartialEq, Eq)]
enum Heard {
    CacheReport { warm: bool },
    SessionReport,
    Activity { awaiting_input: bool },
}

/// A real recorder IPC server on `socket`, on its own runtime thread, that
/// answers every message and reports what it heard.
fn recorder(socket: PathBuf) -> std::sync::mpsc::Receiver<Heard> {
    let (heard_tx, heard) = std::sync::mpsc::channel();
    let (ready_tx, ready) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async move {
            let (_server, mut commands) = ah_recorder::ipc::IpcServer::start(
                ah_recorder::ipc::IpcServerConfig {
                    socket_path: socket,
                    daemon_spawner: None,
                },
                Arc::new(AtomicU64::new(0)),
            )
            .await
            .expect("start the recorder IPC server");
            let _ = ready_tx.send(());
            while let Some(command) = commands.recv().await {
                use ah_recorder::ipc::{IpcCommand, Response};
                let (heard, response_tx) = match command {
                    IpcCommand::CacheReport {
                        report,
                        response_tx,
                    } => (Heard::CacheReport { warm: report.warm }, response_tx),
                    IpcCommand::AgentSessionReport { response_tx, .. } => {
                        (Heard::SessionReport, response_tx)
                    }
                    IpcCommand::Activity {
                        awaiting_input,
                        response_tx,
                    } => (Heard::Activity { awaiting_input }, response_tx),
                    other => panic!("unexpected recorder message: {other:?}"),
                };
                let _ = heard_tx.send(heard);
                let _ = response_tx.send(Response::success(0, 0, 0));
            }
        });
    });
    ready.recv_timeout(Duration::from_secs(10)).expect("the recorder started");
    heard
}

/// One fast-path command line, what it is given and what it must answer.
struct Hook<'a> {
    args: &'a [&'a str],
    envs: &'a [(&'a str, &'a Path)],
    input: &'a [u8],
    stdout: &'a str,
    heard: Vec<Heard>,
}

/// RA-M2: with 200 lease files present and an unreadable configuration file,
/// `ah agent status-line` (and the other recorder-only hooks) answer from the
/// recorder socket, load no configuration and sweep no lease.
///
/// @spec specs/Auto-Daemonization.md#work-that-runs-once-per-host
#[test]
fn status_line_reads_no_config_and_no_lease() {
    let mut log = TestLog::new("status_line_reads_no_config_and_no_lease");
    let world = scratch_home::ScratchWorld::new("ahfp").expect("scratch world");
    // `AH_HOME/config.toml` is the user layer when `AH_HOME` is set.
    std::fs::write(
        world.ah_home().join("config.toml"),
        b"this = = is not [ toml\n",
    )
    .expect("write the invalid configuration");
    let dir = lease_dir(&world);
    for n in 0..200 {
        write_live_lease(&dir, &format!("ses_live_{n:03}"));
    }
    let socket = world.path().join("r.sock");
    let heard = recorder(socket.clone());
    let socket_arg = socket.to_str().expect("utf-8 socket path");
    let with_socket = [("AH_RECORDER_IPC_SOCKET", socket.as_path())];

    let hooks = [
        Hook {
            args: &["agent", "status-line"],
            envs: &with_socket,
            input: br#"{"session_id":"abc","prompt_cache":{"warm":true,"ttl":"5m"}}"#,
            stdout: "",
            heard: vec![Heard::CacheReport { warm: true }, Heard::SessionReport],
        },
        Hook {
            args: &["agent", "turn-boundary", "ended", "--ack", "json"],
            envs: &with_socket,
            input: b"{}",
            stdout: "{}\n",
            heard: vec![Heard::Activity {
                awaiting_input: true,
            }],
        },
        Hook {
            args: &[
                "agent",
                "fs",
                "snapshot",
                "--recorder-socket",
                socket_arg,
                "--activity",
                "resumed",
            ],
            envs: &[],
            input: b"",
            stdout: "",
            heard: vec![Heard::Activity {
                awaiting_input: false,
            }],
        },
    ];
    for Hook {
        args,
        envs,
        input,
        stdout,
        heard: expected,
    } in hooks
    {
        let output = run(&world, &mut log, args, envs, input);
        assert!(output.status.success(), "ah {args:?} failed; {}", log.see());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            stdout,
            "{}",
            log.see()
        );
        for message in expected {
            assert_eq!(
                heard.recv_timeout(Duration::from_secs(5)).ok(),
                Some(message),
                "ah {args:?} answered from the recorder socket; {}",
                log.see()
            );
        }
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains(CONFIG_LOADED),
            "ah {args:?} loaded the configuration; {}",
            log.see()
        );
        assert_eq!(
            stamp_time(&dir),
            None,
            "ah {args:?} swept the leases; {}",
            log.see()
        );
    }

    // The control, in the same world: an argv just outside the fast path
    // (`--label`) loads the configuration and sweeps.
    let ordinary = [
        "agent",
        "fs",
        "snapshot",
        "--activity",
        "resumed",
        "--label",
        "x",
    ];
    let output = run(&world, &mut log, &ordinary, &[], b"");
    assert!(output.status.success(), "{}", log.see());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains(CONFIG_LOADED),
        "the ordinary path loads the configuration; {}",
        log.see()
    );
    assert!(
        stamp_time(&dir).is_some(),
        "the ordinary path sweeps the leases; {}",
        log.see()
    );
}

/// RA-M2: 50 `ah` invocations within one interval, with no daemon, run the
/// lease sweep once.
///
/// @spec specs/Auto-Daemonization.md#work-that-runs-once-per-host
#[test]
fn lease_sweep_runs_once_per_interval() {
    let mut log = TestLog::new("lease_sweep_runs_once_per_interval");
    let world = scratch_home::ScratchWorld::new("ahls").expect("scratch world");
    let dir = lease_dir(&world);
    write_live_lease(&dir, "ses_live");
    // An ordinary command with nothing to do: no socket to report to.
    let ordinary = [
        "agent",
        "fs",
        "snapshot",
        "--activity",
        "resumed",
        "--label",
        "x",
    ];

    let output = run(&world, &mut log, &ordinary, &[], b"");
    assert!(output.status.success(), "{}", log.see());
    let first = stamp_time(&dir).unwrap_or_else(|| panic!("the first ah swept; {}", log.see()));

    // The 49 after it, started together, within the interval.
    let children: Vec<_> = (0..49)
        .map(|_| {
            command(&world, &ordinary, &[])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn ah")
        })
        .collect();
    for child in children {
        let output = child.reliable_wait_with_output().expect("wait");
        log.record(&ordinary, &output);
        assert!(output.status.success(), "{}", log.see());
    }
    assert_eq!(
        stamp_time(&dir),
        Some(first),
        "none of the 49 after it swept within the interval; {}",
        log.see()
    );

    // The first ah after the interval sweeps again.
    let aged = SystemTime::now() - ah_background_proc::SWEEP_INTERVAL - Duration::from_secs(1);
    std::fs::File::options()
        .write(true)
        .open(dir.join(SWEEP_STAMP))
        .and_then(|file| file.set_modified(aged))
        .expect("age the stamp");
    let output = run(&world, &mut log, &ordinary, &[], b"");
    assert!(output.status.success(), "{}", log.see());
    assert!(
        stamp_time(&dir).is_some_and(|stamped| stamped > aged),
        "the first ah after the interval swept; {}",
        log.see()
    );
}
