// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test binaries use eprintln! for user-facing messages
#![allow(clippy::disallowed_methods)]

//! Cross-platform test helper binary for AgentHarborFS e2e tests.
//!
//! On macOS: Supports both platform-agnostic and macOS-specific tests.
//! On Linux: Supports platform-agnostic tests only (used for FUSE testing).

#[cfg(target_os = "macos")]
use agentharborfs_e2e_tests::macos;

#[cfg(unix)]
use agentharborfs_e2e_tests::dirfd_tests;

// Use filesystem-agnostic test commands from agentharborfs-test-helper (all platforms)
#[cfg(unix)]
use agentharborfs_test_helper::shared_open_ops;
use agentharborfs_test_helper::{attr_ops, dir_ops, file_ops, overlay_ops, special};

fn main() {
    // On Windows, load the interpose shim DLL if configured via env var.
    // This allows the DLL's ctor to run, which connects to the daemon and
    // installs filesystem hooks before any test commands execute.
    #[cfg(windows)]
    {
        if let Ok(dll_path) = std::env::var("AGENTHARBORFS_INTERPOSE_DLL") {
            load_interpose_dll(&dll_path);
        }
    }

    let args: Vec<String> = std::env::args().collect();

    if args.len() < 2 {
        print_usage(&args[0]);
        std::process::exit(1);
    }

    let command = &args[1];
    let test_args = &args[2..].to_vec();

    match command.as_str() {
        // Filesystem-agnostic tests from agentharborfs-test-helper (all platforms)
        "basic-open" => file_ops::test_basic_open(test_args),
        "large-file" => file_ops::test_large_file(test_args),
        "multiple-files" => file_ops::test_multiple_files(test_args),
        "inode64-test" => file_ops::test_inode64(test_args),
        "fopen-test" => file_ops::test_fopen(test_args),
        "directory-ops" => dir_ops::test_directory_operations(test_args),
        "readlink-test" => attr_ops::test_readlink(test_args),
        "metadata-ops" => attr_ops::test_metadata_operations(test_args),
        "namespace-ops" => special::test_namespace_operations(test_args),
        // Overlay filesystem tests (require populated lower layer)
        "overlay-read-lower" => overlay_ops::test_overlay_read_lower(test_args),
        "overlay-copy-up" => overlay_ops::test_overlay_copy_up(test_args),
        "overlay-whiteout" => overlay_ops::test_overlay_whiteout(test_args),
        "overlay-readdir-merge" => overlay_ops::test_overlay_readdir_merge(test_args),
        "overlay-recreate" => overlay_ops::test_overlay_recreate(test_args),
        "overlay-comprehensive" => overlay_ops::test_overlay_comprehensive(test_args),
        "overlay-metadata-mutation" => overlay_ops::test_overlay_metadata_mutation(test_args),
        "dummy" => {
            // Do nothing, just exit successfully
            println!("Dummy command executed");
        }
        // SSH-Remote-Sessions M2 parity scenarios.  These print machine-
        // readable lines so the agentharborfs-e2e-tests Layer-2 harness can assert
        // byte-identical results between the local FD-passing interpose mode
        // and the FD-less remote mode (AGENTHARBORFS_INTERPOSE_REMOTE=1).
        "m2-rw-roundtrip" => m2_rw_roundtrip(test_args),
        "m2-metadata-readdir" => m2_metadata_readdir(test_args),
        "m2-errno" => m2_errno(test_args),
        "m2-otrunc-rewrite" => m2_otrunc_rewrite(test_args),
        // `m2-writev-readv` and `m2-unsupported-mmap` exercise POSIX-only
        // `iovec`/`writev`/`readv`/`mmap` bindings that libc doesn't ship
        // on Windows. Route them only on unix; on Windows the fallthrough
        // arm prints the standard "not available on Windows (skipping)"
        // notice so the M2 harness records a skip instead of failing to
        // build the whole workspace.
        #[cfg(unix)]
        "m2-writev-readv" => m2_writev_readv(test_args),
        #[cfg(unix)]
        "m2-unsupported-mmap" => m2_unsupported_mmap(test_args),
        // SSH-Remote-Sessions M3 FS-consistency scenarios: a single managed
        // process writes / reads one path so the M3 Layer-2 harness can prove a
        // remote-executed command and the agent's forwarded FS share one
        // FsCore.
        "m3-write" => m3_write(test_args),
        "m3-read" => m3_read(test_args),
        // The cross-identity command is POSIX-only (its peers use POSIX
        // descriptors and the interpose shim's FD-less mode). Elsewhere it is
        // reported unavailable, so the suite records the case as skipped
        // rather than passed.
        #[cfg(not(unix))]
        "cross-identity-open-not-shared-ops" => agentharborfs_test_helper::report_unavailable(
            command,
            "the command's processes use POSIX descriptors, which this platform's helper does \
             not build",
        ),
        _ => {
            // Try unix-specific commands first
            #[cfg(unix)]
            if handle_unix_command(command, test_args) {
                return;
            }

            // Cross-platform dirfd tests (T25 series)
            #[cfg(unix)]
            if handle_dirfd_command(command, test_args) {
                return;
            }

            // macOS-specific commands handled via cfg
            #[cfg(target_os = "macos")]
            {
                if handle_macos_command(command, test_args) {
                    return;
                }
            }

            // On Windows, unknown commands are likely Unix-specific tests.
            // Exit cleanly so the test suite treats them as "unsupported/skip".
            #[cfg(windows)]
            {
                eprintln!(
                    "Command '{}' is not available on Windows (skipping)",
                    command
                );
            }

            #[cfg(not(windows))]
            {
                eprintln!("Unknown command: {}", command);
                print_usage(&args[0]);
                std::process::exit(1);
            }
        }
    }
}

/// Handle Unix-specific POSIX filesystem test commands. Returns true if command was handled.
#[cfg(unix)]
fn handle_unix_command(command: &str, test_args: &[String]) -> bool {
    match command {
        "symlink-ops" => special::test_symlink_ops(test_args),
        "rename-ops" => special::test_rename_ops(test_args),
        "unlink-ops" => special::test_unlink_ops(test_args),
        "truncate-ops" => special::test_truncate_ops(test_args),
        "chmod-ops" => special::test_chmod_ops(test_args),
        "chown-ops" => special::test_chown_ops(test_args),
        "time-ops" => special::test_time_ops(test_args),
        "statfs-ops" => special::test_statfs_ops(test_args),
        "open-modes-ops" => special::test_open_modes_ops(test_args),
        "ftruncate-ops" => special::test_ftruncate_ops(test_args),
        "rmdir-ops" => special::test_rmdir_ops(test_args),
        "mkdir-ops" => special::test_mkdir_ops(test_args),
        "link-ops" => special::test_link_ops(test_args),
        "write-read-ops" => special::test_write_read_ops(test_args),
        "rename-cross-dir-ops" => special::test_rename_cross_dir_ops(test_args),
        "deep-tree-ops" => special::test_deep_tree_ops(test_args),
        "fd-ops" => special::test_fd_ops(test_args),
        "append-ops" => special::test_append_ops(test_args),
        "readlink-ops" => special::test_readlink_ops(test_args),
        "unlink-open-fd-ops" => special::test_unlink_open_fd_ops(test_args),
        "error-path-ops" => special::test_error_path_ops(test_args),
        "fd-lifecycle-ops" => special::test_fd_lifecycle_ops(test_args),
        "sparse-file-ops" => special::test_sparse_file_ops(test_args),
        "chmod-perm-ops" => special::test_chmod_perm_ops(test_args),
        "large-dir-ops" => special::test_large_dir_ops(test_args),
        "atomic-rename-ops" => special::test_atomic_rename_ops(test_args),
        "symlink-edge-ops" => special::test_symlink_edge_ops(test_args),
        "open-flags-ops" => special::test_open_flags_ops(test_args),
        "timestamp-ops" => special::test_timestamp_ops(test_args),
        "nlink-count-ops" => special::test_nlink_count_ops(test_args),
        "access-check-ops" => special::test_access_check_ops(test_args),
        "rename-edge-ops" => special::test_rename_edge_ops(test_args),
        "scatter-gather-ops" => special::test_scatter_gather_ops(test_args),
        "lseek-ops" => special::test_lseek_ops(test_args),
        "fcntl-lock-ops" => special::test_fcntl_lock_ops(test_args),
        "readdir-ops" => special::test_readdir_ops(test_args),
        "multi-open-ops" => special::test_multi_open_ops(test_args),
        "mmap-consistency-ops" => special::test_mmap_consistency_ops(test_args),
        "concurrent-fd-ops" => special::test_concurrent_fd_ops(test_args),
        "file-type-ops" => special::test_file_type_ops(test_args),
        "utimensat-ops" => special::test_utimensat_ops(test_args),
        "dup-ops" => special::test_dup_ops(test_args),
        "path-resolution-ops" => special::test_path_resolution_ops(test_args),
        "eloop-ops" => special::test_eloop_ops(test_args),
        "enametoolong-ops" => special::test_enametoolong_ops(test_args),
        "suid-sgid-clear-ops" => special::test_suid_sgid_clear_ops(test_args),
        "eisdir-ops" => special::test_eisdir_ops(test_args),
        "sticky-bit-ops" => special::test_sticky_bit_ops(test_args),
        "posix-fallocate-ops" => special::test_posix_fallocate_ops(test_args),
        "umask-ops" => special::test_umask_ops(test_args),
        "rename-self-ops" => special::test_rename_self_ops(test_args),
        "write-after-unlink-ops" => special::test_write_after_unlink_ops(test_args),
        "dir-nlink-ops" => special::test_dir_nlink_ops(test_args),
        "nofollow-ops" => special::test_nofollow_ops(test_args),
        "truncate-error-ops" => special::test_truncate_error_ops(test_args),
        "unlink-error-ops" => special::test_unlink_error_ops(test_args),
        "link-error-ops" => special::test_link_error_ops(test_args),
        "large-file-ops2" => special::test_large_file_ops2(test_args),
        "enotempty-ops" => special::test_enotempty_ops(test_args),
        "open-creat-ops" => special::test_open_creat_ops(test_args),
        "rename-overwrite-ops" => special::test_rename_overwrite_ops(test_args),
        "ftruncate-error-ops" => special::test_ftruncate_error_ops(test_args),
        "chown-suid-clear-ops" => special::test_chown_suid_clear_ops(test_args),
        "fchmod-fd-ops" => special::test_fchmod_fd_ops(test_args),
        "dup2-replace-ops" => special::test_dup2_replace_ops(test_args),
        "pread-error-ops" => special::test_pread_error_ops(test_args),
        "o-directory-ops" => special::test_o_directory_ops(test_args),
        "close-reuse-ops" => special::test_close_reuse_ops(test_args),
        "mkdir-error-ops" => special::test_mkdir_error_ops(test_args),
        "symlink-error-ops" => special::test_symlink_error_ops(test_args),
        "stat-symlink-ops" => special::test_stat_symlink_ops(test_args),
        "open-dir-error-ops" => special::test_open_dir_error_ops(test_args),
        "creat-semantics-ops" => special::test_creat_semantics_ops(test_args),
        "rename-notempty-ops" => special::test_rename_notempty_ops(test_args),
        "link-nofollow-ops" => special::test_link_nofollow_ops(test_args),
        "unlink-eisdir-ops" => special::test_unlink_eisdir_ops(test_args),
        "write-boundary-ops" => special::test_write_boundary_ops(test_args),
        "readdir-complete-ops" => special::test_readdir_complete_ops(test_args),
        "fstat-types-ops" => special::test_fstat_types_ops(test_args),
        "cross-dev-ops" => special::test_cross_dev_ops(test_args),
        "truncate-perm-ops" => special::test_truncate_perm_ops(test_args),
        "open-many-ops" => special::test_open_many_ops(test_args),
        "mtime-update-ops" => special::test_mtime_update_ops(test_args),
        "chmod-error-ops" => special::test_chmod_error_ops(test_args),
        "truncate-follow-ops" => special::test_truncate_follow_ops(test_args),
        "lchown-ops" => special::test_lchown_ops(test_args),
        "hardlink-unlink-ops" => special::test_hardlink_unlink_ops(test_args),
        "file-hole-ops" => special::test_file_hole_ops(test_args),
        "mkfifo-ops" => special::test_mkfifo_ops(test_args),
        "flock-ops" => special::test_flock_ops(test_args),
        "fsync-ops" => special::test_fsync_ops(test_args),
        "open-path-edge-ops" => special::test_open_path_edge_ops(test_args),
        "dir-perm-enforce-ops" => special::test_dir_perm_enforce_ops(test_args),
        "pwrite-pread-ops" => special::test_pwrite_pread_ops(test_args),
        "open-excl-ops" => special::test_open_excl_ops(test_args),
        "reader-close-keeps-other-process-writer-ops" => {
            shared_open_ops::test_reader_close_keeps_other_process_writer_ops(test_args)
        }
        "reader-close-keeps-same-process-writer-ops" => {
            shared_open_ops::test_reader_close_keeps_same_process_writer_ops(test_args)
        }
        "close-during-other-process-dirty-mapping-ops" => {
            shared_open_ops::test_close_during_other_process_dirty_mapping_ops(test_args)
        }
        shared_open_ops::CROSS_IDENTITY_COMMAND => cross_identity_open_not_shared(test_args),
        shared_open_ops::PEER_COMMAND => shared_open_ops::run_peer(test_args),
        "ctime-update-ops" => special::test_ctime_update_ops(test_args),
        "rename-open-fd-ops" => special::test_rename_open_fd_ops(test_args),
        "nlink-rename-ops" => special::test_nlink_rename_ops(test_args),
        "writev-readv-ops" => special::test_writev_readv_ops(test_args),
        "rename-dir-ops" => special::test_rename_dir_ops(test_args),
        "chmod-symlink-ops" => special::test_chmod_symlink_ops(test_args),
        "stat-nlink-file-ops" => special::test_stat_nlink_file_ops(test_args),
        "open-trunc-append-ops" => special::test_open_trunc_append_ops(test_args),
        "rename-file-over-file-ops" => special::test_rename_file_over_file_ops(test_args),
        "unlink-nlink-zero-ops" => special::test_unlink_nlink_zero_ops(test_args),
        "mkdir-nlink-ops" => special::test_mkdir_nlink_ops(test_args),
        "open-rdonly-write-ops" => special::test_open_rdonly_write_ops(test_args),
        "stat-dev-ino-ops" => special::test_stat_dev_ino_ops(test_args),
        "openat-ops" => special::test_openat_ops(test_args),
        "unlinkat-ops" => special::test_unlinkat_ops(test_args),
        "at-family-ops" => special::test_at_family_ops(test_args),
        "fcntl-flags-ops" => special::test_fcntl_flags_ops(test_args),
        "fcntl-dupfd-ops" => special::test_fcntl_dupfd_ops(test_args),
        "fstatat-ops" => special::test_fstatat_ops(test_args),
        "fchown-fd-ops" => special::test_fchown_fd_ops(test_args),
        "rename-file-over-dir-ops" => special::test_rename_file_over_dir_ops(test_args),
        "multi-fd-seek-ops" => special::test_multi_fd_seek_ops(test_args),
        "truncate-extend-ops" => special::test_truncate_extend_ops(test_args),
        "rmdir-error-ops" => special::test_rmdir_error_ops(test_args),
        "mmap-rw-ops" => special::test_mmap_rw_ops(test_args),
        "link-perm-error-ops" => special::test_link_perm_error_ops(test_args),
        "symlink-target-ops" => special::test_symlink_target_ops(test_args),
        "symlink-parent-traversal-ops" => special::test_symlink_parent_traversal_ops(test_args),
        "chdir-getcwd-ops" => special::test_chdir_getcwd_ops(test_args),
        "enotdir-matrix-ops" => special::test_enotdir_matrix_ops(test_args),
        "enametoolong-matrix-ops" => special::test_enametoolong_matrix_ops(test_args),
        "eloop-matrix-ops" => special::test_eloop_matrix_ops(test_args),
        "eacces-search-prefix-ops" => special::test_eacces_search_prefix_ops(test_args),
        "eacces-write-parent-ops" => special::test_eacces_write_parent_ops(test_args),
        "eperm-non-owner-matrix-ops" => special::test_eperm_non_owner_matrix_ops(test_args),
        "sticky-bit-matrix-ops" => special::test_sticky_bit_matrix_ops(test_args),
        "rename-einval-parent-ops" => special::test_rename_einval_parent_ops(test_args),
        "rename-dotdot-update-ops" => special::test_rename_dotdot_update_ops(test_args),
        "rename-hardlink-dest-ops" => special::test_rename_hardlink_dest_ops(test_args),
        "rename-ctime-ops" => special::test_rename_ctime_ops(test_args),
        "rename-eisdir-ops" => special::test_rename_eisdir_ops(test_args),
        "open-trunc-eacces-ops" => special::test_open_trunc_eacces_ops(test_args),
        "open-creat-eacces-parent-ops" => special::test_open_creat_eacces_parent_ops(test_args),
        "open-fifo-nonblock-ops" => special::test_open_fifo_nonblock_ops(test_args),
        "large-file-2gb-ops" => special::test_large_file_2gb_ops(test_args),
        "utimensat-symlink-follow-ops" => special::test_utimensat_symlink_follow_ops(test_args),
        "timestamp-ordering-ops" => special::test_timestamp_ordering_ops(test_args),
        "timestamp-subsecond-ops" => special::test_timestamp_subsecond_ops(test_args),
        "timestamp-y2038-ops" => special::test_timestamp_y2038_ops(test_args),
        "ctime-no-update-on-failure-ops" => special::test_ctime_no_update_on_failure_ops(test_args),
        "link-to-dir-eperm-ops" => special::test_link_to_dir_eperm_ops(test_args),
        "link-exdev-ops" => special::test_link_exdev_ops(test_args),
        "link-emlink-ops" => special::test_link_emlink_ops(test_args),
        "mkfifo-error-matrix-ops" => special::test_mkfifo_error_matrix_ops(test_args),
        "rmdir-dot-dotdot-ops" => special::test_rmdir_dot_dotdot_ops(test_args),
        "rmdir-ebusy-mountpoint-ops" => special::test_rmdir_ebusy_mountpoint_ops(test_args),
        "unlink-dir-eperm-ops" => special::test_unlink_dir_eperm_ops(test_args),
        "unlink-eacces-parent-ops" => special::test_unlink_eacces_parent_ops(test_args),
        "suid-sgid-write-clear-ops" => special::test_suid_sgid_write_clear_ops(test_args),
        "suid-sgid-truncate-clear-ops" => special::test_suid_sgid_truncate_clear_ops(test_args),
        "suid-sgid-chown-clear-ops" => special::test_suid_sgid_chown_clear_ops(test_args),
        "parent-dir-timestamp-ops" => special::test_parent_dir_timestamp_ops(test_args),
        "ctime-comprehensive-ops" => special::test_ctime_comprehensive_ops(test_args),
        "chown-enoent-ops" => special::test_chown_enoent_ops(test_args),
        "open-perm-eacces-ops" => special::test_open_perm_eacces_ops(test_args),
        "truncate-timestamp-perm-ops" => special::test_truncate_timestamp_perm_ops(test_args),
        "symlink-as-target-ops" => special::test_symlink_as_target_ops(test_args),
        "eisdir-write-ops" => special::test_eisdir_write_ops(test_args),
        "fifo-link-attr-ops" => special::test_fifo_link_attr_ops(test_args),
        "mkfifo-umask-ops" => special::test_mkfifo_umask_ops(test_args),
        "chown-noop-ctime-ops" => special::test_chown_noop_ctime_ops(test_args),
        "ftruncate-rdonly-ops" => special::test_ftruncate_rdonly_ops(test_args),
        "sticky-bit-nondir-ops" => special::test_sticky_bit_nondir_ops(test_args),
        _ => return false,
    }
    true
}

/// Load the AgentHarborFS interpose shim DLL on Windows.
///
/// This triggers the DLL's `#[ctor::ctor]` which reads env vars, connects to
/// the daemon, and installs filesystem hooks. Must be called before any
/// filesystem operations.
#[cfg(windows)]
fn load_interpose_dll(dll_path: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = OsStr::new(dll_path).encode_wide().chain(std::iter::once(0)).collect();

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> *mut std::ffi::c_void;
    }

    let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
    if handle.is_null() {
        eprintln!(
            "[test-helper] WARNING: Failed to load interpose DLL '{}': error {}",
            dll_path,
            std::io::Error::last_os_error()
        );
    } else {
        eprintln!("[test-helper] Loaded interpose DLL: {}", dll_path);
    }
}

fn print_usage(program: &str) {
    eprintln!("Usage: {} <command> [args...]", program);
    eprintln!("\nAvailable commands (platform-agnostic):");
    eprintln!("  basic-open      - Test basic file open/read/write");
    eprintln!("  large-file      - Test large file operations");
    eprintln!("  multiple-files  - Test multiple file handling");
    eprintln!("  inode64-test    - Test 64-bit inode handling");
    eprintln!("  fopen-test      - Test fopen/fclose operations");
    eprintln!("  directory-ops   - Test directory operations");
    eprintln!("  readlink-test   - Test symlink reading");
    eprintln!("  metadata-ops    - Test file metadata operations");
    eprintln!("  namespace-ops   - Test namespace operations (link, rename, etc.)");
    eprintln!("  symlink-ops     - Test symlink operations (create, read, readlink, remove)");
    eprintln!("  rename-ops      - Test rename operations (file and directory)");
    eprintln!("  unlink-ops      - Test unlink operations (create, unlink, verify gone)");
    eprintln!("  truncate-ops    - Test truncate operations (shrink, truncate to 0)");
    eprintln!("  chmod-ops       - Test chmod/fchmod operations");
    eprintln!("  chown-ops       - Test chown/fchown operations");
    eprintln!("  time-ops        - Test utimes/futimes operations");
    eprintln!("  statfs-ops      - Test statfs/fstatfs operations");
    eprintln!("  open-modes-ops  - Test open flag combinations (O_EXCL, O_APPEND, O_TRUNC)");
    eprintln!("  ftruncate-ops   - Test ftruncate via file descriptor");
    eprintln!("  rmdir-ops       - Test rmdir with edge cases");
    eprintln!("  mkdir-ops       - Test mkdir with mode preservation");
    eprintln!("  link-ops        - Test hard link operations (nlink, inode sharing)");
    eprintln!("  write-read-ops  - Test write/read patterns (pwrite, seek, multi-write)");
    eprintln!("  rename-cross-dir-ops - Test cross-directory rename and atomic replace");
    eprintln!("  deep-tree-ops   - Test nested directory tree operations");
    eprintln!("  fd-ops          - Test file descriptor operations (dup, multi-fd)");
    eprintln!("  append-ops      - Test O_APPEND write semantics");
    eprintln!("  readlink-ops    - Test readlink and symlink target verification");
    eprintln!("  unlink-open-fd-ops - Test open-unlink-read pattern (fd survives unlink)");
    eprintln!(
        "  reader-close-keeps-other-process-writer-ops - A reader's close leaves another process's read-write descriptor writable"
    );
    eprintln!(
        "  reader-close-keeps-same-process-writer-ops - Closing one read-only descriptor leaves the same process's read-write one writable"
    );
    eprintln!(
        "  close-during-other-process-dirty-mapping-ops - A close succeeds while another process holds a dirty shared mapping"
    );
    eprintln!(
        "  cross-identity-open-not-shared-ops - One caller identity's open never serves another identity's reads or writes"
    );
    eprintln!("  error-path-ops     - Test POSIX error conditions for path operations");
    eprintln!("  fd-lifecycle-ops   - Test fd lifecycle edge cases (dup2, shared positions)");
    eprintln!("  sparse-file-ops    - Test sparse file and truncation edge cases");
    eprintln!("  chmod-perm-ops     - Test chmod permission bits affect file access");
    eprintln!("  large-dir-ops      - Test directory operations with many entries and edge cases");
    eprintln!("  atomic-rename-ops  - Test rename atomicity and edge case properties");
    eprintln!(
        "  symlink-edge-ops   - Test symlink edge cases (dangling, chains, write-through, EEXIST)"
    );
    eprintln!(
        "  open-flags-ops     - Test advanced open(2) flag combinations (O_EXCL, O_TRUNC, O_DIRECTORY, O_NOFOLLOW, umask, O_RDWR)"
    );
    eprintln!(
        "  timestamp-ops      - Test timestamp manipulation (mtime on create/write/utimes/chmod/rename)"
    );
    eprintln!(
        "  nlink-count-ops    - Test hard link count (st_nlink) behavior (pjdfstest inspired)"
    );
    eprintln!(
        "  access-check-ops   - Test access(2) F_OK/R_OK/W_OK/X_OK checks (pjdfstest inspired)"
    );
    eprintln!(
        "  scatter-gather-ops - Test pread/pwrite and readv/writev scatter/gather I/O (pjdfstest inspired)"
    );
    #[cfg(target_os = "macos")]
    {
        eprintln!("\nmacOS-specific commands:");
        eprintln!("  --test-t25-*           - Dirfd resolution tests");
        eprintln!("  test-xattr-roundtrip   - Extended attributes test");
        eprintln!("  test-acl-operations    - ACL operations test");
        eprintln!("  test-file-flags        - File flags test");
        eprintln!("  test-copyfile-clonefile - copyfile/clonefile test");
        eprintln!("  test-getattrlist       - getattrlist operations test");
        eprintln!("  kqueue-doorbell-test   - kqueue doorbell test");
        eprintln!("  collision-hygiene-test - Collision hygiene test");
        eprintln!("  kevent-test            - kevent hook test");
        eprintln!("  fsevents-test          - FSEvents interposition test");
        eprintln!("  unicode-test           - Unicode CFString extraction test");
        eprintln!("  lifecycle-*-test       - Lifecycle tests");
    }
}

/// SSH-Remote-Sessions M2: open a file, write a payload, seek, and read it
/// back, printing the round-tripped bytes as a deterministic hex line.  Run
/// under both the local FD-passing interpose mode and the FD-less remote mode
/// (`AGENTHARBORFS_INTERPOSE_REMOTE=1`); the harness asserts the two outputs match.
fn m2_rw_roundtrip(args: &[String]) {
    use std::io::{Read, Seek, SeekFrom, Write};
    let path = &args[0];
    let payload: &[u8] = b"M2 roundtrip payload: \x00\x01\x02\xfe\xff the quick brown fox";

    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .unwrap_or_else(|e| panic!("open {path}: {e}"));
    f.write_all(payload).expect("write_all");
    f.flush().expect("flush");

    // Seek to an interior offset and read a slice.
    f.seek(SeekFrom::Start(6)).expect("seek set");
    let mut mid = vec![0u8; 9];
    f.read_exact(&mut mid).expect("read mid");

    // Seek relative to end and read the tail.
    f.seek(SeekFrom::End(-3)).expect("seek end");
    let mut tail = vec![0u8; 3];
    f.read_exact(&mut tail).expect("read tail");

    // Read the whole file from offset 0.
    f.seek(SeekFrom::Start(0)).expect("seek 0");
    let mut all = Vec::new();
    f.read_to_end(&mut all).expect("read all");
    drop(f);

    println!("LEN {}", all.len());
    println!("ALL {}", hex(&all));
    println!("MID {}", hex(&mid));
    println!("TAIL {}", hex(&tail));
}

/// SSH-Remote-Sessions M2: create a directory tree and a file, then print
/// getattr (len/is_dir) and a sorted directory listing — used to assert
/// metadata + readdir parity between local and remote modes.
/// SSH-Remote-Sessions M3: write `text` to `path` through the interpose shim.
/// `args = [path, text]`. Prints `WROTE <len>` so the caller can confirm.
fn m3_write(args: &[String]) {
    let path = &args[0];
    let text = args.get(1).map(String::as_str).unwrap_or("");
    std::fs::write(path, text.as_bytes()).unwrap_or_else(|e| panic!("m3-write {path}: {e}"));
    println!("WROTE {}", text.len());
}

/// SSH-Remote-Sessions M3: read `path` through the interpose shim and print
/// its content as `READ <content>`. `args = [path]`.
fn m3_read(args: &[String]) {
    let path = &args[0];
    let content = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("m3-read {path}: {e}"));
    println!("READ {content}");
}

fn m2_metadata_readdir(args: &[String]) {
    let base = std::path::Path::new(&args[0]);
    let dir = base.join("m2dir");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
    let file = dir.join("data.txt");
    std::fs::write(&file, b"0123456789").unwrap_or_else(|e| panic!("write: {e}"));
    std::fs::create_dir_all(dir.join("nested")).unwrap_or_else(|e| panic!("mkdir nested: {e}"));

    let fmeta = std::fs::metadata(&file).expect("stat file");
    println!("FILE len={} is_dir={}", fmeta.len(), fmeta.is_dir());
    let dmeta = std::fs::metadata(&dir).expect("stat dir");
    println!("DIR is_dir={}", dmeta.is_dir());

    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("readdir")
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    println!("ENTRIES {}", names.join(","));
}

/// SSH-Remote-Sessions M2: exercise error paths and print the resulting
/// errno so local vs remote modes can be asserted equal.  Opening a missing
/// path must yield ENOENT; reading a file opened write-only must yield a
/// read error.
fn m2_errno(args: &[String]) {
    use std::io::Read;
    let base = std::path::Path::new(&args[0]);

    // 1. Open a path that does not exist -> ENOENT.
    let missing = base.join("definitely-absent.txt");
    let err = std::fs::File::open(&missing).expect_err("missing open should fail");
    println!("MISSING {}", err.raw_os_error().unwrap_or(-1));

    // 2. Open write-only, then attempt a read -> EBADF/EACCES family.
    let wo_path = base.join("wo.txt");
    let mut wo = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&wo_path)
        .unwrap_or_else(|e| panic!("open wo: {e}"));
    use std::io::Write;
    wo.write_all(b"x").expect("write wo");
    let mut buf = [0u8; 1];
    // `read_exact` (rather than `read`) so clippy's unused_io_amount lint is
    // satisfied; on a write-only handle the underlying read fails with the
    // errno we want to compare across modes.  A short read surfaces as
    // UnexpectedEof (raw_os_error == None -> -1), which is itself a stable,
    // mode-independent outcome.
    match wo.read_exact(&mut buf) {
        Ok(()) => println!("READWO ok"),
        Err(e) => println!("READWO {}", e.raw_os_error().unwrap_or(-1)),
    }
}

/// SSH-Remote-Sessions M2 (Gap A): write a long file, then reopen it with
/// `O_WRONLY|O_TRUNC`, write a shorter payload, and read the whole file back.
/// If O_TRUNC is honored the result equals the short content with no stale
/// tail; if it is silently dropped (the original bug) stale tail bytes remain.
/// The local FD-passing mode is the parity oracle for the remote mode.
fn m2_otrunc_rewrite(args: &[String]) {
    use std::io::{Read, Write};
    let path = &args[0];

    // Initial long content.
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .unwrap_or_else(|e| panic!("create {path}: {e}"));
        f.write_all(b"LONG-ORIGINAL-CONTENT-0123456789-with-a-tail")
            .expect("write long");
        f.flush().expect("flush long");
    }

    // Reopen O_WRONLY|O_TRUNC and write a shorter payload.
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true) // O_TRUNC, NOT O_CREAT
            .open(path)
            .unwrap_or_else(|e| panic!("reopen-trunc {path}: {e}"));
        f.write_all(b"short").expect("write short");
        f.flush().expect("flush short");
    }

    // Read the whole file back.
    let mut f = std::fs::File::open(path).unwrap_or_else(|e| panic!("reopen-read {path}: {e}"));
    let mut all = Vec::new();
    f.read_to_end(&mut all).expect("read all");

    println!("LEN {}", all.len());
    println!("ALL {}", hex(&all));
}

/// SSH-Remote-Sessions M2 (Gap B): exercise `writev`/`readv` directly so the
/// buffered-stdio flush path (glibc stdio uses `writev`) is forwarded rather
/// than hitting the empty placeholder memfd.  Writes two iovec segments then
/// reads them back with `readv`; the bytes must round-trip.  Compared against
/// the local FD-passing oracle for parity.
#[cfg(unix)]
fn m2_writev_readv(args: &[String]) {
    let path = &args[0];

    // Open read+write+create+trunc via libc so we get a raw fd to writev/readv.
    let cpath = std::ffi::CString::new(path.as_bytes()).expect("cstring");
    let fd = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC,
            0o644,
        )
    };
    assert!(fd >= 0, "open failed: {}", std::io::Error::last_os_error());

    let seg0 = b"writev-segment-zero;".to_vec();
    let seg1 = b"writev-segment-one!!".to_vec();
    let wiov = [
        libc::iovec {
            iov_base: seg0.as_ptr() as *mut libc::c_void,
            iov_len: seg0.len(),
        },
        libc::iovec {
            iov_base: seg1.as_ptr() as *mut libc::c_void,
            iov_len: seg1.len(),
        },
    ];
    let nw = unsafe { libc::writev(fd, wiov.as_ptr(), wiov.len() as libc::c_int) };
    assert_eq!(
        nw as usize,
        seg0.len() + seg1.len(),
        "writev short: {}",
        std::io::Error::last_os_error()
    );

    // Seek back to the start and readv into two buffers.
    assert_eq!(unsafe { libc::lseek(fd, 0, libc::SEEK_SET) }, 0, "lseek");
    let mut rb0 = vec![0u8; seg0.len()];
    let mut rb1 = vec![0u8; seg1.len()];
    let riov = [
        libc::iovec {
            iov_base: rb0.as_mut_ptr() as *mut libc::c_void,
            iov_len: rb0.len(),
        },
        libc::iovec {
            iov_base: rb1.as_mut_ptr() as *mut libc::c_void,
            iov_len: rb1.len(),
        },
    ];
    let nr = unsafe { libc::readv(fd, riov.as_ptr(), riov.len() as libc::c_int) };
    assert_eq!(
        nr as usize,
        seg0.len() + seg1.len(),
        "readv short: {}",
        std::io::Error::last_os_error()
    );
    unsafe { libc::close(fd) };

    let mut full = rb0.clone();
    full.extend_from_slice(&rb1);
    println!("WLEN {}", nw);
    println!("RLEN {}", nr);
    println!("DATA {}", hex(&full));
}

/// SSH-Remote-Sessions M2 (Gap B): an `mmap` against a remote placeholder fd
/// must fail with an explicit errno (ENODEV) rather than silently mapping the
/// empty placeholder memfd and serving zeroes.  In LOCAL FD-passing mode the
/// fd is a real file so mmap succeeds; the test asserts the remote-mode errno
/// directly (not via parity), so this scenario just reports the outcome.
#[cfg(unix)]
fn m2_unsupported_mmap(args: &[String]) {
    let path = &args[0];
    // Create a small file with content.
    std::fs::write(path, b"mmap-data-1234567890").unwrap_or_else(|e| panic!("write: {e}"));

    let cpath = std::ffi::CString::new(path.as_bytes()).expect("cstring");
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY) };
    assert!(fd >= 0, "open failed: {}", std::io::Error::last_os_error());

    let len = 20usize;
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fd,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
        println!("MMAP failed errno={}", errno);
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(p as *const u8, len) };
        println!("MMAP ok data={}", hex(bytes));
        unsafe { libc::munmap(p, len) };
    }
    unsafe { libc::close(fd) };
}

/// Lowercase hex encoding for deterministic byte comparison.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{:02x}", b);
    }
    s
}

/// Handle cross-platform dirfd resolution tests (T25 series).
/// Returns true if command was handled.
#[cfg(unix)]
fn handle_dirfd_command(command: &str, test_args: &[String]) -> bool {
    match command {
        "--test-t25-1" => dirfd_tests::test_t25_1_basic_dirfd_mapping(test_args),
        "--test-t25-2" => dirfd_tests::test_t25_2_at_fdcwd_special_case(test_args),
        "--test-t25-3" => dirfd_tests::test_t25_3_file_descriptor_duplication(test_args),
        "--test-t25-4" => dirfd_tests::test_t25_4_path_resolution_edge_cases(test_args),
        "--test-t25-5" => dirfd_tests::test_t25_5_directory_operations_with_dirfd(test_args),
        "--test-t25-6" => dirfd_tests::test_t25_6_rename_operations_with_dirfd(test_args),
        "--test-t25-7" => dirfd_tests::test_t25_7_link_operations_with_dirfd(test_args),
        "--test-t25-8" => dirfd_tests::test_t25_8_concurrent_access_thread_safety(test_args),
        "--test-t25-9" => dirfd_tests::test_t25_9_invalid_dirfd_handling(test_args),
        "--test-t25-10" => dirfd_tests::test_t25_10_performance_regression_tests(test_args),
        "--test-t25-11" => dirfd_tests::test_t25_11_overlay_filesystem_semantics(test_args),
        "--test-t25-12" => dirfd_tests::test_t25_12_process_isolation(test_args),
        "--test-t25-13" => dirfd_tests::test_t25_13_cross_process_fd_sharing(test_args),
        "--test-t25-14" => dirfd_tests::test_t25_14_memory_leak_prevention(test_args),
        "--test-t25-15" => dirfd_tests::test_t25_15_error_code_consistency(test_args),
        _ => return false,
    }
    true
}

/// Handle macOS-specific commands. Returns true if command was handled.
#[cfg(target_os = "macos")]
fn handle_macos_command(command: &str, test_args: &[String]) -> bool {
    match command {
        // M24.g - Extended attributes, ACLs, and flags tests
        "test-xattr-roundtrip" => macos::tests::test_xattr_roundtrip(test_args),
        "test-acl-operations" => macos::tests::test_acl_operations(test_args),
        "test-file-flags" => macos::tests::test_file_flags(test_args),
        "test-copyfile-clonefile" => macos::tests::test_copyfile_clonefile(test_args),
        "test-getattrlist" => macos::tests::test_getattrlist_operations(test_args),
        // macOS-specific tests
        "kqueue-doorbell-test" => macos::tests::test_kqueue_doorbell(test_args),
        "collision-hygiene-test" => macos::tests::test_collision_hygiene(test_args),
        "kevent-test" => macos::tests::test_kevent_hook_injectable_queue(test_args),
        "fsevents-test" => macos::tests::test_fsevents_interposition(test_args),
        "unicode-test" => {
            macos::tests::test_unicode_cfstring_extraction();
            println!("SUCCESS_MESSAGE");
        }
        "lifecycle-fd-close-test" => macos::tests::test_lifecycle_fd_close(test_args),
        "lifecycle-process-exit-test" => macos::tests::test_lifecycle_process_exit(test_args),
        "lifecycle-daemon-restart-test" => macos::tests::test_lifecycle_daemon_restart(test_args),
        _ => return false,
    }
    true
}

/// `cross-identity-open-not-shared-ops`: run the command with the transport's
/// per-process branches, or report it unavailable where the transport has
/// none.
#[cfg(unix)]
fn cross_identity_open_not_shared(test_args: &[String]) {
    use agentharborfs_e2e_tests::process_branches::InterposeProcessBranches;
    use agentharborfs_test_helper::shared_open_ops::ProcessBranches;

    let mut branches = match InterposeProcessBranches::from_env() {
        Ok(branches) => branches,
        Err(e) => {
            eprintln!("{}: FAILED: {e}", shared_open_ops::CROSS_IDENTITY_COMMAND);
            std::process::exit(1);
        }
    };
    shared_open_ops::test_cross_identity_open_not_shared_ops(
        test_args,
        branches.as_mut().map(|b| b as &mut dyn ProcessBranches),
    );
}
