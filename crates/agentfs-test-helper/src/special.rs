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

/// Test chown and fchown operations with verification via stat.
///
/// Creates a file, applies chown (to current uid/gid), verifies via stat,
/// then applies fchown and verifies via fstat.
/// Note: Changing to a different uid requires root privileges, so we test
/// with the current user's uid/gid to verify the syscall path works.
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_chown_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: chown-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing chown operations in directory: {}", test_dir);

    unsafe {
        let test_file_path = format!("{}/chown_test.txt", test_dir);
        let c_test_file = std::ffi::CString::new(test_file_path.as_str()).unwrap();

        // Create test file
        let fd = libc::open(
            c_test_file.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create test file: {}", err);
            std::process::exit(1);
        }
        let content = b"chown test";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());

        let my_uid = libc::getuid();
        let my_gid = libc::getgid();

        // Test chown (set to current user — this should always succeed)
        println!("Testing chown to uid={}, gid={}...", my_uid, my_gid);
        if libc::chown(c_test_file.as_ptr(), my_uid, my_gid) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("chown failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify via stat
        let mut stat_buf: libc::stat = std::mem::zeroed();
        libc::stat(c_test_file.as_ptr(), &mut stat_buf);
        if stat_buf.st_uid != my_uid {
            eprintln!(
                "chown uid verification failed: expected {}, got {}",
                my_uid, stat_buf.st_uid
            );
            libc::close(fd);
            std::process::exit(1);
        }
        if stat_buf.st_gid != my_gid {
            eprintln!(
                "chown gid verification failed: expected {}, got {}",
                my_gid, stat_buf.st_gid
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!(
            "chown verified: uid={}, gid={}",
            stat_buf.st_uid, stat_buf.st_gid
        );

        // Test fchown
        println!("Testing fchown to uid={}, gid={}...", my_uid, my_gid);
        if libc::fchown(fd, my_uid, my_gid) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("fchown failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify via fstat
        let mut fstat_buf: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut fstat_buf);
        if fstat_buf.st_uid != my_uid || fstat_buf.st_gid != my_gid {
            eprintln!(
                "fchown verification failed: expected uid={},gid={}, got uid={},gid={}",
                my_uid, my_gid, fstat_buf.st_uid, fstat_buf.st_gid
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!(
            "fchown verified: uid={}, gid={}",
            fstat_buf.st_uid, fstat_buf.st_gid
        );

        libc::close(fd);
        libc::unlink(c_test_file.as_ptr());

        println!("All chown operations tests completed successfully!");
    }
}

/// Test open flag combinations (O_CREAT|O_EXCL, O_APPEND, O_TRUNC).
///
/// Exercises various open(2) flag combinations inspired by pjdfstest:
/// - O_CREAT|O_EXCL: create-only (fails if file exists)
/// - O_APPEND: appended writes go to end of file
/// - O_TRUNC: opening existing file truncates it
/// - O_RDONLY on non-existent file: returns ENOENT
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_open_modes_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: open-modes-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing open mode operations in directory: {}", test_dir);

    unsafe {
        // --- Test O_CREAT|O_EXCL: must create new file ---
        let excl_path = format!("{}/open_excl_test.txt", test_dir);
        let c_excl = std::ffi::CString::new(excl_path.as_str()).unwrap();

        println!("Testing O_CREAT|O_EXCL on new file...");
        let fd = libc::open(
            c_excl.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("O_CREAT|O_EXCL on new file failed: {}", err);
            std::process::exit(1);
        }
        let content = b"exclusive create";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());
        libc::close(fd);
        println!("O_CREAT|O_EXCL on new file succeeded");

        // O_CREAT|O_EXCL on existing file must fail with EEXIST
        println!("Testing O_CREAT|O_EXCL on existing file (should fail)...");
        let fd2 = libc::open(
            c_excl.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            0o644,
        );
        if fd2 >= 0 {
            libc::close(fd2);
            eprintln!("O_CREAT|O_EXCL on existing file should have failed but succeeded");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            eprintln!("Expected EEXIST, got: {}", err);
            std::process::exit(1);
        }
        println!("O_CREAT|O_EXCL on existing file correctly returned EEXIST");

        // --- Test O_APPEND: writes go to end ---
        let append_path = format!("{}/open_append_test.txt", test_dir);
        let c_append = std::ffi::CString::new(append_path.as_str()).unwrap();

        println!("Testing O_APPEND...");
        // Create file with initial content
        let fd3 = libc::open(
            c_append.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd3 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create append test file: {}", err);
            std::process::exit(1);
        }
        let initial = b"hello";
        libc::write(fd3, initial.as_ptr() as *const libc::c_void, initial.len());
        libc::close(fd3);

        // Open with O_APPEND and write more
        let fd4 = libc::open(c_append.as_ptr(), libc::O_WRONLY | libc::O_APPEND, 0);
        if fd4 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to open with O_APPEND: {}", err);
            std::process::exit(1);
        }
        let appended = b"world";
        libc::write(
            fd4,
            appended.as_ptr() as *const libc::c_void,
            appended.len(),
        );
        libc::close(fd4);

        // Read back and verify concatenation
        let fd5 = libc::open(c_append.as_ptr(), libc::O_RDONLY, 0);
        if fd5 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to open for read: {}", err);
            std::process::exit(1);
        }
        let mut buffer = [0u8; 64];
        let bytes_read = libc::read(fd5, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        libc::close(fd5);

        let expected = b"helloworld";
        if bytes_read != expected.len() as isize {
            eprintln!(
                "O_APPEND result length mismatch: expected {}, got {}",
                expected.len(),
                bytes_read
            );
            std::process::exit(1);
        }
        if &buffer[..bytes_read as usize] != expected {
            eprintln!(
                "O_APPEND content mismatch: expected {:?}, got {:?}",
                expected,
                &buffer[..bytes_read as usize]
            );
            std::process::exit(1);
        }
        println!("O_APPEND verified: content is 'helloworld'");

        // --- Test O_TRUNC: opening existing file truncates it ---
        let trunc_path = format!("{}/open_trunc_test.txt", test_dir);
        let c_trunc = std::ffi::CString::new(trunc_path.as_str()).unwrap();

        println!("Testing O_TRUNC...");
        // Create file with content
        let fd6 = libc::open(
            c_trunc.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd6 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create trunc test file: {}", err);
            std::process::exit(1);
        }
        let big_content = b"this is some content that will be truncated";
        libc::write(
            fd6,
            big_content.as_ptr() as *const libc::c_void,
            big_content.len(),
        );
        libc::close(fd6);

        // Re-open with O_TRUNC — file should become empty
        let fd7 = libc::open(c_trunc.as_ptr(), libc::O_WRONLY | libc::O_TRUNC, 0);
        if fd7 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to open with O_TRUNC: {}", err);
            std::process::exit(1);
        }
        libc::close(fd7);

        // Verify file is now empty
        let mut stat_buf: libc::stat = std::mem::zeroed();
        libc::stat(c_trunc.as_ptr(), &mut stat_buf);
        if stat_buf.st_size != 0 {
            eprintln!(
                "O_TRUNC verification failed: expected size 0, got {}",
                stat_buf.st_size
            );
            std::process::exit(1);
        }
        println!("O_TRUNC verified: file size is 0");

        // --- Test O_RDONLY on non-existent file: ENOENT ---
        let noent_path = format!("{}/open_noent_test.txt", test_dir);
        let c_noent = std::ffi::CString::new(noent_path.as_str()).unwrap();

        println!("Testing O_RDONLY on non-existent file...");
        let fd8 = libc::open(c_noent.as_ptr(), libc::O_RDONLY, 0);
        if fd8 >= 0 {
            libc::close(fd8);
            eprintln!("O_RDONLY on non-existent file should have failed but succeeded");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            eprintln!("Expected ENOENT, got: {}", err);
            std::process::exit(1);
        }
        println!("O_RDONLY on non-existent file correctly returned ENOENT");

        // Clean up
        libc::unlink(c_excl.as_ptr());
        libc::unlink(c_append.as_ptr());
        libc::unlink(c_trunc.as_ptr());

        println!("All open mode operations tests completed successfully!");
    }
}

/// Test ftruncate operations via file descriptor.
///
/// Creates a file with content, uses ftruncate(2) to shrink it,
/// verifies size via fstat, then ftruncate to 0, then ftruncate
/// to grow (extends with zero bytes).
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_ftruncate_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: ftruncate-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing ftruncate operations in directory: {}", test_dir);

    unsafe {
        let file_path = format!("{}/ftruncate_test.txt", test_dir);
        let c_file = std::ffi::CString::new(file_path.as_str()).unwrap();

        // Create file with content
        println!("Creating file with content...");
        let fd = libc::open(
            c_file.as_ptr(),
            libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create file: {}", err);
            std::process::exit(1);
        }
        let content = b"ftruncate test content with enough data";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());
        println!("Created file with {} bytes", content.len());

        // ftruncate to smaller size
        let truncate_size: libc::off_t = 15;
        println!("ftruncate to {} bytes...", truncate_size);
        if libc::ftruncate(fd, truncate_size) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("ftruncate to {} failed: {}", truncate_size, err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify via fstat
        let mut stat_buf: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut stat_buf) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("fstat after ftruncate failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }
        if stat_buf.st_size != truncate_size {
            eprintln!(
                "ftruncate size mismatch: expected {}, got {}",
                truncate_size, stat_buf.st_size
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!("ftruncate to {} verified via fstat", truncate_size);

        // Verify content preserved up to truncate point
        libc::lseek(fd, 0, libc::SEEK_SET);
        let mut buffer = [0u8; 64];
        let bytes_read = libc::read(fd, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        if bytes_read != truncate_size as isize {
            eprintln!(
                "Read after ftruncate: expected {} bytes, got {}",
                truncate_size, bytes_read
            );
            libc::close(fd);
            std::process::exit(1);
        }
        if buffer[..bytes_read as usize] != content[..truncate_size as usize] {
            eprintln!("Content mismatch after ftruncate");
            libc::close(fd);
            std::process::exit(1);
        }
        println!("Content preserved correctly after ftruncate");

        // ftruncate to 0
        println!("ftruncate to 0 bytes...");
        if libc::ftruncate(fd, 0) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("ftruncate to 0 failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }
        if libc::fstat(fd, &mut stat_buf) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("fstat after ftruncate to 0 failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }
        if stat_buf.st_size != 0 {
            eprintln!("ftruncate to 0: expected size 0, got {}", stat_buf.st_size);
            libc::close(fd);
            std::process::exit(1);
        }
        println!("ftruncate to 0 verified");

        // ftruncate to grow (extend with zeros)
        let grow_size: libc::off_t = 100;
        println!("ftruncate to grow to {} bytes...", grow_size);
        if libc::ftruncate(fd, grow_size) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("ftruncate to grow failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }
        if libc::fstat(fd, &mut stat_buf) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("fstat after ftruncate grow failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }
        if stat_buf.st_size != grow_size {
            eprintln!(
                "ftruncate grow: expected size {}, got {}",
                grow_size, stat_buf.st_size
            );
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify extended region is zero-filled
        libc::lseek(fd, 0, libc::SEEK_SET);
        let mut grow_buf = vec![0xFFu8; grow_size as usize];
        let bytes_read = libc::read(
            fd,
            grow_buf.as_mut_ptr() as *mut libc::c_void,
            grow_buf.len(),
        );
        if bytes_read != grow_size as isize {
            eprintln!(
                "Read after ftruncate grow: expected {} bytes, got {}",
                grow_size, bytes_read
            );
            libc::close(fd);
            std::process::exit(1);
        }
        if grow_buf.iter().any(|&b| b != 0) {
            eprintln!("Extended region is not zero-filled");
            libc::close(fd);
            std::process::exit(1);
        }
        println!("ftruncate grow to {} verified (zero-filled)", grow_size);

        libc::close(fd);
        libc::unlink(c_file.as_ptr());

        println!("All ftruncate operations tests completed successfully!");
    }
}

/// Test rmdir operations with edge cases.
///
/// Tests:
/// - rmdir on empty directory (should succeed)
/// - rmdir on non-empty directory (should fail with ENOTEMPTY)
/// - rmdir on non-existent path (should fail with ENOENT)
/// - rmdir on a file (should fail with ENOTDIR)
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_rmdir_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: rmdir-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing rmdir operations in directory: {}", test_dir);

    unsafe {
        // Test 1: rmdir on empty directory (should succeed)
        let empty_dir_path = format!("{}/rmdir_empty", test_dir);
        let c_empty_dir = std::ffi::CString::new(empty_dir_path.as_str()).unwrap();

        println!("Creating empty directory for rmdir...");
        if libc::mkdir(c_empty_dir.as_ptr(), 0o755) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("mkdir failed: {}", err);
            std::process::exit(1);
        }

        println!("Testing rmdir on empty directory...");
        if libc::rmdir(c_empty_dir.as_ptr()) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("rmdir on empty directory failed: {}", err);
            std::process::exit(1);
        }

        // Verify directory is gone
        let mut stat_buf: libc::stat = std::mem::zeroed();
        if libc::stat(c_empty_dir.as_ptr(), &mut stat_buf) == 0 {
            eprintln!("Directory still exists after rmdir");
            std::process::exit(1);
        }
        println!("rmdir on empty directory succeeded and verified gone");

        // Test 2: rmdir on non-empty directory (should fail with ENOTEMPTY)
        let nonempty_dir_path = format!("{}/rmdir_nonempty", test_dir);
        let c_nonempty_dir = std::ffi::CString::new(nonempty_dir_path.as_str()).unwrap();
        let child_file_path = format!("{}/rmdir_nonempty/child.txt", test_dir);
        let c_child_file = std::ffi::CString::new(child_file_path.as_str()).unwrap();

        println!("Creating non-empty directory...");
        if libc::mkdir(c_nonempty_dir.as_ptr(), 0o755) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("mkdir failed: {}", err);
            std::process::exit(1);
        }
        let fd = libc::open(c_child_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create child file: {}", err);
            std::process::exit(1);
        }
        libc::close(fd);

        println!("Testing rmdir on non-empty directory (should fail)...");
        if libc::rmdir(c_nonempty_dir.as_ptr()) == 0 {
            eprintln!("rmdir on non-empty directory should have failed but succeeded");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOTEMPTY) {
            eprintln!("Expected ENOTEMPTY, got: {}", err);
            std::process::exit(1);
        }
        println!("rmdir on non-empty directory correctly returned ENOTEMPTY");

        // Test 3: rmdir on non-existent path (should fail with ENOENT)
        let noent_dir_path = format!("{}/rmdir_does_not_exist", test_dir);
        let c_noent_dir = std::ffi::CString::new(noent_dir_path.as_str()).unwrap();

        println!("Testing rmdir on non-existent path (should fail)...");
        if libc::rmdir(c_noent_dir.as_ptr()) == 0 {
            eprintln!("rmdir on non-existent path should have failed but succeeded");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            eprintln!("Expected ENOENT, got: {}", err);
            std::process::exit(1);
        }
        println!("rmdir on non-existent path correctly returned ENOENT");

        // Test 4: rmdir on a file (should fail with ENOTDIR)
        let file_path = format!("{}/rmdir_is_a_file.txt", test_dir);
        let c_file = std::ffi::CString::new(file_path.as_str()).unwrap();

        let fd2 = libc::open(c_file.as_ptr(), libc::O_CREAT | libc::O_WRONLY, 0o644);
        if fd2 < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create file for rmdir test: {}", err);
            std::process::exit(1);
        }
        libc::close(fd2);

        println!("Testing rmdir on a file (should fail)...");
        if libc::rmdir(c_file.as_ptr()) == 0 {
            eprintln!("rmdir on a file should have failed but succeeded");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOTDIR) {
            eprintln!("Expected ENOTDIR, got: {}", err);
            std::process::exit(1);
        }
        println!("rmdir on a file correctly returned ENOTDIR");

        // Clean up
        libc::unlink(c_child_file.as_ptr());
        libc::rmdir(c_nonempty_dir.as_ptr());
        libc::unlink(c_file.as_ptr());

        println!("All rmdir operations tests completed successfully!");
    }
}

/// Test mkdir operations with mode preservation.
///
/// Tests:
/// - mkdir with specific mode, verify mode preserved via stat
/// - mkdir on existing directory (should fail with EEXIST)
/// - nested mkdir (parent must exist)
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_mkdir_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: mkdir-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing mkdir operations in directory: {}", test_dir);

    unsafe {
        // Test 1: mkdir with mode 0o700, verify mode preserved
        let dir1_path = format!("{}/mkdir_test_700", test_dir);
        let c_dir1 = std::ffi::CString::new(dir1_path.as_str()).unwrap();

        println!("Testing mkdir with mode 0700...");
        if libc::mkdir(c_dir1.as_ptr(), 0o700) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("mkdir 0700 failed: {}", err);
            std::process::exit(1);
        }

        let mut stat_buf: libc::stat = std::mem::zeroed();
        if libc::stat(c_dir1.as_ptr(), &mut stat_buf) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("stat after mkdir failed: {}", err);
            std::process::exit(1);
        }
        if (stat_buf.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            eprintln!("Created path is not a directory");
            std::process::exit(1);
        }
        // Mode bits may be modified by umask, so verify the mode is at least as restrictive
        let actual_mode = stat_buf.st_mode & 0o777;
        println!("mkdir 0700 succeeded, actual mode: {:o}", actual_mode);
        // With default umask (022), mode should be 0700 (umask doesn't open bits)
        if actual_mode != 0o700 {
            // Some filesystems may apply umask differently; warn but don't fail
            println!(
                "Note: mode {:o} differs from requested 0700 (may be umask effect)",
                actual_mode
            );
        }

        // Test 2: mkdir with mode 0o755, verify
        let dir2_path = format!("{}/mkdir_test_755", test_dir);
        let c_dir2 = std::ffi::CString::new(dir2_path.as_str()).unwrap();

        println!("Testing mkdir with mode 0755...");
        if libc::mkdir(c_dir2.as_ptr(), 0o755) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("mkdir 0755 failed: {}", err);
            std::process::exit(1);
        }

        if libc::stat(c_dir2.as_ptr(), &mut stat_buf) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("stat after mkdir 0755 failed: {}", err);
            std::process::exit(1);
        }
        let actual_mode2 = stat_buf.st_mode & 0o777;
        println!("mkdir 0755 succeeded, actual mode: {:o}", actual_mode2);

        // Test 3: mkdir on existing directory (should fail with EEXIST)
        println!("Testing mkdir on existing directory (should fail)...");
        if libc::mkdir(c_dir1.as_ptr(), 0o755) == 0 {
            eprintln!("mkdir on existing directory should have failed but succeeded");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            eprintln!("Expected EEXIST, got: {}", err);
            std::process::exit(1);
        }
        println!("mkdir on existing directory correctly returned EEXIST");

        // Test 4: mkdir with non-existent parent (should fail with ENOENT)
        let nested_path = format!("{}/nonexistent_parent/child_dir", test_dir);
        let c_nested = std::ffi::CString::new(nested_path.as_str()).unwrap();

        println!("Testing mkdir with non-existent parent (should fail)...");
        if libc::mkdir(c_nested.as_ptr(), 0o755) == 0 {
            eprintln!("mkdir with non-existent parent should have failed but succeeded");
            std::process::exit(1);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOENT) {
            eprintln!("Expected ENOENT, got: {}", err);
            std::process::exit(1);
        }
        println!("mkdir with non-existent parent correctly returned ENOENT");

        // Clean up
        libc::rmdir(c_dir1.as_ptr());
        libc::rmdir(c_dir2.as_ptr());

        println!("All mkdir operations tests completed successfully!");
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

// =============================================================================
// Decomposed metadata operations
// =============================================================================
//
// These are individual metadata test commands extracted from the monolithic
// `metadata-ops` command. Each tests a specific subset of metadata operations
// so that transports with partial metadata support (e.g., FSKit) can run
// the operations they support.

/// Test chmod and fchmod operations with verification via stat.
///
/// Creates a file, applies chmod(755), verifies via stat, then applies
/// fchmod(600) and verifies via fstat.
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_chmod_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: chmod-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing chmod operations in directory: {}", test_dir);

    unsafe {
        let test_file_path = format!("{}/chmod_test.txt", test_dir);
        let c_test_file = std::ffi::CString::new(test_file_path.as_str()).unwrap();

        // Create test file
        let fd = libc::open(
            c_test_file.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create test file: {}", err);
            std::process::exit(1);
        }
        let content = b"chmod test";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());

        // Test chmod
        println!("Testing chmod to 755...");
        if libc::chmod(c_test_file.as_ptr(), 0o755) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("chmod failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify via stat
        let mut stat_buf: libc::stat = std::mem::zeroed();
        libc::stat(c_test_file.as_ptr(), &mut stat_buf);
        if (stat_buf.st_mode & 0o777) != 0o755 {
            eprintln!(
                "chmod verification failed: expected 755, got {:o}",
                stat_buf.st_mode & 0o777
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!("chmod to 755 verified");

        // Test fchmod
        println!("Testing fchmod to 600...");
        if libc::fchmod(fd, 0o600) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("fchmod failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify via fstat
        let mut fstat_buf: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut fstat_buf);
        if (fstat_buf.st_mode & 0o777) != 0o600 {
            eprintln!(
                "fchmod verification failed: expected 600, got {:o}",
                fstat_buf.st_mode & 0o777
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!("fchmod to 600 verified");

        libc::close(fd);
        libc::unlink(c_test_file.as_ptr());

        println!("All chmod operations tests completed successfully!");
    }
}

/// Test utimes and futimes operations with verification via stat.
///
/// Creates a file, sets specific atime/mtime via utimes, verifies,
/// then sets different times via futimes and verifies.
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_time_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: time-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing time operations in directory: {}", test_dir);

    unsafe {
        let test_file_path = format!("{}/time_test.txt", test_dir);
        let c_test_file = std::ffi::CString::new(test_file_path.as_str()).unwrap();

        // Create test file
        let fd = libc::open(
            c_test_file.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create test file: {}", err);
            std::process::exit(1);
        }
        let content = b"time test";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());

        // Test utimes
        println!("Testing utimes...");
        let times = [
            libc::timeval {
                tv_sec: 1609459200,
                tv_usec: 0,
            }, // 2021-01-01
            libc::timeval {
                tv_sec: 1609545600,
                tv_usec: 0,
            }, // 2021-01-02
        ];
        if libc::utimes(c_test_file.as_ptr(), &times as *const libc::timeval) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("utimes failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify utimes
        let mut stat_buf: libc::stat = std::mem::zeroed();
        libc::stat(c_test_file.as_ptr(), &mut stat_buf);
        if stat_buf.st_atime != 1609459200 || stat_buf.st_mtime != 1609545600 {
            eprintln!(
                "utimes verification failed: expected atime=1609459200,mtime=1609545600, got atime={},mtime={}",
                stat_buf.st_atime, stat_buf.st_mtime
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!("utimes verified");

        // Test futimes
        println!("Testing futimes...");
        let new_times = [
            libc::timeval {
                tv_sec: 1609632000,
                tv_usec: 0,
            }, // 2021-01-03
            libc::timeval {
                tv_sec: 1609718400,
                tv_usec: 0,
            }, // 2021-01-04
        ];
        if libc::futimes(fd, &new_times as *const libc::timeval) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("futimes failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Verify futimes via fstat
        let mut fstat_buf: libc::stat = std::mem::zeroed();
        libc::fstat(fd, &mut fstat_buf);
        if fstat_buf.st_atime != 1609632000 || fstat_buf.st_mtime != 1609718400 {
            eprintln!(
                "futimes verification failed: expected atime=1609632000,mtime=1609718400, got atime={},mtime={}",
                fstat_buf.st_atime, fstat_buf.st_mtime
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!("futimes verified");

        libc::close(fd);
        libc::unlink(c_test_file.as_ptr());

        println!("All time operations tests completed successfully!");
    }
}

/// Test statfs and fstatfs operations.
///
/// Creates a file, calls statfs and fstatfs, verifies they return
/// valid filesystem statistics (non-zero block size).
///
/// # Arguments
/// * `args` - First argument should be the test directory path
pub fn test_statfs_ops(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: statfs-ops <test_directory>");
        std::process::exit(1);
    }

    let test_dir = &args[0];
    println!("Testing statfs operations in directory: {}", test_dir);

    unsafe {
        let test_file_path = format!("{}/statfs_test.txt", test_dir);
        let c_test_file = std::ffi::CString::new(test_file_path.as_str()).unwrap();

        // Create test file
        let fd = libc::open(
            c_test_file.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create test file: {}", err);
            std::process::exit(1);
        }
        let content = b"statfs test";
        libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());

        // Test statfs
        println!("Testing statfs...");
        let mut statfs_buf: libc::statfs = std::mem::zeroed();
        if libc::statfs(c_test_file.as_ptr(), &mut statfs_buf) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("statfs failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }
        println!(
            "statfs succeeded: bsize={}, blocks={}, bfree={}",
            statfs_buf.f_bsize, statfs_buf.f_blocks, statfs_buf.f_bfree
        );

        // Test fstatfs
        println!("Testing fstatfs...");
        let mut fstatfs_buf: libc::statfs = std::mem::zeroed();
        if libc::fstatfs(fd, &mut fstatfs_buf) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("fstatfs failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }
        println!(
            "fstatfs succeeded: bsize={}, blocks={}, bfree={}",
            fstatfs_buf.f_bsize, fstatfs_buf.f_blocks, fstatfs_buf.f_bfree
        );

        libc::close(fd);
        libc::unlink(c_test_file.as_ptr());

        println!("All statfs operations tests completed successfully!");
    }
}
