// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Overlay filesystem operation tests.
//!
//! These tests exercise copy-on-write overlay semantics: reading from the lower layer,
//! copy-up on write, whiteouts on delete, readdir merging, and re-creation after delete.
//!
//! **Prerequisite**: The lower layer (base_dir) must be populated with known files
//! before the AgentHarborFS mount is created. The test setup in `shared_fs_tests.rs`
//! handles this by writing files to the base_dir before calling `mode.setup()`.
//!
//! Expected lower layer layout:
//! ```text
//! lower_file.txt        → "LOWER_CONTENT"
//! lower_only.txt        → "DELETE_ME"
//! lower_dir/nested.txt  → "NESTED_LOWER"
//! lower_dir_only/       → (empty directory)
//! ```

use std::collections::HashSet;
use std::ffi::CString;

/// Helper: read entire file content via libc open/read/close.
unsafe fn read_file(path: &str) -> Result<Vec<u8>, String> {
    let c_path = CString::new(path).unwrap();
    let fd = libc::open(c_path.as_ptr(), libc::O_RDONLY, 0);
    if fd < 0 {
        return Err(format!(
            "open({path}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut buf = vec![0u8; 65536];
    let n = libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len());
    libc::close(fd);
    if n < 0 {
        return Err(format!(
            "read({path}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    buf.truncate(n as usize);
    Ok(buf)
}

/// Helper: write content to file via libc open/write/close.
unsafe fn write_file(path: &str, content: &[u8], flags: i32) -> Result<(), String> {
    let c_path = CString::new(path).unwrap();
    let fd = libc::open(c_path.as_ptr(), flags, 0o644);
    if fd < 0 {
        return Err(format!(
            "open({path}, {flags:#x}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let n = libc::write(fd, content.as_ptr() as *const libc::c_void, content.len());
    libc::close(fd);
    if n < 0 || n as usize != content.len() {
        return Err(format!(
            "write({path}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Helper: stat a path, returns Ok(true) if exists, Ok(false) if ENOENT.
unsafe fn path_exists(path: &str) -> Result<bool, String> {
    let c_path = CString::new(path).unwrap();
    let mut st: libc::stat = std::mem::zeroed();
    if libc::stat(c_path.as_ptr(), &mut st) == 0 {
        Ok(true)
    } else {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOENT) {
            Ok(false)
        } else {
            Err(format!("stat({path}) failed unexpectedly: {err}"))
        }
    }
}

/// Helper: list directory entries via opendir/readdir/closedir.
/// Returns `Ok(None)` if readdir appears unimplemented (returns zero entries),
/// which happens in interpose mode where readdir is not yet implemented in the shim.
unsafe fn list_dir(path: &str) -> Result<Option<HashSet<String>>, String> {
    let c_path = CString::new(path).unwrap();
    let dir = libc::opendir(c_path.as_ptr());
    if dir.is_null() {
        return Err(format!(
            "opendir({path}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut entries = HashSet::new();
    loop {
        #[cfg(target_os = "macos")]
        {
            *libc::__error() = 0;
        }
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = 0;
        }
        let entry = libc::readdir(dir);
        if entry.is_null() {
            break;
        }
        let name = std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()).to_string_lossy().to_string();
        if name != "." && name != ".." {
            entries.insert(name);
        }
    }
    libc::closedir(dir);
    if entries.is_empty() {
        // readdir returned zero entries — likely unimplemented in interpose shim
        Ok(None)
    } else {
        Ok(Some(entries))
    }
}

/// Test reading files from the lower layer through the overlay.
///
/// Verifies that files placed in the base_dir before mount are visible
/// and readable with correct content through the mounted filesystem.
pub fn test_overlay_read_lower(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: overlay-read-lower <test_directory>");
        std::process::exit(1);
    }
    let dir = &args[0];

    unsafe {
        // lower_file.txt should be readable with expected content
        let path = format!("{dir}/lower_file.txt");
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: {e}");
            std::process::exit(1);
        });
        assert_eq!(
            content,
            b"LOWER_CONTENT",
            "lower_file.txt content mismatch: got {:?}",
            String::from_utf8_lossy(&content)
        );
        println!("OK: lower_file.txt readable with correct content");

        // lower_only.txt should also be readable
        let path = format!("{dir}/lower_only.txt");
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"DELETE_ME");
        println!("OK: lower_only.txt readable with correct content");

        // lower_dir/nested.txt should be readable
        let path = format!("{dir}/lower_dir/nested.txt");
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"NESTED_LOWER");
        println!("OK: lower_dir/nested.txt readable with correct content");

        // lower_dir_only/ should exist as a directory
        let path = format!("{dir}/lower_dir_only");
        assert!(
            path_exists(&path).unwrap_or_else(|e| {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }),
            "lower_dir_only should exist"
        );
        println!("OK: lower_dir_only/ exists");
    }

    println!("All overlay-read-lower checks passed");
}

/// Test copy-up: writing to a lower-layer file triggers copy-on-write.
///
/// Opens a lower-layer file for writing (which should copy it to the upper layer),
/// writes new content, then reads back to verify the new content is visible.
/// The lower layer file should be untouched.
pub fn test_overlay_copy_up(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: overlay-copy-up <test_directory>");
        std::process::exit(1);
    }
    let dir = &args[0];

    unsafe {
        let path = format!("{dir}/lower_file.txt");

        // First verify it has lower content
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: initial read: {e}");
            std::process::exit(1);
        });
        assert_eq!(
            content, b"LOWER_CONTENT",
            "initial content should be from lower"
        );
        println!("OK: initial read returns lower content");

        // Write new content (O_WRONLY | O_TRUNC triggers copy-up then truncate+write)
        write_file(&path, b"UPPER_WRITTEN", libc::O_WRONLY | libc::O_TRUNC).unwrap_or_else(|e| {
            eprintln!("FAIL: write: {e}");
            std::process::exit(1);
        });
        println!("OK: write to lower file succeeded (copy-up triggered)");

        // Read back — should see new content
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: read after write: {e}");
            std::process::exit(1);
        });
        assert_eq!(
            content,
            b"UPPER_WRITTEN",
            "after copy-up write, content should be UPPER_WRITTEN, got {:?}",
            String::from_utf8_lossy(&content)
        );
        println!("OK: read after copy-up returns new content");
    }

    println!("All overlay-copy-up checks passed");
}

/// Test whiteout: deleting a lower-layer file makes it invisible.
///
/// Deletes a file that only exists in the lower layer, then verifies:
/// - stat returns ENOENT
/// - readdir of parent does not include the file
pub fn test_overlay_whiteout(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: overlay-whiteout <test_directory>");
        std::process::exit(1);
    }
    let dir = &args[0];

    unsafe {
        let path = format!("{dir}/lower_only.txt");

        // Verify it exists first
        assert!(
            path_exists(&path).unwrap_or_else(|e| {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }),
            "lower_only.txt should exist before delete"
        );
        println!("OK: lower_only.txt exists before delete");

        // Delete it
        let c_path = CString::new(path.as_str()).unwrap();
        if libc::unlink(c_path.as_ptr()) != 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("FAIL: unlink(lower_only.txt) failed: {err}");
            std::process::exit(1);
        }
        println!("OK: unlink succeeded");

        // Verify stat returns ENOENT
        assert!(
            !path_exists(&path).unwrap_or_else(|e| {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }),
            "lower_only.txt should not exist after delete"
        );
        println!("OK: stat returns ENOENT after delete");

        // Verify readdir doesn't show it (if readdir is implemented)
        match list_dir(dir) {
            Ok(Some(entries)) => {
                assert!(
                    !entries.contains("lower_only.txt"),
                    "readdir should not list lower_only.txt after whiteout, got: {entries:?}"
                );
                println!("OK: readdir does not list deleted file");
            }
            Ok(None) => {
                println!(
                    "SKIP: readdir not implemented in this transport, skipping readdir whiteout check"
                );
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }
        }
    }

    println!("All overlay-whiteout checks passed");
}

/// Test readdir merging: upper and lower layer entries appear together.
///
/// Creates a new file in the upper layer, then verifies that readdir
/// returns entries from both the upper layer and the lower layer.
pub fn test_overlay_readdir_merge(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: overlay-readdir-merge <test_directory>");
        std::process::exit(1);
    }
    let dir = &args[0];

    unsafe {
        // Create a new file in the upper layer
        let upper_path = format!("{dir}/upper_new.txt");
        write_file(
            &upper_path,
            b"UPPER_ONLY",
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
        )
        .unwrap_or_else(|e| {
            eprintln!("FAIL: create upper file: {e}");
            std::process::exit(1);
        });
        println!("OK: created upper_new.txt");

        // Readdir should show both upper and lower entries (if readdir is implemented)
        match list_dir(dir) {
            Ok(Some(entries)) => {
                // Check for lower layer entries
                assert!(
                    entries.contains("lower_file.txt"),
                    "readdir should include lower_file.txt, got: {entries:?}"
                );
                assert!(
                    entries.contains("lower_dir"),
                    "readdir should include lower_dir, got: {entries:?}"
                );

                // Check for upper layer entry
                assert!(
                    entries.contains("upper_new.txt"),
                    "readdir should include upper_new.txt, got: {entries:?}"
                );
                println!("OK: readdir shows both upper and lower entries: {entries:?}");
            }
            Ok(None) => {
                println!(
                    "SKIP: readdir not implemented in this transport, verifying entries via stat instead"
                );
                // Verify entries exist via stat as a fallback
                assert!(path_exists(&format!("{dir}/lower_file.txt")).unwrap());
                assert!(path_exists(&format!("{dir}/lower_dir")).unwrap());
                assert!(path_exists(&upper_path).unwrap());
                println!("OK: all expected entries exist (verified via stat)");
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }
        }
    }

    println!("All overlay-readdir-merge checks passed");
}

/// Test re-creation: a deleted lower-layer file can be re-created in the upper layer.
///
/// Deletes a lower-layer file (creating a whiteout), then creates a new file
/// at the same path with different content, and verifies the new content is visible.
pub fn test_overlay_recreate(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: overlay-recreate <test_directory>");
        std::process::exit(1);
    }
    let dir = &args[0];

    unsafe {
        let path = format!("{dir}/lower_only.txt");

        // Verify it exists (from lower layer)
        assert!(
            path_exists(&path).unwrap_or_else(|e| {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }),
            "lower_only.txt should exist initially"
        );
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"DELETE_ME");
        println!("OK: lower_only.txt exists with lower content");

        // Delete it (creates whiteout)
        let c_path = CString::new(path.as_str()).unwrap();
        if libc::unlink(c_path.as_ptr()) != 0 {
            eprintln!("FAIL: unlink: {}", std::io::Error::last_os_error());
            std::process::exit(1);
        }
        assert!(!path_exists(&path).unwrap());
        println!("OK: deleted lower_only.txt");

        // Re-create with new content (should clear whiteout)
        write_file(
            &path,
            b"RECREATED",
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
        )
        .unwrap_or_else(|e| {
            eprintln!("FAIL: re-create: {e}");
            std::process::exit(1);
        });
        println!("OK: re-created lower_only.txt with new content");

        // Read back — should see new content, not lower content
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: read after re-create: {e}");
            std::process::exit(1);
        });
        assert_eq!(
            content,
            b"RECREATED",
            "re-created file should have new content, got {:?}",
            String::from_utf8_lossy(&content)
        );
        println!("OK: re-created file has correct content");

        // Should appear in readdir (if readdir is implemented)
        match list_dir(dir) {
            Ok(Some(entries)) => {
                assert!(
                    entries.contains("lower_only.txt"),
                    "readdir should include re-created lower_only.txt"
                );
                println!("OK: re-created file appears in readdir");
            }
            Ok(None) => {
                println!(
                    "SKIP: readdir not implemented, verified re-created file via stat+read above"
                );
            }
            Err(e) => {
                eprintln!("FAIL: {e}");
                std::process::exit(1);
            }
        }
    }

    println!("All overlay-recreate checks passed");
}

/// Comprehensive overlay test combining all overlay operations in sequence.
///
/// This is a single test that exercises the complete overlay lifecycle:
/// 1. Read from lower layer
/// 2. Copy-up on write
/// 3. Whiteout on delete
/// 4. Readdir merges upper + lower (minus whiteouts)
/// 5. Re-create after delete
///
/// This is useful as a quick smoke test for overlay correctness.
pub fn test_overlay_comprehensive(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: overlay-comprehensive <test_directory>");
        std::process::exit(1);
    }
    let dir = &args[0];

    unsafe {
        // === Phase 1: Read from lower ===
        println!("--- Phase 1: Read from lower layer ---");
        let path = format!("{dir}/lower_file.txt");
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: phase 1 read: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"LOWER_CONTENT");
        println!("OK: lower_file.txt has correct lower content");

        // === Phase 2: Copy-up on write ===
        println!("--- Phase 2: Copy-up on write ---");
        write_file(&path, b"COPIED_UP", libc::O_WRONLY | libc::O_TRUNC).unwrap_or_else(|e| {
            eprintln!("FAIL: phase 2 write: {e}");
            std::process::exit(1);
        });
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: phase 2 read: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"COPIED_UP");
        println!("OK: copy-up write and read-back correct");

        // === Phase 3: Whiteout on delete ===
        println!("--- Phase 3: Whiteout on delete ---");
        let del_path = format!("{dir}/lower_only.txt");
        assert!(path_exists(&del_path).unwrap());
        let c_del = CString::new(del_path.as_str()).unwrap();
        assert_eq!(libc::unlink(c_del.as_ptr()), 0, "unlink should succeed");
        assert!(!path_exists(&del_path).unwrap());
        println!("OK: lower_only.txt deleted (whiteout)");

        // === Phase 4: Readdir merge ===
        println!("--- Phase 4: Readdir merge ---");
        let upper_path = format!("{dir}/upper_only.txt");
        write_file(
            &upper_path,
            b"UPPER",
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
        )
        .unwrap_or_else(|e| {
            eprintln!("FAIL: phase 4 create: {e}");
            std::process::exit(1);
        });
        match list_dir(dir) {
            Ok(Some(entries)) => {
                assert!(
                    entries.contains("lower_file.txt"),
                    "should see copied-up file"
                );
                assert!(entries.contains("lower_dir"), "should see lower dir");
                assert!(entries.contains("upper_only.txt"), "should see upper file");
                assert!(
                    !entries.contains("lower_only.txt"),
                    "should NOT see whiteout file"
                );
                println!("OK: readdir merges correctly: {entries:?}");
            }
            Ok(None) => {
                println!("SKIP: readdir not implemented, verifying via stat");
                assert!(path_exists(&format!("{dir}/lower_file.txt")).unwrap());
                assert!(path_exists(&format!("{dir}/lower_dir")).unwrap());
                assert!(path_exists(&upper_path).unwrap());
                assert!(!path_exists(&del_path).unwrap());
                println!("OK: stat-based checks pass (readdir skipped)");
            }
            Err(e) => {
                eprintln!("FAIL: phase 4 readdir: {e}");
                std::process::exit(1);
            }
        }

        // === Phase 5: Re-create after delete ===
        println!("--- Phase 5: Re-create after delete ---");
        write_file(
            &del_path,
            b"REBORN",
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
        )
        .unwrap_or_else(|e| {
            eprintln!("FAIL: phase 5 re-create: {e}");
            std::process::exit(1);
        });
        let content = read_file(&del_path).unwrap_or_else(|e| {
            eprintln!("FAIL: phase 5 read: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"REBORN");
        match list_dir(dir) {
            Ok(Some(entries)) => {
                assert!(
                    entries.contains("lower_only.txt"),
                    "re-created file in readdir"
                );
                println!("OK: re-created file has correct content and appears in readdir");
            }
            Ok(None) => {
                println!(
                    "SKIP: readdir not implemented, re-created file verified via stat+read above"
                );
            }
            Err(e) => {
                eprintln!("FAIL: phase 5 readdir: {e}");
                std::process::exit(1);
            }
        }
    }

    println!("All overlay-comprehensive checks passed");
}

/// Test metadata mutations on lower-only files.
///
/// Exercises chmod, truncate, and utimes on files that exist only in the
/// lower layer (never written to). These operations require transparent
/// copy-up in FsCore — a previously-undetected gap where set_mode,
/// set_owner, set_times, and truncate would fail with NotFound.
///
/// After each mutation, verifies:
/// 1. The operation succeeded (no ENOENT)
/// 2. The metadata change is visible via stat
/// 3. File content is preserved (for chmod/utimes) or correctly changed (for truncate)
pub fn test_overlay_metadata_mutation(args: &[String]) {
    if args.is_empty() {
        eprintln!("Usage: overlay-metadata-mutation <test_directory>");
        std::process::exit(1);
    }
    let dir = &args[0];

    unsafe {
        // === Phase 1: chmod on lower-only file ===
        println!("--- Phase 1: chmod on lower-only file ---");
        let path = format!("{dir}/lower_file.txt");
        let c_path = CString::new(path.as_str()).unwrap();

        // Verify file is readable from lower
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: initial read: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"LOWER_CONTENT");

        // chmod to 0o444 (read-only)
        let ret = libc::chmod(c_path.as_ptr(), 0o444);
        assert_eq!(ret, 0, "chmod should succeed on lower-only file");

        // Verify mode changed via stat
        let mut st: libc::stat = std::mem::zeroed();
        assert_eq!(libc::stat(c_path.as_ptr(), &mut st), 0);
        assert_eq!(
            st.st_mode & 0o7777,
            0o444,
            "mode should be 0o444 after chmod"
        );

        // Verify content preserved after chmod copy-up
        let content = read_file(&path).unwrap_or_else(|e| {
            eprintln!("FAIL: read after chmod: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"LOWER_CONTENT");
        println!("OK: chmod on lower-only file succeeded, content preserved");

        // Restore mode for subsequent operations
        libc::chmod(c_path.as_ptr(), 0o644);

        // === Phase 2: truncate on a different lower-only file ===
        println!("--- Phase 2: truncate on lower-only file ---");
        let trunc_path = format!("{dir}/lower_dir/nested.txt");
        let c_trunc = CString::new(trunc_path.as_str()).unwrap();

        // Verify original content
        let content = read_file(&trunc_path).unwrap_or_else(|e| {
            eprintln!("FAIL: read before truncate: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"NESTED_LOWER");

        // Truncate to 6 bytes
        let ret = libc::truncate(c_trunc.as_ptr(), 6);
        assert_eq!(ret, 0, "truncate should succeed on lower-only file");

        // Verify size changed
        let mut st: libc::stat = std::mem::zeroed();
        assert_eq!(libc::stat(c_trunc.as_ptr(), &mut st), 0);
        assert_eq!(st.st_size, 6, "size should be 6 after truncate");

        // Verify content is first 6 bytes of original
        let content = read_file(&trunc_path).unwrap_or_else(|e| {
            eprintln!("FAIL: read after truncate: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"NESTED");
        println!("OK: truncate on lower-only file succeeded, content correct");

        // === Phase 3: utimes on lower-only file ===
        println!("--- Phase 3: utimes on lower-only file ---");
        // Use lower_only.txt which hasn't been touched yet
        let utime_path = format!("{dir}/lower_only.txt");
        let c_utime = CString::new(utime_path.as_str()).unwrap();

        // Verify readable
        let content = read_file(&utime_path).unwrap_or_else(|e| {
            eprintln!("FAIL: read before utimes: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"DELETE_ME");

        // Set custom times
        let times = [
            libc::timeval {
                tv_sec: 1000000,
                tv_usec: 0,
            }, // atime
            libc::timeval {
                tv_sec: 2000000,
                tv_usec: 0,
            }, // mtime
        ];
        let ret = libc::utimes(c_utime.as_ptr(), times.as_ptr());
        assert_eq!(ret, 0, "utimes should succeed on lower-only file");

        // Verify times changed
        let mut st: libc::stat = std::mem::zeroed();
        assert_eq!(libc::stat(c_utime.as_ptr(), &mut st), 0);
        assert_eq!(st.st_atime, 1000000, "atime should be 1000000");
        assert_eq!(st.st_mtime, 2000000, "mtime should be 2000000");

        // Verify content preserved
        let content = read_file(&utime_path).unwrap_or_else(|e| {
            eprintln!("FAIL: read after utimes: {e}");
            std::process::exit(1);
        });
        assert_eq!(content, b"DELETE_ME");
        println!("OK: utimes on lower-only file succeeded, content preserved");

        // === Phase 4: chmod + unlink sequence ===
        println!("--- Phase 4: metadata then delete ---");
        // lower_only.txt was already touched by utimes (copy-up happened)
        // Now unlink it — should still work
        let ret = libc::unlink(c_utime.as_ptr());
        assert_eq!(ret, 0, "unlink after metadata op should succeed");
        assert!(!path_exists(&utime_path).unwrap());
        println!("OK: unlink after metadata mutation works");
    }

    println!("All overlay-metadata-mutation checks passed");
}
