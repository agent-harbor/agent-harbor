// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The interpose daemon serves its persistent store through a FUSE branch
//! view as well, from the same core, so the sandbox can bind the branch view
//! over the workspace (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`
//! § The interpose transport, item 2). The real daemon binary, a real FUSE
//! mount and a real store; no mocks.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const DEFAULT_BRANCH: &str = "0000000000000000";

fn fuse_available() -> bool {
    Path::new("/dev/fuse").exists()
        && [
            "/run/wrappers/bin/fusermount3",
            "/usr/bin/fusermount3",
            "/bin/fusermount3",
        ]
        .iter()
        .any(|p| Path::new(p).exists())
}

fn is_mounted(mount_point: &Path) -> bool {
    let target = mount_point.to_string_lossy();
    fs::read_to_string("/proc/self/mounts")
        .unwrap_or_default()
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(target.as_ref()))
}

struct Daemon {
    child: Option<Child>,
    view: PathBuf,
}

impl Daemon {
    fn start(root: &Path, workspace: &Path, store: &Path, name: &str) -> Self {
        let view = root.join(name);
        fs::create_dir_all(&view).unwrap();
        let log = fs::File::create(root.join(format!("{name}.log"))).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_agentharborfs-daemon"))
            .arg(root.join(format!("{name}.sock")))
            .arg("--lower-dir")
            .arg(workspace)
            .arg("--backstore-mode")
            .arg("Persistent")
            .arg("--backstore-root")
            .arg(store)
            .arg("--branch-view")
            .arg(&view)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .expect("spawn agentharborfs-daemon");
        let mut daemon = Self {
            child: Some(child),
            view,
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while !is_mounted(&daemon.view) {
            if let Some(status) = daemon.child.as_mut().unwrap().try_wait().unwrap() {
                panic!(
                    "daemon exited ({status}) before mounting the branch view: {}",
                    fs::read_to_string(root.join(format!("{name}.log"))).unwrap_or_default()
                );
            }
            assert!(Instant::now() < deadline, "the branch view was not mounted");
            std::thread::sleep(Duration::from_millis(50));
        }
        daemon
    }

    fn branch(&self) -> PathBuf {
        self.view.join("branches").join(DEFAULT_BRANCH)
    }

    /// SIGTERM, as the session supervisor stops it, and wait.
    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            let deadline = Instant::now() + Duration::from_secs(30);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        if is_mounted(&self.view) {
            let _ = Command::new("fusermount3").args(["-u", "-z"]).arg(&self.view).status();
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop();
    }
}

#[test]
fn the_branch_view_serves_the_daemons_persistent_store() {
    if !fuse_available() {
        ci_skip_tracker::record_skipped_test(
            "branch_view::the_branch_view_serves_the_daemons_persistent_store",
            "/dev/fuse or fusermount3 is unavailable",
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    let store = root.path().join("store");
    fs::create_dir_all(workspace.join("src")).unwrap();
    fs::write(workspace.join("src/lib.rs"), b"lower").unwrap();

    let mut daemon = Daemon::start(root.path(), &workspace, &store, "view1");
    let branch = daemon.branch();
    assert_eq!(fs::read(branch.join("src/lib.rs")).unwrap(), b"lower");
    fs::write(branch.join("src/lib.rs"), b"changed").unwrap();
    fs::write(branch.join("made.txt"), b"made").unwrap();
    assert_eq!(fs::read(workspace.join("src/lib.rs")).unwrap(), b"lower");
    assert!(
        !workspace.join("made.txt").exists(),
        "the workspace was written"
    );
    daemon.stop();
    assert!(store.join("meta.sqlite").is_file(), "no persistent store");

    let daemon = Daemon::start(root.path(), &workspace, &store, "view2");
    let branch = daemon.branch();
    assert_eq!(fs::read(branch.join("src/lib.rs")).unwrap(), b"changed");
    assert_eq!(fs::read(branch.join("made.txt")).unwrap(), b"made");
}
