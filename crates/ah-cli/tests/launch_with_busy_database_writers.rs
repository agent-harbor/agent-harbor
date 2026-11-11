// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(target_os = "linux")]

//! A foreground `ah claude` launch starts its agent while several other
//! processes hold write transactions on the daemon database
//! (`specs/Agent-Notification-Channel.md` § "The daemon is the single writer",
//! issue `2026-11-07-a-launch-waits-on-daemon-sqlite-for-the-notification-store`).
//!
//! On 2026-11-07 an `ai --ah-lite claude --resume` on a fleet host hung for
//! minutes with every thread in `futex_do_wait` while the daemon logged
//! `(code: 5) database is locked`: eight long-running `ah` processes of four
//! builds held `daemon.sqlite`, and the launch's own writes (its session row,
//! its status, its notifications) each waited out the pool's 60 s
//! `busy_timeout` behind them.
//!
//! The holders here are real processes of their own (a Python `sqlite3` loop,
//! the only SQLite client every dev shell has), each taking `BEGIN IMMEDIATE` on
//! the launch's database, holding it for seconds and committing, in turn, so the
//! file's one write lock is held almost all the time, as it was on the host.
//! The launch is the production `ah claude` on a private tmux server with a
//! deterministic stand-in agent (`common/launch_fixture.rs`); nothing in the
//! launch path is faked.
//!
//! The launch must start its agent inside [`AGENT_START_BUDGET`], and say on the
//! terminal and in its log which write it skipped and why. Before the writes
//! were bounded it started after minutes, or not within the budget at all.

use std::io::Write as _;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/private_tmux.rs"]
mod private_tmux;

#[path = "common/private_daemon.rs"]
mod private_daemon;

#[path = "common/launch_fixture.rs"]
mod launch_fixture;
use launch_fixture::LaunchEnv;

const SUITE: &str = "launch-busy-database-writers";

/// How long the launch may take to start the agent while the file's write lock
/// is contended. Each skipped write costs the launch's bound (5 s); the budget
/// holds the several waits one launch makes with room to spare, and is far
/// below the minutes the fleet saw.
const AGENT_START_BUDGET: Duration = Duration::from_secs(60);

/// How many holder processes contend for the write lock.
const HOLDERS: usize = 4;

/// How long a holder keeps the write lock each time it gets it.
const HOLD_SECONDS: u32 = 15;

/// A process that does what a long-running `ah` viewer of an older build does
/// to the daemon database: take the write lock, keep it, release it, again.
fn spawn_holder(database: &std::path::Path) -> Child {
    // `-I`: isolated mode, so nothing in the working directory is imported.
    const PROGRAM: &str = r#"
import sqlite3, sys, time
path, hold = sys.argv[1], float(sys.argv[2])
connection = sqlite3.connect(path, timeout=120, isolation_level=None)
while True:
    connection.execute("BEGIN IMMEDIATE")
    time.sleep(hold)
    connection.execute("COMMIT")
    time.sleep(0.05)
"#;
    Command::new("python3")
        .args(["-I", "-c", PROGRAM])
        .arg(database)
        .arg(HOLD_SECONDS.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a write-lock holder (python3)")
}

/// The holders are children of the test, killed by handle when it ends.
struct Holders(Vec<Child>);

impl Drop for Holders {
    fn drop(&mut self) {
        for holder in &mut self.0 {
            let _ = holder.kill();
            let _ = holder.wait();
        }
    }
}

#[test]
fn launch_starts_the_agent_while_viewers_hold_the_databases_write_lock() {
    let mut log = FailureLog::new(SUITE, "busy-writers");
    let mut env = LaunchEnv::new();
    // The fleet launches found the host's daemon running and healthy: start
    // this test's own daemon first, so only the launch's own waits are under
    // test.
    env.warm_up_daemon(&mut log);
    assert!(env.database.exists(), "the daemon created its database");

    let holders = Holders((0..HOLDERS).map(|_| spawn_holder(&env.database)).collect());
    // Let them take the lock before the launch starts.
    std::thread::sleep(Duration::from_secs(2));
    log.note(&format!(
        "{} holders contend for the write lock",
        holders.0.len()
    ));

    let elapsed = env.launch_and_wait(&mut log, "busy-writers", AGENT_START_BUDGET);
    let _ = std::io::stdout().flush();
    assert!(
        elapsed.is_some(),
        "the agent did not start within {AGENT_START_BUDGET:?} while {HOLDERS} processes held \
         the daemon database's write lock (see {})",
        log.path().display()
    );
    // The skipped write is named on the terminal (the launch's stderr).
    assert!(
        env.launch_stderr().contains("daemon.sqlite")
            && env.launch_stderr().contains("write-locked"),
        "the terminal does not name the locked database (see {})",
        log.path().display()
    );
    drop(holders);
}
