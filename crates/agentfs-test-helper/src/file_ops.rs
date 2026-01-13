// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! File operations test commands.
//!
//! This module provides test commands for basic file operations:
//! - Creating, opening, reading, and writing files
//! - Testing various file open modes (libc open, fopen)
//! - Handling large files and multiple files

use std::fs;
use std::io::Read;

/// Test basic file creation, write, and read operations.
///
/// Creates a test file with content, writes to it, reads it back, and verifies
/// the content matches. Uses raw libc calls to test filesystem interposition.
///
/// # Arguments
/// * `args` - First argument should be the filename to test with
pub fn test_basic_open(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: basic-open <filename>");
        std::process::exit(1);
    }

    let filename = &args[0];
    println!("Testing basic file operations with: {}", filename);

    // Create or overwrite the file using interposed functions
    println!("Creating/overwriting test file with content...");
    unsafe {
        let c_filename = std::ffi::CString::new(filename.as_str()).unwrap();
        let test_content = b"Hello, World from interpose test!";

        // Create/truncate file using interposed open
        let fd = libc::open(
            c_filename.as_ptr(),
            libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC,
            0o644,
        );
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to create file '{}': {}", filename, err);
            std::process::exit(1);
        }

        // Write content using interposed write
        let bytes_written = libc::write(
            fd,
            test_content.as_ptr() as *const libc::c_void,
            test_content.len(),
        );
        if bytes_written < 0 || bytes_written as usize != test_content.len() {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to write file: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        // Close file
        if libc::close(fd) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to close file after write: {}", err);
            std::process::exit(1);
        }

        println!(
            "Successfully created file with {} bytes",
            test_content.len()
        );
    }

    // Now read back the file using interposed functions
    println!("Reading back the created file...");
    unsafe {
        let c_filename = std::ffi::CString::new(filename.as_str()).unwrap();

        // Open file using interposed open
        let fd = libc::open(c_filename.as_ptr(), libc::O_RDONLY, 0);
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to open file '{}': {}", filename, err);
            std::process::exit(1);
        }

        let mut buffer = [0u8; 100];

        // Read file using interposed read
        let bytes_read = libc::read(fd, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        if bytes_read < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to read file: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        println!("Successfully opened and read {} bytes", bytes_read);
        if bytes_read > 0 {
            println!(
                "First few bytes: {:?}",
                &buffer[..std::cmp::min(10, bytes_read as usize)]
            );
        }

        // Verify content matches what we wrote
        let expected_content = b"Hello, World from interpose test!";
        if bytes_read as usize != expected_content.len() {
            eprintln!(
                "Content length mismatch: expected {}, got {}",
                expected_content.len(),
                bytes_read
            );
            libc::close(fd);
            std::process::exit(1);
        }
        if &buffer[..bytes_read as usize] != expected_content {
            eprintln!(
                "Content mismatch: expected {:?}, got {:?}",
                expected_content,
                &buffer[..bytes_read as usize]
            );
            libc::close(fd);
            std::process::exit(1);
        }
        println!("Content verification successful!");

        // Close the file
        if libc::close(fd) < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Failed to close file: {}", err);
            std::process::exit(1);
        }
    }
}

/// Test reading a large file.
///
/// Opens a file and reads up to 10KB, verifying the content follows
/// a sequential byte pattern.
///
/// # Arguments
/// * `args` - First argument should be the filename to test with
pub fn test_large_file(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: large-file <filename>");
        std::process::exit(1);
    }

    let filename = &args[0];
    println!("Testing large file: {}", filename);

    unsafe {
        let c_filename = std::ffi::CString::new(filename.as_str()).unwrap();
        let fd = libc::open(c_filename.as_ptr(), libc::O_RDONLY, 0);
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Open failed: {}", err);
            std::process::exit(1);
        }

        let mut buffer = vec![0u8; 10240]; // 10KB buffer
        let bytes_read = libc::read(fd, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
        if bytes_read < 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("Read failed: {}", err);
            libc::close(fd);
            std::process::exit(1);
        }

        println!("Successfully read {} bytes", bytes_read);
        // Verify content pattern (sequential bytes)
        let mut all_correct = true;
        for (i, b) in buffer.iter().take(bytes_read as usize).enumerate() {
            if *b != (i % 256) as u8 {
                all_correct = false;
                break;
            }
        }
        if all_correct {
            println!("Content verification passed");
        } else {
            println!(
                "Content verification failed - first few bytes: {:?}",
                &buffer[..std::cmp::min(10, bytes_read as usize)]
            );
        }

        libc::close(fd);
    }
}

/// Test opening and reading multiple files in a directory.
///
/// Iterates through all files in the given directory, opening each one
/// and reading a small amount of data.
///
/// # Arguments
/// * `args` - First argument should be the directory path
pub fn test_multiple_files(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: multiple-files <directory>");
        std::process::exit(1);
    }

    let dirname = &args[0];
    println!("Testing multiple file opens in directory: {}", dirname);

    match fs::read_dir(dirname) {
        Ok(entries) => {
            let mut opened_count = 0;
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    unsafe {
                        let c_path =
                            std::ffi::CString::new(path.to_string_lossy().as_ref()).unwrap();
                        let fd = libc::open(c_path.as_ptr(), libc::O_RDONLY, 0);
                        if fd < 0 {
                            let err = std::io::Error::last_os_error();
                            eprintln!("  Open failed for {}: {}", path.display(), err);
                            std::process::exit(1);
                        }

                        let mut buffer = [0u8; 10];
                        let n =
                            libc::read(fd, buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
                        if n < 0 {
                            let err = std::io::Error::last_os_error();
                            eprintln!("  Read failed for {}: {}", path.display(), err);
                            libc::close(fd);
                            std::process::exit(1);
                        }

                        println!(
                            "  Successfully opened and read {} bytes from {}",
                            n,
                            path.display()
                        );
                        opened_count += 1;
                        libc::close(fd);
                    }
                }
            }
            if opened_count > 0 {
                println!("Opened multiple files successfully");
            } else {
                eprintln!("No files found in directory");
                std::process::exit(1);
            }
        }
        Err(e) => {
            eprintln!("Failed to read directory {}: {}", dirname, e);
            std::process::exit(1);
        }
    }
}

/// Test _INODE64 variant file operations.
///
/// Uses Rust's standard library File API which on macOS uses the _INODE64
/// variants of stat functions. This tests that both regular and _INODE64
/// variants are properly intercepted.
///
/// # Arguments
/// * `args` - First argument should be the filename to test with
pub fn test_inode64(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: inode64-test <filename>");
        std::process::exit(1);
    }

    let filename = &args[0];
    println!("Testing _INODE64 variant for: {}", filename);

    // This will test that both regular and _INODE64 variants are intercepted
    match fs::File::open(filename) {
        Ok(mut file) => {
            let mut buffer = [0u8; 50];
            match file.read(&mut buffer) {
                Ok(n) => {
                    println!("Successfully read {} bytes using _INODE64 variant", n);
                }
                Err(e) => {
                    println!("Read failed: {}", e);
                }
            }
        }
        Err(e) => {
            println!("Open failed: {}", e);
        }
    }
}

/// Test fopen/fread/fclose operations.
///
/// Uses libc's fopen family of functions to test stdio-level file operations.
///
/// # Arguments
/// * `args` - First argument should be the filename to test with
pub fn test_fopen(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: fopen-test <filename>");
        std::process::exit(1);
    }

    let filename = &args[0];
    println!("Testing fopen for: {}", filename);

    // Use libc directly to test fopen interception
    unsafe {
        let c_filename = std::ffi::CString::new(filename.as_str()).unwrap();
        let mode = std::ffi::CString::new("r").unwrap();

        let file_ptr = libc::fopen(c_filename.as_ptr(), mode.as_ptr());
        if file_ptr.is_null() {
            eprintln!("fopen failed");
            std::process::exit(1);
        } else {
            // Try to read some data
            let mut buffer = [0i8; 100];
            let result = libc::fread(
                buffer.as_mut_ptr() as *mut libc::c_void,
                1,
                buffer.len(),
                file_ptr,
            );
            if result > 0 {
                println!("Successfully opened with fopen");
            } else {
                eprintln!("fread failed");
                std::process::exit(1);
            }

            libc::fclose(file_ptr);
        }
    }
}
