// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A FUSE host started without `--config` must let the owner of the tree it
//! overlays create files at a branch root.
//!
//! The synthesized directories (`/`, `/branches/`, each branch root) used
//! to be reported as owned by uid 0, so under the kernel's
//! `default_permissions` check a non-root owner got `EACCES` creating a
//! file directly in `/branches/<id>/`. Real host binary, real unprivileged
//! FUSE mount; no mocks.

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
        child: Child,
        mount: PathBuf,
        fusermount: &'static str,
    }

    impl Drop for Host {
        fn drop(&mut self) {
            let _ = Command::new(self.fusermount).arg("-u").arg(&self.mount).status();
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = Command::new(self.fusermount).args(["-u", "-z"]).arg(&self.mount).status();
        }
    }

    #[test]
    fn the_overlaid_trees_owner_can_create_files_at_a_branch_root() {
        let Some(fusermount) = fusermount().filter(|_| Path::new("/dev/fuse").exists()) else {
            ci_skip_tracker::record_skipped_test(
                "branch_root_ownership::the_overlaid_trees_owner_can_create_files_at_a_branch_root",
                "/dev/fuse or fusermount3 is unavailable",
            );
            return;
        };
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let mount = root.path().join("mnt");
        let backstore = root.path().join("backstore");
        fs::create_dir_all(workspace.join("src")).unwrap();
        fs::create_dir_all(&mount).unwrap();
        fs::write(workspace.join("src/lib.rs"), b"lower").unwrap();
        let log = root.path().join("host.log");

        let child = Command::new(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"))
            .arg("--workspace-root")
            .arg(&workspace)
            .arg("--backstore-root")
            .arg(&backstore)
            .arg(&mount)
            .stdin(Stdio::null())
            .stdout(Stdio::from(fs::File::create(&log).unwrap()))
            .stderr(Stdio::from(
                fs::File::create(log.with_extension("err")).unwrap(),
            ))
            .spawn()
            .expect("spawn agentharborfs-fuse-host");
        let mut host = Host {
            child,
            mount: mount.clone(),
            fusermount,
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while !is_mounted(&mount) {
            if let Some(status) = host.child.try_wait().unwrap() {
                panic!(
                    "host exited ({status}) before mounting: {}",
                    fs::read_to_string(log.with_extension("err")).unwrap_or_default()
                );
            }
            assert!(Instant::now() < deadline, "host did not mount");
            std::thread::sleep(Duration::from_millis(50));
        }

        let branch_root = mount.join("branches").join("0000000000000000");
        let owner = |p: &Path| {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(p).unwrap().uid()
        };
        let me = owner(&workspace);
        assert_eq!(
            owner(&branch_root),
            me,
            "the branch root is not owned like the workspace"
        );
        fs::write(branch_root.join("created-at-root"), b"upper")
            .expect("create at the branch root");
        fs::create_dir(branch_root.join("made-at-root")).expect("mkdir at the branch root");
        assert_eq!(
            fs::read(branch_root.join("created-at-root")).unwrap(),
            b"upper"
        );
        // Writes land in the upper layer, never in the overlaid tree.
        assert!(!workspace.join("created-at-root").exists());

        // AH9.1-BUG: a directory that exists only in the lower layer (never
        // copied up) must accept a new file through the branch path, exactly
        // as it does through the mount root. This used to fail with ENOENT.
        fs::write(branch_root.join("src/created-in-lower-dir.rs"), b"upper")
            .expect("create a file in a lower-only directory through /branches/<id>/");
        assert_eq!(
            fs::read(branch_root.join("src/created-in-lower-dir.rs")).unwrap(),
            b"upper"
        );
        // The lower file next to it is still visible through the branch.
        assert_eq!(fs::read(branch_root.join("src/lib.rs")).unwrap(), b"lower");
        fs::create_dir(branch_root.join("src/made-in-lower-dir"))
            .expect("mkdir in a lower-only directory through /branches/<id>/");
        assert!(!workspace.join("src/created-in-lower-dir.rs").exists());
        assert!(!workspace.join("src/made-in-lower-dir").exists());
        drop(host);
    }
}
