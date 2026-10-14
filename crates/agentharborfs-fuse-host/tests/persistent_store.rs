// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A FUSE host serves a persistent store by default
//! (`specs/AgentHarborFS/AgentHarborFS-Persistence.md`): what one host
//! wrote and snapshotted, the next host on the same backstore root serves
//! again, including after the first was killed. Real host binary, real
//! unprivileged FUSE mounts; no mocks.

#![allow(clippy::disallowed_methods)]

#[cfg(target_os = "linux")]
mod linux_tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::time::{Duration, Instant};

    fn fusermount() -> Option<&'static str> {
        [
            "/run/wrappers/bin/fusermount3",
            "/usr/bin/fusermount3",
            "/bin/fusermount3",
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

    struct Host {
        child: Option<Child>,
        mount: PathBuf,
        fusermount: &'static str,
    }

    impl Host {
        fn start(workspace: &Path, store: &Path, mount: &Path, fusermount: &'static str) -> Self {
            fs::create_dir_all(mount).unwrap();
            let log = mount.with_extension("log");
            let child = Command::new(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"))
                .arg("--workspace-root")
                .arg(workspace)
                .arg("--backstore-root")
                .arg(store)
                .arg(mount)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(fs::File::create(&log).unwrap()))
                .spawn()
                .expect("spawn agentharborfs-fuse-host");
            let mut host = Host {
                child: Some(child),
                mount: mount.to_path_buf(),
                fusermount,
            };
            let deadline = Instant::now() + Duration::from_secs(60);
            while !is_mounted(mount) {
                if let Some(status) = host.child.as_mut().unwrap().try_wait().unwrap() {
                    panic!(
                        "host exited ({status}) before mounting: {}",
                        fs::read_to_string(&log).unwrap_or_default()
                    );
                }
                assert!(Instant::now() < deadline, "host did not mount");
                std::thread::sleep(Duration::from_millis(50));
            }
            host
        }

        fn branch(&self) -> PathBuf {
            self.mount.join("branches").join("0000000000000000")
        }

        /// A clean stop: unmount, and the host exits normally.
        fn stop(&mut self) {
            let _ = Command::new(self.fusermount).arg("-u").arg(&self.mount).status();
            if let Some(mut child) = self.child.take() {
                let deadline = Instant::now() + Duration::from_secs(30);
                while child.try_wait().unwrap().is_none() {
                    assert!(Instant::now() < deadline, "host did not exit after unmount");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }

        /// SIGKILL: no unwinding, no final commit.
        fn kill(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = Command::new(self.fusermount).args(["-u", "-z"]).arg(&self.mount).status();
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            self.kill();
        }
    }

    #[test]
    fn a_restarted_host_serves_what_the_previous_host_wrote() {
        let Some(fusermount) = fusermount().filter(|_| Path::new("/dev/fuse").exists()) else {
            ci_skip_tracker::record_skipped_test(
                "persistent_store::a_restarted_host_serves_what_the_previous_host_wrote",
                "/dev/fuse or fusermount3 is unavailable",
            );
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let store = root.path().join("store");
        fs::create_dir_all(workspace.join("src")).unwrap();
        fs::write(workspace.join("src/lib.rs"), b"lower").unwrap();

        // First host: writes over the lower, then stops cleanly.
        let mut host = Host::start(&workspace, &store, &root.path().join("mnt1"), fusermount);
        fs::write(host.branch().join("src/lib.rs"), b"changed").unwrap();
        fs::write(host.branch().join("created"), b"new file").unwrap();
        host.stop();
        assert!(
            store.join("meta.sqlite").is_file(),
            "the host did not use a persistent store"
        );

        // Second host on the same store: everything is there, and the
        // overlaid workspace itself was never written.
        let mut host = Host::start(&workspace, &store, &root.path().join("mnt2"), fusermount);
        assert_eq!(
            fs::read(host.branch().join("src/lib.rs")).unwrap(),
            b"changed"
        );
        assert_eq!(
            fs::read(host.branch().join("created")).unwrap(),
            b"new file"
        );
        assert_eq!(fs::read(workspace.join("src/lib.rs")).unwrap(), b"lower");

        // Writes, then waits past the commit interval, then dies hard.
        fs::write(host.branch().join("after-restart"), b"committed").unwrap();
        std::thread::sleep(Duration::from_secs(3));
        host.kill();

        let host = Host::start(&workspace, &store, &root.path().join("mnt3"), fusermount);
        assert_eq!(
            fs::read(host.branch().join("after-restart")).unwrap(),
            b"committed",
            "a committed write was lost when the host was killed"
        );
        assert_eq!(
            fs::read(host.branch().join("created")).unwrap(),
            b"new file"
        );
        drop(host);
    }

    #[test]
    fn two_hosts_cannot_serve_one_store() {
        let Some(fusermount) = fusermount().filter(|_| Path::new("/dev/fuse").exists()) else {
            ci_skip_tracker::record_skipped_test(
                "persistent_store::two_hosts_cannot_serve_one_store",
                "/dev/fuse or fusermount3 is unavailable",
            );
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let store = root.path().join("store");
        fs::create_dir_all(&workspace).unwrap();
        let _first = Host::start(&workspace, &store, &root.path().join("mnt1"), fusermount);

        let second_mount = root.path().join("mnt2");
        fs::create_dir_all(&second_mount).unwrap();
        let status = Command::new(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"))
            .arg("--workspace-root")
            .arg(&workspace)
            .arg("--backstore-root")
            .arg(&store)
            .arg(&second_mount)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(!status.success(), "a second host served an owned store");
        assert!(!is_mounted(&second_mount));
    }
}
