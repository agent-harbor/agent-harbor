// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Namespace mutation and special operations test commands.
//!
//! This module provides test commands for:
//! - Namespace mutations (link, symlink, mkdir, rename, unlink, remove)
//! - Platform-specific tests (macOS kqueue, fsevents, etc.)

/// Test namespace mutation operations.
///
/// Creates files and directories, then tests various namespace operations:
/// - link (hard link creation)
/// - symlink (symbolic link creation)
/// - mkdir (directory creation)
/// - rename (file and directory renaming)
/// - unlink (file deletion)
/// - remove (alias for unlink)
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_namespace_operations(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: namespace-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!(
        "Testing namespace mutation operations in directory: {}",
        test_dir
    );

    unsafe {
        // Create test files and directories
        let file1_path = format!("{}/file1.txt", test_dir);
        let file2_path = format!("{}/file2.txt", test_dir);
        let link_path = format!("{}/hardlink.txt", test_dir);
        let symlink_path = format!("{}/symlink.txt", test_dir);
        let renamed_path = format!("{}/renamed.txt", test_dir);
        let subdir_path = format!("{}/subdir", test_dir);
        let subdir_renamed_path = format!("{}/subdir_renamed", test_dir);

        let c_file1 = std::ffi::CString::new(file1_path.as_str()).unwrap();
        // file2 is created only to exercise link/rename operations; its CString is unused directly
        let _c_file2 = std::ffi::CString::new(file2_path.as_str()).unwrap();
        let c_link = std::ffi::CString::new(link_path.as_str()).unwrap();
        let c_symlink = std::ffi::CString::new(symlink_path.as_str()).unwrap();
        let c_renamed = std::ffi::CString::new(renamed_path.as_str()).unwrap();
        let c_subdir = std::ffi::CString::new(subdir_path.as_str()).unwrap();
        let c_subdir_renamed = std::ffi::CString::new(subdir_renamed_path.as_str()).unwrap();

        // Create initial test file
        println!("Creating initial test file...");
        let fd1 = libc::open(
            c_file1.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd1 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create file1: {}", err);
            std::process::exit(1);
        }
        let content1 = b"File 1 content";
        libc::write(
            fd1,
            content1.as_ptr() as *const libc::c_void,
            content1.len(),
        );
        libc::close(fd1);

        // Test link (hard link)
        println!("Testing link (hard link)...");
        let link_result = libc::link(c_file1.as_ptr(), c_link.as_ptr());
        if link_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("link failed: {}", err);
            std::process::exit(1);
        }
        println!("link succeeded");

        // Test symlink
        // Note: symlink target must be a relative path for FsCore security validation
        // (absolute paths are rejected to prevent escaping the workspace)
        println!("Testing symlink...");
        let symlink_target = std::ffi::CString::new("file1.txt").unwrap();
        let symlink_result = libc::symlink(symlink_target.as_ptr(), c_symlink.as_ptr());
        if symlink_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("symlink failed: {}", err);
            std::process::exit(1);
        }
        println!("symlink succeeded");

        // Test mkdir
        println!("Testing mkdir...");
        let mkdir_result = libc::mkdir(c_subdir.as_ptr(), 0o755);
        if mkdir_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("mkdir failed: {}", err);
            std::process::exit(1);
        }
        println!("mkdir succeeded");

        // Test rename (file)
        println!("Testing rename (file)...");
        let rename_result = libc::rename(c_file1.as_ptr(), c_renamed.as_ptr());
        if rename_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("rename failed: {}", err);
            std::process::exit(1);
        }
        println!("rename succeeded");

        // Test rename (directory)
        println!("Testing rename (directory)...");
        let rename_dir_result = libc::rename(c_subdir.as_ptr(), c_subdir_renamed.as_ptr());
        if rename_dir_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("rename directory failed: {}", err);
            std::process::exit(1);
        }
        println!("rename directory succeeded");

        // Verify the rename worked by checking the renamed file exists
        let verify_fd = libc::open(c_renamed.as_ptr(), libc::O_RDONLY, 0);
        if verify_fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to verify renamed file exists: {}", err);
            std::process::exit(1);
        }

        let mut buffer = [0u8; 16];
        let bytes_read = libc::read(
            verify_fd,
            buffer.as_mut_ptr() as *mut libc::c_void,
            buffer.len(),
        );
        if bytes_read < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to read renamed file: {}", err);
            libc::close(verify_fd);
            std::process::exit(1);
        }

        let read_content = &buffer[0..bytes_read as usize];
        if read_content != content1 {
            eprintln!(
                "Renamed file content mismatch: expected {:?}, got {:?}",
                content1, read_content
            );
            libc::close(verify_fd);
            std::process::exit(1);
        }
        libc::close(verify_fd);
        println!("Renamed file verified successfully");

        // Test unlink (regular file)
        println!("Testing unlink...");
        let unlink_result = libc::unlink(c_link.as_ptr());
        if unlink_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("unlink failed: {}", err);
            std::process::exit(1);
        }
        println!("unlink succeeded");

        // Test remove (alias for unlink)
        println!("Testing remove...");
        let remove_result = libc::remove(c_symlink.as_ptr());
        if remove_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("remove failed: {}", err);
            std::process::exit(1);
        }
        println!("remove succeeded");

        // Clean up remaining files
        libc::unlink(c_renamed.as_ptr());
        libc::unlink(c_subdir_renamed.as_ptr()); // Clean up directory

        println!("All namespace mutation operations tests completed successfully!");
    }
}

/// Test symlink operations (no hard links).
///
/// Creates a file, creates a relative symlink to it, reads via symlink,
/// uses readlink to verify target, then removes symlink.
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_symlink_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: symlink-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing symlink operations in directory: {}", test_dir);

    unsafe {
        let file_path = format!("{}/symlink_target.txt", test_dir);
        let symlink_path = format!("{}/symlink_link.txt", test_dir);

        let c_file = std::ffi::CString::new(file_path.as_str()).unwrap();
        let c_symlink = std::ffi::CString::new(symlink_path.as_str()).unwrap();

        // Create target file
        println!("Creating target file...");
        let fd = libc::open(
            c_file.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create target file: {}", err);
            std::process::exit(1);
        }
        let content = b"symlink target content";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());
        libc::close(fd);

        // Create relative symlink
        println!("Creating relative symlink...");
        let symlink_target = std::ffi::CString::new("symlink_target.txt").unwrap();
        let result = libc::symlink(symlink_target.as_ptr(), c_symlink.as_ptr());
        if result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("symlink failed: {}", err);
            std::process::exit(1);
        }
        println!("symlink succeeded");

        // Read via symlink
        println!("Reading file via symlink...");
        let fd2 = libc::open(c_symlink.as_ptr(), libc::O_RDONLY, 0);
        if fd2 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to open via symlink: {}", err);
            std::process::exit(1);
        }
        let mut buffer = [0u8; 64];
        let bytes_read = libc::read(fd2, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        if bytes_read < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to read via symlink: {}", err);
            libc::close(fd2);
            std::process::exit(1);
        }
        libc::close(fd2);

        if &buffer[..bytes_read as usize] != content {
            eprintln!(
                "Symlink read content mismatch: expected {:?}, got {:?}",
                content,
                &buffer[..bytes_read as usize]
            );
            std::process::exit(1);
        }
        println!("Read via symlink verified successfully");

        // Readlink to verify target
        println!("Testing readlink...");
        let mut link_buf = [0u8; 256];
        let link_len = libc::readlink(
            c_symlink.as_ptr(),
            link_buf.as_mut_ptr() as *mut libc::c_char,
            link_buf.len(),
        );
        if link_len < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("readlink failed: {}", err);
            std::process::exit(1);
        }
        let link_target = std::str::from_utf8(&link_buf[..link_len as usize]).unwrap();
        if link_target != "symlink_target.txt" {
            eprintln!(
                "readlink mismatch: expected 'symlink_target.txt', got '{}'",
                link_target
            );
            std::process::exit(1);
        }
        println!("readlink verified: {}", link_target);

        // Remove symlink
        println!("Removing symlink...");
        let unlink_result = libc::unlink(c_symlink.as_ptr());
        if unlink_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to remove symlink: {}", err);
            std::process::exit(1);
        }
        println!("symlink removed successfully");

        // Clean up target file
        libc::unlink(c_file.as_ptr());

        println!("All symlink operations tests completed successfully!");
    }
}

/// Test rename operations.
///
/// Creates a file, renames it, verifies content at new path,
/// creates a directory, renames directory, verifies.
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_rename_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: rename-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing rename operations in directory: {}", test_dir);

    unsafe {
        let original_path = format!("{}/rename_original.txt", test_dir);
        let renamed_path = format!("{}/rename_moved.txt", test_dir);
        let subdir_path = format!("{}/rename_subdir", test_dir);
        let subdir_renamed_path = format!("{}/rename_subdir_moved", test_dir);

        let c_original = std::ffi::CString::new(original_path.as_str()).unwrap();
        let c_renamed = std::ffi::CString::new(renamed_path.as_str()).unwrap();
        let c_subdir = std::ffi::CString::new(subdir_path.as_str()).unwrap();
        let c_subdir_renamed = std::ffi::CString::new(subdir_renamed_path.as_str()).unwrap();

        // Create file
        println!("Creating file for rename...");
        let fd = libc::open(
            c_original.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create file: {}", err);
            std::process::exit(1);
        }
        let content = b"rename test content";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());
        libc::close(fd);

        // Rename file
        println!("Renaming file...");
        let result = libc::rename(c_original.as_ptr(), c_renamed.as_ptr());
        if result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("rename file failed: {}", err);
            std::process::exit(1);
        }
        println!("file rename succeeded");

        // Verify content at new path
        println!("Verifying content at new path...");
        let fd2 = libc::open(c_renamed.as_ptr(), libc::O_RDONLY, 0);
        if fd2 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to open renamed file: {}", err);
            std::process::exit(1);
        }
        let mut buffer = [0u8; 64];
        let bytes_read = libc::read(fd2, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        if bytes_read < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to read renamed file: {}", err);
            libc::close(fd2);
            std::process::exit(1);
        }
        libc::close(fd2);

        if &buffer[..bytes_read as usize] != content {
            eprintln!(
                "Renamed file content mismatch: expected {:?}, got {:?}",
                content,
                &buffer[..bytes_read as usize]
            );
            std::process::exit(1);
        }
        println!("Renamed file content verified");

        // Create directory
        println!("Creating directory for rename...");
        let mkdir_result = libc::mkdir(c_subdir.as_ptr(), 0o755);
        if mkdir_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("mkdir failed: {}", err);
            std::process::exit(1);
        }

        // Rename directory
        println!("Renaming directory...");
        let dir_rename_result = libc::rename(c_subdir.as_ptr(), c_subdir_renamed.as_ptr());
        if dir_rename_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("rename directory failed: {}", err);
            std::process::exit(1);
        }
        println!("directory rename succeeded");

        // Verify renamed directory exists by stat
        let mut stat_buf: libc::stat = std::mem::zeroed();
        let stat_result = libc::stat(c_subdir_renamed.as_ptr(), &mut stat_buf);
        if stat_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to stat renamed directory: {}", err);
            std::process::exit(1);
        }
        if (stat_buf.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            eprintln!("Renamed path is not a directory");
            std::process::exit(1);
        }
        println!("Renamed directory verified");

        // Clean up
        libc::unlink(c_renamed.as_ptr());
        libc::rmdir(c_subdir_renamed.as_ptr());

        println!("All rename operations tests completed successfully!");
    }
}

/// Test unlink operations.
///
/// Creates a file, unlinks it, verifies it's gone (stat returns ENOENT).
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_unlink_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: unlink-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing unlink operations in directory: {}", test_dir);

    unsafe {
        let file_path = format!("{}/unlink_test.txt", test_dir);
        let c_file = std::ffi::CString::new(file_path.as_str()).unwrap();

        // Create file
        println!("Creating file for unlink test...");
        let fd = libc::open(
            c_file.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create file: {}", err);
            std::process::exit(1);
        }
        let content = b"unlink test content";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());
        libc::close(fd);

        // Verify file exists
        let mut stat_buf: libc::stat = std::mem::zeroed();
        let stat_result = libc::stat(c_file.as_ptr(), &mut stat_buf);
        if stat_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("File doesn't exist after creation: {}", err);
            std::process::exit(1);
        }
        println!("File exists, proceeding with unlink...");

        // Unlink file
        let unlink_result = libc::unlink(c_file.as_ptr());
        if unlink_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("unlink failed: {}", err);
            std::process::exit(1);
        }
        println!("unlink succeeded");

        // Verify file is gone (stat should return ENOENT)
        let stat_result2 = libc::stat(c_file.as_ptr(), &mut stat_buf);
        if stat_result2 == 0 {
            eprintln!("File still exists after unlink!");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            eprintln!("Expected ENOENT after unlink, got: {}", err);
            std::process::exit(1);
        }
        println!("Verified file is gone (ENOENT)");

        println!("All unlink operations tests completed successfully!");
    }
}

/// Test truncate operations.
///
/// Creates a file with content, truncates to smaller size, verifies,
/// truncates to 0, verifies.
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_truncate_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: truncate-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing truncate operations in directory: {}", test_dir);

    unsafe {
        let file_path = format!("{}/truncate_test.txt", test_dir);
        let c_file = std::ffi::CString::new(file_path.as_str()).unwrap();

        // Create file with content
        println!("Creating file with content...");
        let fd = libc::open(
            c_file.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create file: {}", err);
            std::process::exit(1);
        }
        let content = b"truncate test content with enough data";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());
        libc::close(fd);
        println!("Created file with {} bytes", content.len());

        // Truncate to smaller size
        let truncate_size: libc::off_t = 10;
        println!("Truncating to {} bytes...", truncate_size);
        let result = libc::truncate(c_file.as_ptr(), truncate_size);
        if result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("truncate to {} failed: {}", truncate_size, err);
            std::process::exit(1);
        }

        // Verify size after truncate
        let mut stat_buf: libc::stat = std::mem::zeroed();
        let stat_result = libc::stat(c_file.as_ptr(), &mut stat_buf);
        if stat_result < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("stat after truncate failed: {}", err);
            std::process::exit(1);
        }
        if stat_buf.st_size != truncate_size {
            eprintln!(
                "Size after truncate: expected {}, got {}",
                truncate_size, stat_buf.st_size
            );
            std::process::exit(1);
        }
        println!("Verified size is {} bytes", truncate_size);

        // Verify content is preserved up to truncate point
        let fd2 = libc::open(c_file.as_ptr(), libc::O_RDONLY, 0);
        if fd2 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to open for read: {}", err);
            std::process::exit(1);
        }
        let mut buffer = [0u8; 64];
        let bytes_read = libc::read(fd2, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        libc::close(fd2);
        if bytes_read != truncate_size as isize {
            eprintln!(
                "Read after truncate: expected {} bytes, got {}",
                truncate_size, bytes_read
            );
            std::process::exit(1);
        }
        if buffer[..bytes_read as usize] != content[..truncate_size as usize] {
            eprintln!("Content mismatch after truncate");
            std::process::exit(1);
        }
        println!("Content preserved correctly after truncate");

        // Truncate to 0
        println!("Truncating to 0 bytes...");
        let result2 = libc::truncate(c_file.as_ptr(), 0);
        if result2 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("truncate to 0 failed: {}", err);
            std::process::exit(1);
        }

        // Verify size is 0
        let stat_result2 = libc::stat(c_file.as_ptr(), &mut stat_buf);
        if stat_result2 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("stat after truncate to 0 failed: {}", err);
            std::process::exit(1);
        }
        if stat_buf.st_size != 0 {
            eprintln!(
                "Size after truncate to 0: expected 0, got {}",
                stat_buf.st_size
            );
            std::process::exit(1);
        }
        println!("Verified size is 0 bytes");

        // Clean up
        libc::unlink(c_file.as_ptr());

        println!("All truncate operations tests completed successfully!");
    }
}

// =============================================================================
// Platform-specific test stubs
// =============================================================================
//
// The following functions are stubs for macOS-specific tests that require
// the full agentfs-e2e-tests crate. They are provided here for
// API completeness and to document the available test commands.
//
// To run the actual macOS-specific tests, use the agentfs-e2e-test-helper
// binary from the agentfs-e2e-tests crate.

macro_rules! macos_test_stub {
    ($name:ident, $desc:expr) => {
        #[doc = $desc]
        #[allow(unused_variables)]
        pub fn $name(args: &[String]) {
            println!(
                "{} requires agentfs-e2e-tests crate (macOS only)",
                stringify!($name)
            );
        }
    };
}

macos_test_stub!(
    test_kqueue_doorbell,
    "Test kqueue doorbell mechanism (macOS only)."
);
macos_test_stub!(
    test_collision_hygiene,
    "Test collision hygiene for kqueue doorbells (macOS only)."
);
macos_test_stub!(
    test_kevent_hook_injectable_queue,
    "Test kevent hook injectable queue (macOS only)."
);
macos_test_stub!(
    test_fsevents_interposition,
    "Test FSEvents interposition (macOS only)."
);
macos_test_stub!(
    test_lifecycle_fd_close,
    "Test lifecycle FD close (macOS only)."
);
macos_test_stub!(
    test_lifecycle_process_exit,
    "Test lifecycle process exit (macOS only)."
);
macos_test_stub!(
    test_lifecycle_daemon_restart,
    "Test lifecycle daemon restart (macOS only)."
);

// T25 dirfd resolution tests
macos_test_stub!(
    test_t25_1_basic_dirfd_mapping,
    "T25-1: Basic dirfd mapping test."
);
macos_test_stub!(
    test_t25_2_at_fdcwd_special_case,
    "T25-2: AT_FDCWD special case test."
);
macos_test_stub!(
    test_t25_3_file_descriptor_duplication,
    "T25-3: File descriptor duplication test."
);
macos_test_stub!(
    test_t25_4_path_resolution_edge_cases,
    "T25-4: Path resolution edge cases test."
);
macos_test_stub!(
    test_t25_5_directory_operations_with_dirfd,
    "T25-5: Directory operations with dirfd test."
);
macos_test_stub!(
    test_t25_6_rename_operations_with_dirfd,
    "T25-6: Rename operations with dirfd test."
);
macos_test_stub!(
    test_t25_7_link_operations_with_dirfd,
    "T25-7: Link operations with dirfd test."
);
macos_test_stub!(
    test_t25_8_concurrent_access_thread_safety,
    "T25-8: Concurrent access thread safety test."
);
macos_test_stub!(
    test_t25_9_invalid_dirfd_handling,
    "T25-9: Invalid dirfd handling test."
);
macos_test_stub!(
    test_t25_10_performance_regression_tests,
    "T25-10: Performance regression tests."
);
macos_test_stub!(
    test_t25_11_overlay_filesystem_semantics,
    "T25-11: Overlay filesystem semantics test."
);
macos_test_stub!(
    test_t25_12_process_isolation,
    "T25-12: Process isolation test."
);
macos_test_stub!(
    test_t25_13_cross_process_fd_sharing,
    "T25-13: Cross-process fd sharing test."
);
macos_test_stub!(
    test_t25_14_memory_leak_prevention,
    "T25-14: Memory leak prevention test."
);
macos_test_stub!(
    test_t25_15_error_code_consistency,
    "T25-15: Error code consistency test."
);

// Extended attributes, ACLs, and flags tests (M24.g)
macos_test_stub!(test_xattr_roundtrip, "Test xattr roundtrip operations.");
macos_test_stub!(test_acl_operations, "Test ACL operations.");
macos_test_stub!(test_file_flags, "Test file flags operations.");
macos_test_stub!(
    test_copyfile_clonefile,
    "Test copyfile and clonefile operations."
);
macos_test_stub!(test_getattrlist_operations, "Test getattrlist operations.");

/// Test Unicode CFString extraction (macOS only).
pub fn test_unicode_cfstring_extraction() {
    println!("test_unicode_cfstring_extraction requires agentfs-e2e-tests crate (macOS only)");
}
