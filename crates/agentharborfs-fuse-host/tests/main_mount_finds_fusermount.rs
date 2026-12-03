// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The host's main mount finds the setuid `fusermount3` even when the `PATH`
//! it was started with has none, as the snapshots daemon's unit `PATH` does
//! on NixOS, where the setuid wrapper lives in `/run/wrappers/bin`
//! (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "How the daemon resolves
//! its helper binaries", `fusermount3`; issue
//! 2026-12-01-the-fleet-snapshot-daemon-cannot-start-an-interpose-branch-or-mount-the-fuse-host).
//!
//! Real host binary, real unprivileged FUSE mount; no mocks. Run with:
//!
//! ```bash
//! just test-rust-package-focused agentharborfs-fuse-host \
//!   --features fuse --test main_mount_finds_fusermount
//! ```

// Test code reports its retained log path only after a failure.
#![allow(clippy::disallowed_methods)]

#[cfg(all(feature = "fuse", target_os = "linux"))]
mod linux_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// The setuid helper this host must reach on its own. The test runs only
    /// where one is installed in a standard location: the property under
    /// test is that the host finds it there although `PATH` does not.
    fn installed_fusermount() -> Option<&'static str> {
        [
            "/run/wrappers/bin/fusermount3",
            "/usr/bin/fusermount3",
            "/bin/fusermount3",
            "/usr/local/bin/fusermount3",
        ]
        .into_iter()
        .find(|p| Path::new(p).exists())
    }

    fn is_mounted(mount_point: &Path) -> bool {
        let target = mount_point.to_string_lossy();
        fs::read_to_string("/proc/self/mounts")
            .unwrap_or_default()
            .lines()
            .any(|line| line.split_whitespace().nth(1) == Some(target.as_ref()))
    }

    fn unique_log(name: &str) -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crate is nested below the workspace root");
        let dir = workspace.join("target/test-logs/agentharborfs-fuse-host");
        fs::create_dir_all(&dir).expect("create test log directory");
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        dir.join(format!("{name}-{}-{nanos}.log", std::process::id()))
    }

    /// Kills the host and lazily detaches the mount, whatever the outcome.
    struct Host {
        child: Child,
        mount: PathBuf,
        fusermount: &'static str,
        log: PathBuf,
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = Command::new(self.fusermount).args(["-u", "-z"]).arg(&self.mount).status();
            if std::thread::panicking() {
                let size = fs::metadata(&self.log).map(|m| m.len()).unwrap_or(0);
                eprintln!("host log: {} ({size} bytes)", self.log.display());
            }
        }
    }

    #[test]
    fn the_main_mount_succeeds_when_path_lacks_fusermount3() {
        let Some(fusermount) = installed_fusermount().filter(|_| Path::new("/dev/fuse").exists())
        else {
            ci_skip_tracker::record_skipped_test(
                "main_mount_finds_fusermount::the_main_mount_succeeds_when_path_lacks_fusermount3",
                "/dev/fuse or an installed fusermount3 is unavailable",
            );
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let store = root.path().join("store");
        let mount = root.path().join("mnt");
        // A PATH that resolves nothing at all: in particular no fusermount3.
        let empty_path = root.path().join("empty-path");
        for dir in [&workspace, &store, &mount, &empty_path] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(workspace.join("marker"), b"lower").unwrap();

        let log = unique_log("main-mount-finds-fusermount");
        let child = Command::new(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"))
            .arg("--workspace-root")
            .arg(&workspace)
            .arg("--backstore-root")
            .arg(&store)
            .arg(&mount)
            .env("PATH", &empty_path)
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(fs::File::create(&log).unwrap()))
            .spawn()
            .expect("spawn agentharborfs-fuse-host");
        let mut host = Host {
            child,
            mount: mount.clone(),
            fusermount,
            log: log.clone(),
        };

        let deadline = Instant::now() + Duration::from_secs(60);
        while !is_mounted(&mount) {
            if let Some(status) = host.child.try_wait().unwrap() {
                panic!(
                    "host exited ({status}) before mounting with a PATH lacking fusermount3: {}",
                    fs::read_to_string(&log).unwrap_or_default()
                );
            }
            assert!(
                Instant::now() < deadline,
                "host did not mount within 60 s; log: {}",
                log.display()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let served = mount.join("branches").join("0000000000000000").join("marker");
        assert_eq!(
            fs::read(&served).expect("read the lower layer through the mount"),
            b"lower"
        );

        // A clean stop: unmount, and the host exits on its own.
        let status = Command::new(host.fusermount).arg("-u").arg(&host.mount).status().unwrap();
        assert!(status.success(), "fusermount3 -u failed: {status}");
        let deadline = Instant::now() + Duration::from_secs(30);
        while host.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "host did not exit after unmount");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
