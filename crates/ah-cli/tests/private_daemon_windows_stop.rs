// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows: `PrivateDaemon`'s stop (`common/private_daemon.rs`) terminates a
//! daemon and the processes it started through handles it holds, and leaves
//! alone every process it cannot prove is one of them.
//!
//! - `the_stop_spares_a_process_whose_parent_pid_was_reused`: the tree walk
//!   (`terminate_windows_tree`) terminates a stand-in daemon and the child it
//!   started, and spares a decoy whose recorded parent pid names the stand-in
//!   but which was created before it: the shape of a process whose parent's
//!   pid Windows has since given to the daemon.
//! - `a_process_created_at_its_parents_instant_is_not_its_child`: the
//!   creation-time rule is strict, at the 100 ns resolution of
//!   `GetProcessTimes`.
//! - `the_stop_acts_only_on_the_namespaces_own_daemon`: a pid file naming a
//!   process without the namespace's exact `AH_HOME` in its environment stops
//!   nothing; one naming a process with it stops that process.
//!
//! # Mocks
//!
//! Every process is this test's own: `ping` sleepers and a `cmd.exe` that
//! starts one, standing in for the daemon and a child of it. One seam:
//! Windows cannot be made to reuse a pid on demand, so the decoy's parent is
//! stated in the process table the walk reads. Every other entry of that
//! table is the system's, and the walk only ever opens processes that table
//! names as children of the stand-in, which are this test's.

#![cfg(windows)]

#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use private_daemon::{
    PinnedProcess, PrivateDaemon, created_after_parent, running_processes_with_parents,
    terminate_windows_tree,
};

/// A process of this test's own that runs for two minutes unless stopped.
fn sleeper() -> Child {
    Command::new("ping")
        .args(["-n", "120", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a ping sleeper")
}

/// Kill and reap `child` if it is still running.
fn reap(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// The children `parent` has started, as the system reports them, within
/// ten seconds.
fn children_of(parent: u32) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let children: Vec<u32> = running_processes_with_parents()
            .into_iter()
            .filter(|&(_, recorded)| recorded == parent)
            .map(|(pid, _)| pid)
            .collect();
        if !children.is_empty() || Instant::now() >= deadline {
            return children;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// @tag cli
/// @tag windows
#[test]
fn the_stop_spares_a_process_whose_parent_pid_was_reused() {
    let mut decoy = sleeper();
    // Creation times are strictly ordered at 100 ns, but the clock they are
    // read from may advance more coarsely.
    std::thread::sleep(Duration::from_millis(100));
    let mut stand_in = Command::new("cmd.exe")
        .args(["/d", "/c", "ping -n 120 127.0.0.1 >nul"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the stand-in daemon");
    let (decoy_pid, root_pid) = (decoy.id(), stand_in.id());

    let children: Vec<PinnedProcess> =
        children_of(root_pid).into_iter().filter_map(PinnedProcess::open).collect();
    let watched_decoy = PinnedProcess::open(decoy_pid).expect("open the decoy");
    let root = PinnedProcess::open(root_pid).expect("open the stand-in");
    assert!(
        !children.is_empty(),
        "the stand-in started no child within ten seconds"
    );
    assert!(
        watched_decoy.created() < root.created(),
        "fixture: the decoy must be older than the stand-in ({} >= {})",
        watched_decoy.created(),
        root.created()
    );

    // The system's table, but with the decoy recorded as the stand-in's
    // child, as it would be had its own parent's pid passed to the stand-in.
    let table = move || {
        let mut table = running_processes_with_parents();
        table.retain(|&(pid, _)| pid != decoy_pid);
        table.push((decoy_pid, root_pid));
        table
    };
    terminate_windows_tree(root, &table);

    let stand_in_exited = stand_in.try_wait().expect("poll the stand-in").is_some();
    let children_exited = children.iter().all(PinnedProcess::has_exited);
    let decoy_running = decoy.try_wait().expect("poll the decoy").is_none();
    for child in &children {
        if !child.has_exited() {
            let _ = Command::new("taskkill")
                .args(["/F", "/PID", &child.pid().to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    reap(&mut stand_in);
    reap(&mut decoy);
    assert!(stand_in_exited, "the stand-in daemon was not terminated");
    assert!(
        children_exited,
        "a child of the stand-in was not terminated"
    );
    assert!(
        decoy_running,
        "the decoy, created before the stand-in, was terminated as its child"
    );
}

/// @tag cli
/// @tag windows
#[test]
fn a_process_created_at_its_parents_instant_is_not_its_child() {
    let parent = 133_000_000_000_000_000_u64;
    assert!(created_after_parent(parent + 1, parent));
    assert!(!created_after_parent(parent, parent));
    assert!(!created_after_parent(parent - 1, parent));
}

/// @tag cli
/// @tag windows
#[test]
fn the_stop_acts_only_on_the_namespaces_own_daemon() {
    let root = tempfile::tempdir().expect("namespace root");
    let home = root.path().join("ah-home");
    std::fs::create_dir_all(&home).expect("namespace home");
    let namespace = PrivateDaemon::new(&home);

    // A process of another namespace (an `AH_HOME` that only starts with
    // this one's), and one with no `AH_HOME`: left alone.
    let mut foreign = Command::new("ping")
        .args(["-n", "120", "127.0.0.1"])
        .env("AH_HOME", format!("{}-other", home.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a foreign sleeper");
    let mut plain = sleeper();
    for other in [&mut foreign, &mut plain] {
        std::fs::write(namespace.pid_file(), other.id().to_string()).expect("pid file");
        namespace.stop();
        let running = other.try_wait().expect("poll").is_none();
        assert!(
            running,
            "the stop terminated a process of no namespace of its"
        );
    }
    reap(&mut foreign);
    reap(&mut plain);

    // The namespace's own: stopped.
    let mut own = Command::new("ping")
        .args(["-n", "120", "127.0.0.1"])
        .env("AH_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the namespace's sleeper");
    std::fs::write(namespace.pid_file(), own.id().to_string()).expect("pid file");
    namespace.stop();
    let exited = own.try_wait().expect("poll").is_some();
    reap(&mut own);
    assert!(exited, "the stop left the namespace's own daemon running");
    std::fs::remove_file(namespace.pid_file()).expect("remove the pid file");
}
