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

// =============================================================================
// Platform-specific test stubs
// =============================================================================
//
// The following functions are stubs for macOS-specific tests that require
// the full agentfs-interpose-e2e-tests crate. They are provided here for
// API completeness and to document the available test commands.
//
// To run the actual macOS-specific tests, use the agentfs-interpose-test-helper
// binary from the agentfs-interpose-e2e-tests crate.

macro_rules! macos_test_stub {
    ($name:ident, $desc:expr) => {
        #[doc = $desc]
        #[allow(unused_variables)]
        pub fn $name(args: &[String]) {
            println!(
                "{} requires agentfs-interpose-e2e-tests crate (macOS only)",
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
    println!(
        "test_unicode_cfstring_extraction requires agentfs-interpose-e2e-tests crate (macOS only)"
    );
}
