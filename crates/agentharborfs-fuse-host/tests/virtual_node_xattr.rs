// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `listxattr(2)` on a path-less virtual directory (the mount's `branches/`
//! control node) must answer an empty attribute list, and it must answer it
//! with the reply TYPE the kernel asked for.
//!
//! A `listxattr` arrives in two phases: a size probe (`size == 0`, "how many
//! bytes of names do you have?") and a data fetch (`size > 0`, "put the names
//! in this buffer"). A FUSE server answers the first with `reply.size(n)` and
//! the second with `reply.data(&bytes)`. Answering a data fetch with
//! `reply.size(0)` is a protocol violation, and the kernel turns it into
//! `EIO` for the caller.
//!
//! The virtual-node arm of the host's `listxattr` used to reply `size(0)`
//! unconditionally, so the size probe succeeded but the data fetch — which
//! every `ls -la`, `getfattr`, `cp -a` and `tar` issues right after — failed
//! `EIO`. `ls -la <mount>` printed `ls: branches: Input/output error`.
//!
//! Real host binary, real unprivileged FUSE mount; no mocks.

#![allow(clippy::disallowed_methods)]

#[cfg(target_os = "linux")]
mod linux_tests {
    use std::ffi::CString;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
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

    fn mount_overlay_host(test: &str) -> Option<(tempfile::TempDir, Host)> {
        let Some(fusermount) = fusermount().filter(|_| Path::new("/dev/fuse").exists()) else {
            ci_skip_tracker::record_skipped_test(
                &format!("virtual_node_xattr::{test}"),
                "/dev/fuse or fusermount3 is unavailable",
            );
            return None;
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
        Some((root, host))
    }

    /// `listxattr(path, buf, size)`, returning the raw result: `Ok(len)` or
    /// `Err(errno)`.
    fn listxattr(path: &Path, size: usize) -> Result<usize, i32> {
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let mut buf = vec![0u8; size];
        // SAFETY: `c_path` is a valid NUL-terminated path; `buf` has `size`
        // bytes (possibly zero, in which case `buf.as_mut_ptr()` is only read
        // as a probe and never dereferenced by the kernel).
        let r = unsafe {
            libc::listxattr(c_path.as_ptr(), buf.as_mut_ptr() as *mut libc::c_char, size)
        };
        if r < 0 {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        } else {
            Ok(r as usize)
        }
    }

    #[test]
    fn listxattr_on_a_virtual_node_answers_an_empty_list_not_eio() {
        let Some((_root, host)) =
            mount_overlay_host("listxattr_on_a_virtual_node_answers_an_empty_list_not_eio")
        else {
            return;
        };

        // The two path-less virtual directories the host synthesizes at the
        // mount root. `ls -la <mount>` issues a size probe AND a data fetch
        // of listxattr against each.
        for name in ["branches", ".agentharborfs"] {
            let p = host.mount.join(name);

            // Phase 1: size probe. Empty list => 0 bytes of names.
            let probe = listxattr(&p, 0);
            assert_eq!(
                probe,
                Ok(0),
                "listxattr size probe on /{name} should report 0, got {probe:?}"
            );

            // Phase 2: data fetch with a real buffer. This is the call that
            // used to return EIO because the host replied with size() to a
            // data request. It must return an empty list (0 bytes), never EIO.
            let fetch = listxattr(&p, 4096);
            assert_eq!(
                fetch,
                Ok(0),
                "listxattr data fetch on /{name} should report an empty list, got {fetch:?} \
                 (EIO here means the host answered a data fetch with a size reply)"
            );
        }

        drop(host);
    }
}
