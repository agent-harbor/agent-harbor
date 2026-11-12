// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! M11: Kernel Cache Correctness Tests
//!
//! This test module validates the core architectural goal of the Branch Directory Architecture:
//! kernel VFS caching works correctly because different branches have genuinely different paths.
//!
//! The tests verify that:
//! 1. Dentry cache isolation: Different processes accessing different branches see isolated content
//! 2. Page cache isolation: mmap operations on files in different branches are properly isolated
//! 3. Inode isolation: Files at the same relative path in different branches have different inodes
//!
//! # Implementation Notes
//!
//! These tests require a mounted FUSE filesystem and use the branch directory structure:
//! - `/mount/branches/<branch_id>/path` for accessing files in specific branches
//! - Each branch has a unique path component (the branch ID), ensuring kernel caches are isolated
//!
//! Tests use multi-process patterns to verify kernel-level cache behavior, as single-process
//! tests cannot properly validate kernel VFS caching semantics.
//!
//! ## Running the Tests
//!
//! ```bash
//! just test-rust-package-focused agentharborfs-fuse-host \
//!   --features fuse --test kernel_cache_tests
//! ```

// Test code reports its retained log path only after a failure.
#![allow(clippy::disallowed_methods)]

#[cfg(all(feature = "fuse", any(target_os = "linux", target_os = "macos")))]
mod fuse_tests {
    use agentharborfs_proto::{Request, Response};
    use ah_process_output::ReliableOutput;
    use ah_process_output::ReliableWaitWithOutput;
    use ssz::{Decode, Encode};
    use std::fs::{self, File, OpenOptions};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use tempfile::TempDir;

    const AGENTHARBORFS_IOCTL_CMD: libc::c_ulong = 0xD000_4146;
    const IOCTL_BUFFER_SIZE: usize = 4096;

    /// Test fixture for FUSE-based kernel cache tests.
    ///
    /// This structure manages the lifecycle of a FUSE mount and provides utilities
    /// for creating branches and performing file operations through the branch
    /// directory structure.
    struct FuseTestFixture {
        /// Temporary directory for the mount point
        _mount_dir: TempDir,
        /// Path to the mount point
        mount_path: PathBuf,
        /// Child process running the FUSE host
        fuse_process: std::process::Child,
        /// Unique, retained host log for this test process
        log_path: PathBuf,
    }

    impl FuseTestFixture {
        /// Create a new FUSE test fixture with a mounted filesystem.
        ///
        /// This function:
        /// 1. Creates a temporary mount directory
        /// 2. Spawns the agentharborfs-fuse-host binary with a test configuration
        /// 3. Waits for the mount to be ready
        fn new() -> Result<Self, String> {
            let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let workspace_root =
                crate_dir.parent().and_then(|p| p.parent()).expect("workspace root");
            let bin_path = PathBuf::from(env!("CARGO_BIN_EXE_agentharborfs-fuse-host"));

            if !bin_path.exists() {
                return Err(format!(
                    "Cargo-provided agentharborfs-fuse-host binary not found at {}",
                    bin_path.display()
                ));
            }

            let mount_dir = tempfile::Builder::new()
                .prefix("agentharborfs-kernel-cache-test-")
                .tempdir()
                .map_err(|e| format!("create mount tempdir: {e}"))?;
            let mount_path = mount_dir.path().to_path_buf();

            let config_path = mount_dir.path().join("agentharborfs-test-config.json");
            let config = serde_json::json!({
                "cache": {
                    "attr_ttl_ms": 1000,
                    "entry_ttl_ms": 1000,
                    "negative_ttl_ms": 1000,
                    "enable_readdir_plus": true,
                    "auto_cache": true,
                    "writeback_cache": false,
                    "direct_io": false,
                    "enable_passthrough": false
                },
                "security": {
                    "enforce_posix_permissions": true,
                    "default_uid": unsafe { libc::geteuid() },
                    "default_gid": unsafe { libc::getegid() },
                    "enable_windows_acl_compat": false,
                    "root_bypass_permissions": false
                }
            });
            fs::write(
                &config_path,
                serde_json::to_vec_pretty(&config).map_err(|e| format!("serialize config: {e}"))?,
            )
            .map_err(|e| format!("write config: {e}"))?;

            let log_dir = workspace_root.join("target/test-logs/agentharborfs-fuse-host");
            fs::create_dir_all(&log_dir).map_err(|e| format!("create log directory: {e}"))?;
            let log_path = log_dir.join(format!(
                "kernel-cache-fuse-{}-{}.log",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
            ));
            let mut log = File::create(&log_path).map_err(|e| format!("create test log: {e}"))?;
            writeln!(log, "binary={}", bin_path.display())
                .map_err(|e| format!("write test log: {e}"))?;
            let stdout = log.try_clone().map_err(|e| format!("clone test log: {e}"))?;

            let mut fuse_process = Command::new(&bin_path)
                .arg(&mount_path)
                .arg("--auto-unmount")
                .arg("--config")
                .arg(&config_path)
                .env("RUST_LOG", "info")
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(log))
                .spawn()
                .map_err(|e| format!("spawn FUSE host: {e}"))?;

            let control_path = mount_path.join(".agentharborfs/control");
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                if control_path.exists() {
                    break;
                }
                if let Some(status) =
                    fuse_process.try_wait().map_err(|e| format!("poll FUSE host: {e}"))?
                {
                    return Err(format!(
                        "FUSE host exited before mount readiness with {status}; log: {}",
                        log_path.display()
                    ));
                }
                if Instant::now() > deadline {
                    let _ = fuse_process.kill();
                    let _ = fuse_process.wait();
                    return Err(format!(
                        "timed out waiting for FUSE control file; log: {}",
                        log_path.display()
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }

            Ok(Self {
                _mount_dir: mount_dir,
                mount_path,
                fuse_process,
                log_path,
            })
        }

        fn send_request(&self, request: Request) -> Result<Response, String> {
            let payload = request.as_ssz_bytes();
            if payload.len() + 4 > IOCTL_BUFFER_SIZE {
                return Err(format!(
                    "control request too large: {} bytes",
                    payload.len()
                ));
            }

            let mut frame = Vec::with_capacity(IOCTL_BUFFER_SIZE);
            frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            frame.extend_from_slice(&payload);
            frame.resize(IOCTL_BUFFER_SIZE, 0);

            let control_path = self.mount_path.join(".agentharborfs/control");
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&control_path)
                .map_err(|e| format!("open control file {}: {e}", control_path.display()))?;
            let result = unsafe {
                libc::ioctl(
                    file.as_raw_fd(),
                    AGENTHARBORFS_IOCTL_CMD as _,
                    frame.as_mut_ptr().cast::<libc::c_void>(),
                )
            };
            if result < 0 {
                return Err(format!(
                    "control ioctl failed: {}",
                    std::io::Error::last_os_error()
                ));
            }

            let response_len =
                u32::from_le_bytes(frame[..4].try_into().map_err(|_| "truncated response length")?)
                    as usize;
            if response_len == 0 || response_len + 4 > frame.len() {
                return Err(format!("invalid control response length: {response_len}"));
            }
            Response::from_ssz_bytes(&frame[4..4 + response_len])
                .map_err(|e| format!("decode control response: {e:?}"))
        }

        /// Create a snapshot first (needed for branch creation).
        ///
        /// Uses the control file interface to create a snapshot and returns the snapshot ID.
        fn create_snapshot(&self, label: Option<&str>) -> Result<String, String> {
            match self.send_request(Request::snapshot_create(
                label.map(ToString::to_string),
                None,
            ))? {
                Response::SnapshotCreate(resp) => {
                    Ok(String::from_utf8_lossy(&resp.snapshot.id).to_string())
                }
                Response::Error(err) => Err(format!(
                    "Snapshot creation failed: {}",
                    String::from_utf8_lossy(&err.error)
                )),
                _ => Err("Unexpected response from snapshot_create".to_string()),
            }
        }

        /// Create a new branch from a snapshot.
        ///
        /// Uses the control file interface to create a branch and returns the branch ID string.
        fn create_branch(&self, from_snapshot: &str, name: Option<&str>) -> Result<String, String> {
            match self.send_request(Request::branch_create(
                from_snapshot.to_string(),
                name.map(ToString::to_string),
            ))? {
                Response::BranchCreate(resp) => {
                    Ok(String::from_utf8_lossy(&resp.branch.id).to_string())
                }
                Response::Error(err) => Err(format!(
                    "Branch creation failed: {}",
                    String::from_utf8_lossy(&err.error)
                )),
                _ => Err("Unexpected response from branch_create".to_string()),
            }
        }

        fn create_two_branches(&self) -> Result<(String, String), String> {
            let snapshot = self.create_snapshot(Some("kernel-cache-base"))?;
            let branch_a = self.create_branch(&snapshot, Some("branch-a"))?;
            let branch_b = self.create_branch(&snapshot, Some("branch-b"))?;
            Ok((branch_a, branch_b))
        }

        /// Get the path to a file within a specific branch.
        ///
        /// Returns a path of the form: `/mount/branches/<branch_id>/relative/path`
        fn branch_path(&self, branch_id: &str, relative_path: &str) -> PathBuf {
            self.mount_path
                .join("branches")
                .join(branch_id)
                .join(relative_path.trim_start_matches('/'))
        }

        /// Get the branches directory path
        fn branches_dir(&self) -> PathBuf {
            self.mount_path.join("branches")
        }
    }

    impl Drop for FuseTestFixture {
        fn drop(&mut self) {
            // Terminate the FUSE process
            let _ = self.fuse_process.kill();
            let _ = self.fuse_process.wait();

            // Give the system time to unmount
            thread::sleep(Duration::from_millis(200));
            if thread::panicking() {
                let size = fs::metadata(&self.log_path).map(|metadata| metadata.len()).unwrap_or(0);
                eprintln!("test log: {} ({size} bytes)", self.log_path.display());
            }
        }
    }

    /// M11.1: Multi-process dentry cache isolation test
    ///
    /// This test verifies that the kernel's dentry cache correctly isolates entries
    /// from different branches. When Process A writes to branch A and Process B writes
    /// to branch B, each process must read its own content, not cached content from
    /// the other branch.
    ///
    /// # Test Procedure
    /// 1. Create two branches (A and B)
    /// 2. Process A writes "content-A" to /branches/A/test.txt
    /// 3. Process B writes "content-B" to /branches/B/test.txt
    /// 4. Verify Process A reads "content-A" (not cached "content-B")
    /// 5. Verify Process B reads "content-B" (not cached "content-A")
    #[test]
    fn test_branch_cache_dentry_isolation() {
        let fixture = FuseTestFixture::new().expect("mount kernel-cache FUSE fixture");
        let (branch_a, branch_b) =
            fixture.create_two_branches().expect("create isolated branches through ioctl");

        // Get paths for test.txt in both branches
        let path_a = fixture.branch_path(&branch_a, "test.txt");
        let path_b = fixture.branch_path(&branch_b, "test.txt");

        assert!(
            !path_a.exists(),
            "branch A must begin with a negative dentry"
        );
        assert!(
            !path_b.exists(),
            "branch B must begin with a negative dentry"
        );

        // Use separate processes so the kernel cannot satisfy both clients
        // through a single process-local descriptor or stdio buffer.
        let writer_a = Command::new("sh")
            .args([
                "-c",
                "printf %s \"$2\" > \"$1\"",
                "writer",
                &path_a.to_string_lossy(),
            ])
            .arg("content-A")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn branch A writer");
        let writer_b = Command::new("sh")
            .args([
                "-c",
                "printf %s \"$2\" > \"$1\"",
                "writer",
                &path_b.to_string_lossy(),
            ])
            .arg("content-B")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn branch B writer");
        let output_a = writer_a.reliable_wait_with_output().expect("wait for branch A writer");
        let output_b = writer_b.reliable_wait_with_output().expect("wait for branch B writer");
        assert!(
            output_a.status.success(),
            "branch A writer failed: {}",
            String::from_utf8_lossy(&output_a.stderr)
        );
        assert!(
            output_b.status.success(),
            "branch B writer failed: {}",
            String::from_utf8_lossy(&output_b.stderr)
        );

        let reader_a =
            Command::new("cat").arg(&path_a).reliable_output().expect("run branch A reader");
        let reader_b =
            Command::new("cat").arg(&path_b).reliable_output().expect("run branch B reader");
        assert!(
            reader_a.status.success(),
            "branch A reader failed: {}",
            String::from_utf8_lossy(&reader_a.stderr)
        );
        assert!(
            reader_b.status.success(),
            "branch B reader failed: {}",
            String::from_utf8_lossy(&reader_b.stderr)
        );
        assert_eq!(reader_a.stdout, b"content-A");
        assert_eq!(reader_b.stdout, b"content-B");

        // Final verification from parent process
        let parent_read_a =
            fs::read_to_string(&path_a).expect("Parent: Failed to read from branch A");
        let parent_read_b =
            fs::read_to_string(&path_b).expect("Parent: Failed to read from branch B");

        assert_eq!(
            parent_read_a, "content-A",
            "Parent: Branch A should contain 'content-A', got '{}'",
            parent_read_a
        );
        assert_eq!(
            parent_read_b, "content-B",
            "Parent: Branch B should contain 'content-B', got '{}'",
            parent_read_b
        );
    }

    /// M11.2: Page cache isolation test using mmap
    ///
    /// This test verifies that the kernel's page cache correctly isolates mmap'd files
    /// from different branches. When the same relative path is mmap'd in different branches,
    /// each mapping must reflect the correct branch-specific content.
    ///
    /// # Test Procedure
    /// 1. Create two branches (A and B)
    /// 2. Write "AAAAAA" to /branches/A/test.txt
    /// 3. Write "BBBBBB" to /branches/B/test.txt
    /// 4. mmap both files in separate processes
    /// 5. Verify mmap from branch A reads "AAAAAA"
    /// 6. Verify mmap from branch B reads "BBBBBB"
    #[test]
    fn test_branch_cache_page_isolation() {
        let fixture = FuseTestFixture::new().expect("mount kernel-cache FUSE fixture");
        let (branch_a, branch_b) =
            fixture.create_two_branches().expect("create isolated branches through ioctl");

        let path_a = fixture.branch_path(&branch_a, "test.txt");
        let path_b = fixture.branch_path(&branch_b, "test.txt");

        // Write distinct content to both branches (use same length for easier mmap)
        let content_a = b"AAAAAA";
        let content_b = b"BBBBBB";
        fs::write(&path_a, content_a).expect("Failed to write to branch A");
        fs::write(&path_b, content_b).expect("Failed to write to branch B");

        let mmap_program = concat!(
            "import mmap, pathlib, sys; ",
            "p=pathlib.Path(sys.argv[1]); ",
            "f=p.open('rb'); ",
            "m=mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ); ",
            "sys.stdout.buffer.write(m[:]); m.close(); f.close()"
        );
        let reader_a = Command::new("python3")
            .args(["-c", mmap_program])
            .arg(&path_a)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn branch A mmap reader");
        let reader_b = Command::new("python3")
            .args(["-c", mmap_program])
            .arg(&path_b)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn branch B mmap reader");
        let output_a = reader_a.reliable_wait_with_output().expect("wait for branch A mmap reader");
        let output_b = reader_b.reliable_wait_with_output().expect("wait for branch B mmap reader");
        assert!(
            output_a.status.success(),
            "branch A mmap reader failed: {}",
            String::from_utf8_lossy(&output_a.stderr)
        );
        assert!(
            output_b.status.success(),
            "branch B mmap reader failed: {}",
            String::from_utf8_lossy(&output_b.stderr)
        );
        assert_eq!(output_a.stdout, content_a);
        assert_eq!(output_b.stdout, content_b);
    }

    /// M11.3: Inode isolation test
    ///
    /// This test verifies that files at the same relative path in different branches
    /// have different inode numbers. This is crucial for kernel VFS caching correctness,
    /// as the inode number is used as a key in many kernel caches.
    ///
    /// # Test Procedure
    /// 1. Create two branches (A and B)
    /// 2. Create /branches/A/test.txt
    /// 3. Create /branches/B/test.txt
    /// 4. stat() both files
    /// 5. Verify they have different inode numbers
    #[test]
    fn test_branch_inode_isolation() {
        let fixture = FuseTestFixture::new().expect("mount kernel-cache FUSE fixture");
        let (branch_a, branch_b) =
            fixture.create_two_branches().expect("create isolated branches through ioctl");

        let path_a = fixture.branch_path(&branch_a, "test.txt");
        let path_b = fixture.branch_path(&branch_b, "test.txt");

        // Create files in both branches
        fs::write(&path_a, b"content-A").expect("Failed to write to branch A");
        fs::write(&path_b, b"content-B").expect("Failed to write to branch B");

        // Get metadata (includes inode number)
        let metadata_a = fs::metadata(&path_a).expect("Failed to stat file in branch A");
        let metadata_b = fs::metadata(&path_b).expect("Failed to stat file in branch B");

        // Extract inode numbers
        let inode_a = metadata_a.ino();
        let inode_b = metadata_b.ino();

        // Verify that inodes are different
        assert_ne!(
            inode_a, inode_b,
            "Inode isolation failed: /branches/{}/test.txt and /branches/{}/test.txt have the same inode ({})",
            branch_a, branch_b, inode_a
        );

        // Additional verification: stat the branch root directories themselves
        let branch_root_a = fixture.branches_dir().join(&branch_a);
        let branch_root_b = fixture.branches_dir().join(&branch_b);

        assert!(branch_root_a.exists(), "branch A root must be visible");
        assert!(branch_root_b.exists(), "branch B root must be visible");
        let root_meta_a = fs::metadata(&branch_root_a).expect("Failed to stat branch A root");
        let root_meta_b = fs::metadata(&branch_root_b).expect("Failed to stat branch B root");

        let root_inode_a = root_meta_a.ino();
        let root_inode_b = root_meta_b.ino();
        assert_ne!(
            root_inode_a, root_inode_b,
            "Branch root inode isolation failed: /branches/{} and /branches/{} have the same inode ({})",
            branch_a, branch_b, root_inode_a
        );

        // Verify that the same file path stat'd multiple times returns the same inode
        // (cache consistency check)
        let metadata_a2 =
            fs::metadata(&path_a).expect("Failed to stat file in branch A (second time)");
        assert_eq!(
            metadata_a.ino(),
            metadata_a2.ino(),
            "Inode changed between stat calls for the same file in branch A"
        );
    }
}
