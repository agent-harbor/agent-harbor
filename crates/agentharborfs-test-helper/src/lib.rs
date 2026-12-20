// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem-agnostic test commands for AgentHarborFS e2e testing.
//!
//! This crate provides a set of test commands that exercise filesystem operations
//! using raw libc calls. These commands are designed to be transport-agnostic and
//! can be used for both interpose-mode and FUSE-mode testing of AgentHarborFS.
//!
//! # Module Organization
//!
//! - [`file_ops`] - Basic file operations (open, read, write, close)
//! - [`dir_ops`] - Directory operations (opendir, readdir, closedir)
//! - [`attr_ops`] - Attribute and metadata operations (stat, chmod, truncate, etc.)
//! - [`special`] - Namespace mutations and platform-specific tests
//! - [`shared_open_ops`] - One file held open several times, by one process or two
//!
//! # Usage
//!
//! Commands are typically invoked through a test helper binary that dispatches
//! to the appropriate function based on command-line arguments.

#![allow(clippy::disallowed_methods)]

use serde::{Deserialize, Serialize};

// Re-export modules
#[cfg(unix)]
pub mod attr_ops;
#[cfg(unix)]
pub mod dir_ops;
#[cfg(unix)]
pub mod file_ops;
#[cfg(unix)]
pub mod gap_ops;
#[cfg(unix)]
pub mod overlay_ops;
#[cfg(unix)]
pub mod shared_open_ops;
#[cfg(unix)]
pub mod special;

#[cfg(not(unix))]
pub mod file_ops {
    use crate::CommandResult;
    use std::io::{Read, Write};

    fn unsupported(name: &str) {
        CommandResult::failure(format!("{name} is unsupported on this platform")).print_json();
        std::process::exit(0);
    }

    /// Test basic file creation, write, and read operations using std::fs.
    pub fn test_basic_open(args: &[String]) {
        if args.is_empty() {
            eprintln!("Usage: basic-open <filename>");
            std::process::exit(1);
        }

        let filename = &args[0];
        println!("Testing basic file operations with: {}", filename);

        let test_content = b"Hello, World from interpose test!";

        // Create/overwrite the file
        println!("Creating/overwriting test file with content...");
        {
            let mut file = std::fs::File::create(filename).unwrap_or_else(|e| {
                eprintln!("Failed to create file '{}': {}", filename, e);
                std::process::exit(1);
            });
            file.write_all(test_content).unwrap_or_else(|e| {
                eprintln!("Failed to write file: {}", e);
                std::process::exit(1);
            });
        }
        println!(
            "Successfully created file with {} bytes",
            test_content.len()
        );

        // Read back the file
        println!("Reading back the created file...");
        {
            let mut file = std::fs::File::open(filename).unwrap_or_else(|e| {
                eprintln!("Failed to open file '{}': {}", filename, e);
                std::process::exit(1);
            });
            let mut buffer = vec![0u8; 100];
            let bytes_read = file.read(&mut buffer).unwrap_or_else(|e| {
                eprintln!("Failed to read file: {}", e);
                std::process::exit(1);
            });

            println!("Successfully opened and read {} bytes", bytes_read);
            if bytes_read > 0 {
                println!(
                    "First few bytes: {:?}",
                    &buffer[..std::cmp::min(10, bytes_read)]
                );
            }

            // Verify content
            if bytes_read != test_content.len() {
                eprintln!(
                    "Content length mismatch: expected {}, got {}",
                    test_content.len(),
                    bytes_read
                );
                std::process::exit(1);
            }
            if &buffer[..bytes_read] != test_content {
                eprintln!(
                    "Content mismatch: expected {:?}, got {:?}",
                    test_content,
                    &buffer[..bytes_read]
                );
                std::process::exit(1);
            }
            println!("Content verification successful!");
        }
    }

    pub fn test_large_file(_args: &[String]) {
        unsupported("large-file");
    }
    pub fn test_multiple_files(_args: &[String]) {
        unsupported("multiple-files");
    }
    pub fn test_inode64(_args: &[String]) {
        unsupported("inode64-test");
    }
    pub fn test_fopen(_args: &[String]) {
        unsupported("fopen-test");
    }
}

#[cfg(not(unix))]
pub mod dir_ops {
    use std::collections::HashSet;
    use std::io::Write;

    /// Test directory operations using std::fs.
    pub fn test_directory_operations(args: &[String]) {
        if args.is_empty() {
            eprintln!("Usage: directory-ops <directory>");
            std::process::exit(1);
        }

        let dirname = &args[0];
        println!("Testing directory operations for: {}", dirname);

        // Create test files in the directory
        println!("Creating test files in directory...");
        for (name, content) in &[
            ("file1.txt", b"content1" as &[u8]),
            ("file2.txt", b"content2"),
            ("file3.txt", b"content3"),
        ] {
            let path = format!("{}\\{}", dirname, name);
            let mut file = std::fs::File::create(&path).unwrap_or_else(|e| {
                eprintln!("Failed to create {}: {}", path, e);
                std::process::exit(1);
            });
            file.write_all(content).unwrap_or_else(|e| {
                eprintln!("Failed to write {}: {}", path, e);
                std::process::exit(1);
            });
        }
        println!("Successfully created test files in directory");

        // Read directory entries
        println!("Testing directory listing...");
        let mut entry_count = 0;
        let mut found_files = HashSet::new();
        match std::fs::read_dir(dirname) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    println!("  Found entry: {}", name);
                    found_files.insert(name);
                    entry_count += 1;
                }
            }
            Err(e) => {
                eprintln!("Failed to read directory: {}", e);
                std::process::exit(1);
            }
        }

        println!(
            "Directory operations completed successfully - found {} entries",
            entry_count
        );
    }
}

#[cfg(not(unix))]
pub mod attr_ops {
    use crate::CommandResult;
    use std::io::Write;

    pub fn test_readlink(_args: &[String]) {
        CommandResult::failure("readlink-test is unsupported on this platform").print_json();
        std::process::exit(0);
    }

    /// Test metadata operations using std::fs.
    pub fn test_metadata_operations(args: &[String]) {
        if args.is_empty() {
            eprintln!("Usage: metadata-ops <test_directory>");
            std::process::exit(1);
        }

        let test_dir = &args[0];
        println!("Testing metadata operations in directory: {}", test_dir);

        let test_file_path = format!("{}\\metadata_test.txt", test_dir);
        let test_content = b"Metadata test content";

        // Create a test file
        println!("Creating test file for metadata operations...");
        {
            let mut file = std::fs::File::create(&test_file_path).unwrap_or_else(|e| {
                eprintln!("Failed to create test file: {}", e);
                std::process::exit(1);
            });
            file.write_all(test_content).unwrap_or_else(|e| {
                eprintln!("Failed to write to test file: {}", e);
                std::process::exit(1);
            });
        }

        // Test metadata (stat equivalent)
        println!("Testing metadata...");
        let metadata = std::fs::metadata(&test_file_path).unwrap_or_else(|e| {
            eprintln!("metadata failed: {}", e);
            std::process::exit(1);
        });
        println!("metadata succeeded: size={}", metadata.len());

        // Test truncate
        println!("Testing truncate...");
        {
            let file =
                std::fs::File::options().write(true).open(&test_file_path).unwrap_or_else(|e| {
                    eprintln!("Failed to open file for truncate: {}", e);
                    std::process::exit(1);
                });
            file.set_len(10).unwrap_or_else(|e| {
                eprintln!("truncate failed: {}", e);
                std::process::exit(1);
            });
        }
        println!("truncate to 10 bytes succeeded");

        // Verify truncate worked
        let metadata = std::fs::metadata(&test_file_path).unwrap_or_else(|e| {
            eprintln!("metadata after truncate failed: {}", e);
            std::process::exit(1);
        });
        if metadata.len() != 10 {
            eprintln!(
                "truncate verification failed: expected size=10, got {}",
                metadata.len()
            );
            std::process::exit(1);
        }

        // Skip chmod/utimes/statfs (no portable equivalent on Windows)
        println!("Skipping chmod test (not portable on Windows)");
        println!("Skipping fchmod test (not portable on Windows)");
        println!("Skipping chown test (not portable on Windows)");
        println!("Skipping fchown test (not portable on Windows)");
        println!("Skipping ftruncate test (not portable on Windows)");
        println!("Skipping utimes test (not portable on Windows)");
        println!("Skipping futimes test (not portable on Windows)");
        println!("Skipping statfs test (not portable on Windows)");
        println!("Skipping fstatfs test (not portable on Windows)");

        // Clean up
        std::fs::remove_file(&test_file_path).unwrap_or_else(|e| {
            eprintln!("Failed to clean up test file: {}", e);
            std::process::exit(1);
        });

        println!("All metadata operations tests completed successfully!");
    }
}

#[cfg(not(unix))]
pub mod overlay_ops {
    pub fn test_overlay_read_lower(_args: &[String]) {
        eprintln!("overlay-read-lower is unsupported on this platform");
        std::process::exit(0);
    }
    pub fn test_overlay_copy_up(_args: &[String]) {
        eprintln!("overlay-copy-up is unsupported on this platform");
        std::process::exit(0);
    }
    pub fn test_overlay_whiteout(_args: &[String]) {
        eprintln!("overlay-whiteout is unsupported on this platform");
        std::process::exit(0);
    }
    pub fn test_overlay_readdir_merge(_args: &[String]) {
        eprintln!("overlay-readdir-merge is unsupported on this platform");
        std::process::exit(0);
    }
    pub fn test_overlay_recreate(_args: &[String]) {
        eprintln!("overlay-recreate is unsupported on this platform");
        std::process::exit(0);
    }
    pub fn test_overlay_comprehensive(_args: &[String]) {
        eprintln!("overlay-comprehensive is unsupported on this platform");
        std::process::exit(0);
    }
    pub fn test_overlay_metadata_mutation(_args: &[String]) {
        eprintln!("overlay-metadata-mutation is unsupported on this platform");
        std::process::exit(0);
    }
}

#[cfg(not(unix))]
pub mod gap_ops {}

#[cfg(not(unix))]
pub mod special {
    use std::io::{Read, Write};

    /// Test namespace mutation operations using std::fs.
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

        let file1_path = format!("{}\\file1.txt", test_dir);
        let link_path = format!("{}\\hardlink.txt", test_dir);
        let renamed_path = format!("{}\\renamed.txt", test_dir);
        let subdir_path = format!("{}\\subdir", test_dir);
        let subdir_renamed_path = format!("{}\\subdir_renamed", test_dir);

        let content1 = b"File 1 content";

        // Create initial test file
        println!("Creating initial test file...");
        {
            let mut file = std::fs::File::create(&file1_path).unwrap_or_else(|e| {
                eprintln!("Failed to create file1: {}", e);
                std::process::exit(1);
            });
            file.write_all(content1).unwrap_or_else(|e| {
                eprintln!("Failed to write file1: {}", e);
                std::process::exit(1);
            });
        }

        // Test hard link
        // WinFSP does not support hard links at the kernel driver level
        // (FileLinkInformation class 11 is not dispatched to user-mode),
        // so this operation is expected to fail on WinFSP mounts.
        println!("Testing link (hard link)...");
        let hard_link_created = match std::fs::hard_link(&file1_path, &link_path) {
            Ok(()) => {
                println!("link succeeded");
                true
            }
            Err(e) if e.raw_os_error() == Some(50) => {
                // ERROR_NOT_SUPPORTED — expected on WinFSP
                println!("link not supported on this filesystem (expected on WinFSP), continuing");
                false
            }
            Err(e) => {
                eprintln!("link failed: {}", e);
                std::process::exit(1);
            }
        };

        // Skip symlink (requires elevation on Windows)
        println!("Skipping symlink test (requires elevation on Windows)");

        // Test mkdir
        println!("Testing mkdir...");
        std::fs::create_dir(&subdir_path).unwrap_or_else(|e| {
            eprintln!("mkdir failed: {}", e);
            std::process::exit(1);
        });
        println!("mkdir succeeded");

        // Test rename (file)
        println!("Testing rename (file)...");
        std::fs::rename(&file1_path, &renamed_path).unwrap_or_else(|e| {
            eprintln!("rename failed: {}", e);
            std::process::exit(1);
        });
        println!("rename succeeded");

        // Test rename (directory)
        println!("Testing rename (directory)...");
        std::fs::rename(&subdir_path, &subdir_renamed_path).unwrap_or_else(|e| {
            eprintln!("rename directory failed: {}", e);
            std::process::exit(1);
        });
        println!("rename directory succeeded");

        // Verify the rename worked by checking the renamed file content
        {
            let mut file = std::fs::File::open(&renamed_path).unwrap_or_else(|e| {
                eprintln!("Failed to verify renamed file exists: {}", e);
                std::process::exit(1);
            });
            let mut buffer = Vec::new();
            file.read_to_end(&mut buffer).unwrap_or_else(|e| {
                eprintln!("Failed to read renamed file: {}", e);
                std::process::exit(1);
            });
            if buffer != content1 {
                eprintln!(
                    "Renamed file content mismatch: expected {:?}, got {:?}",
                    content1, buffer
                );
                std::process::exit(1);
            }
        }
        println!("Renamed file verified successfully");

        // Test unlink
        if hard_link_created {
            println!("Testing unlink...");
            std::fs::remove_file(&link_path).unwrap_or_else(|e| {
                eprintln!("unlink failed: {}", e);
                std::process::exit(1);
            });
            println!("unlink succeeded");
        } else {
            // Exercise unlink on the renamed file instead
            println!("Testing unlink (on renamed file, since hard link was not created)...");
            std::fs::remove_file(&renamed_path).unwrap_or_else(|e| {
                eprintln!("unlink failed: {}", e);
                std::process::exit(1);
            });
            println!("unlink succeeded");
        }

        // Clean up remaining files
        let _ = std::fs::remove_file(&renamed_path);
        let _ = std::fs::remove_dir(&subdir_renamed_path);

        println!("All namespace mutation operations tests completed successfully!");
    }
}

/// Result type for test command execution.
///
/// This type is designed to be JSON-serializable for easy parsing by test harnesses.
/// Commands should return this type to communicate their success/failure status
/// along with any relevant output data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    /// Whether the command succeeded
    pub success: bool,

    /// Human-readable message describing the result
    pub message: String,

    /// Optional structured data from the command (JSON-serializable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,

    /// Error code if the command failed (typically errno)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<i32>,
}

impl CommandResult {
    /// Create a successful result with a message
    pub fn success(message: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
            data: None,
            error_code: None,
        }
    }

    /// Create a successful result with a message and data
    pub fn success_with_data(message: impl Into<String>, data: serde_json::Value) -> Self {
        Self {
            success: true,
            message: message.into(),
            data: Some(data),
            error_code: None,
        }
    }

    /// Create a failure result with a message
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
            data: None,
            error_code: None,
        }
    }

    /// Create a failure result with a message and error code
    pub fn failure_with_code(message: impl Into<String>, error_code: i32) -> Self {
        Self {
            success: false,
            message: message.into(),
            data: None,
            error_code: Some(error_code),
        }
    }

    /// Print the result as JSON to stdout
    pub fn print_json(&self) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            println!("{}", json);
        }
    }
}

/// Exit status of a command that cannot run on this transport because the
/// transport lacks what the command needs (for example a way to give two
/// processes different views of one path). 77 is the status Automake's test
/// harness reads as "skipped"
/// (<https://www.gnu.org/software/automake/manual/html_node/Scripts_002dbased-Testsuites.html>).
///
/// The shared suite records such a case as skipped, with the reason the
/// command printed, so it is visible in the skip report instead of passing.
pub const EXIT_UNAVAILABLE: i32 = 77;

/// The prefix of the line [`report_unavailable`] prints on stdout; the text
/// after it is the reason.
pub const UNAVAILABLE_PREFIX: &str = "UNAVAILABLE: ";

/// Report that `command` cannot run on this transport, and why, then exit
/// with [`EXIT_UNAVAILABLE`].
pub fn report_unavailable(command: &str, reason: &str) -> ! {
    println!("{UNAVAILABLE_PREFIX}{command}: {reason}");
    std::process::exit(EXIT_UNAVAILABLE);
}

/// List of all available test commands.
///
/// This is useful for displaying help information and for test harnesses
/// to enumerate available tests.
pub fn available_commands() -> Vec<&'static str> {
    // `mut` is needed on macOS where we push fsevents-test; unused on other platforms.
    #[allow(unused_mut)]
    let mut commands = vec![
        // File operations
        "basic-open",
        "large-file",
        "multiple-files",
        "inode64-test",
        "fopen-test",
        // Directory operations
        "directory-ops",
        // Attribute operations
        "readlink-test",
        "metadata-ops",
        // Special/namespace operations
        "namespace-ops",
        "symlink-ops",
        "rename-ops",
        "unlink-ops",
        "truncate-ops",
        // Decomposed metadata operations
        "chmod-ops",
        "chown-ops",
        "time-ops",
        "statfs-ops",
        // pjdfstest-inspired operations
        "open-modes-ops",
        "ftruncate-ops",
        "rmdir-ops",
        "mkdir-ops",
        // Dirfd resolution tests (T25 series)
        "--test-t25-1",
        "--test-t25-2",
        "--test-t25-3",
        "--test-t25-4",
        "--test-t25-5",
        "--test-t25-6",
        "--test-t25-7",
        "--test-t25-8",
        "--test-t25-9",
        "--test-t25-10",
        "--test-t25-11",
        "--test-t25-12",
        "--test-t25-13",
        "--test-t25-14",
        "--test-t25-15",
        // Extended attributes, ACLs, and flags tests
        "test-xattr-roundtrip",
        "test-acl-operations",
        "test-file-flags",
        "test-copyfile-clonefile",
        "test-getattrlist",
        // Event notification tests
        "kqueue-doorbell-test",
        "collision-hygiene-test",
        "kevent-test",
        // Lifecycle tests
        "lifecycle-fd-close-test",
        "lifecycle-process-exit-test",
        "lifecycle-daemon-restart-test",
        // Misc
        "unicode-test",
        "dummy",
    ];

    #[cfg(target_os = "macos")]
    commands.push("fsevents-test");

    commands
}
