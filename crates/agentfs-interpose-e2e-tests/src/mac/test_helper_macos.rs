// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)]

#[cfg(target_os = "macos")]
use agentfs_interpose_e2e_tests::macos;

// Use filesystem-agnostic test commands from agentfs-test-helper
use agentfs_test_helper::{attr_ops, dir_ops, file_ops, special};

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    println!("Helper main: received {} args", args.len());
    for (i, arg) in args.iter().enumerate() {
        println!("Helper main: args[{}] = '{}'", i, arg);
    }

    if args.len() < 2 {
        eprintln!("Usage: {} <command> [args...]", args[0]);
        std::process::exit(1);
    }

    let command = &args[1];
    let test_args = &args[2..].to_vec();
    println!(
        "Helper main: command='{}', test_args.len()={}",
        command,
        test_args.len()
    );

    match command.as_str() {
        // Filesystem-agnostic tests from agentfs-test-helper
        "basic-open" => file_ops::test_basic_open(test_args),
        "large-file" => file_ops::test_large_file(test_args),
        "multiple-files" => file_ops::test_multiple_files(test_args),
        "inode64-test" => file_ops::test_inode64(test_args),
        "fopen-test" => file_ops::test_fopen(test_args),
        "directory-ops" => dir_ops::test_directory_operations(test_args),
        "readlink-test" => attr_ops::test_readlink(test_args),
        "metadata-ops" => attr_ops::test_metadata_operations(test_args),
        "namespace-ops" => special::test_namespace_operations(test_args),
        // Dirfd resolution tests (macOS-specific)
        "--test-t25-1" => test_t25_1_basic_dirfd_mapping(test_args),
        "--test-t25-2" => test_t25_2_at_fdcwd_special_case(test_args),
        "--test-t25-3" => test_t25_3_file_descriptor_duplication(test_args),
        "--test-t25-4" => test_t25_4_path_resolution_edge_cases(test_args),
        "--test-t25-5" => test_t25_5_directory_operations_with_dirfd(test_args),
        "--test-t25-6" => test_t25_6_rename_operations_with_dirfd(test_args),
        "--test-t25-7" => test_t25_7_link_operations_with_dirfd(test_args),
        "--test-t25-8" => test_t25_8_concurrent_access_thread_safety(test_args),
        "--test-t25-9" => test_t25_9_invalid_dirfd_handling(test_args),
        "--test-t25-10" => test_t25_10_performance_regression_tests(test_args),
        "--test-t25-11" => test_t25_11_overlay_filesystem_semantics(test_args),
        "--test-t25-12" => test_t25_12_process_isolation(test_args),
        "--test-t25-13" => test_t25_13_cross_process_fd_sharing(test_args),
        "--test-t25-14" => test_t25_14_memory_leak_prevention(test_args),
        "--test-t25-15" => test_t25_15_error_code_consistency(test_args),
        // M24.g - Extended attributes, ACLs, and flags tests (macOS-specific)
        "test-xattr-roundtrip" => test_xattr_roundtrip(test_args),
        "test-acl-operations" => test_acl_operations(test_args),
        "test-file-flags" => test_file_flags(test_args),
        "test-copyfile-clonefile" => test_copyfile_clonefile(test_args),
        "test-getattrlist" => test_getattrlist_operations(test_args),
        // macOS-specific tests
        "kqueue-doorbell-test" => test_kqueue_doorbell(test_args),
        "collision-hygiene-test" => test_collision_hygiene(test_args),
        "kevent-test" => test_kevent_hook_injectable_queue(test_args),
        #[cfg(target_os = "macos")]
        "fsevents-test" => {
            println!("DEBUG_MAIN: About to call test_fsevents_interposition");
            test_fsevents_interposition(test_args)
        }
        "unicode-test" => {
            println!("Running Unicode CFString extraction test only");
            test_unicode_cfstring_extraction();
            println!("SUCCESS_MESSAGE");
        }
        "lifecycle-fd-close-test" => test_lifecycle_fd_close(test_args),
        "lifecycle-process-exit-test" => test_lifecycle_process_exit(test_args),
        "lifecycle-daemon-restart-test" => test_lifecycle_daemon_restart(test_args),
        "dummy" => {
            // Do nothing, just exit successfully to test interposition loading
            println!("Dummy command executed");
        }
        _ => {
            eprintln!("Unknown command: {}", command);
            let mut commands = vec![
                "basic-open",
                "large-file",
                "multiple-files",
                "inode64-test",
                "fopen-test",
                "directory-ops",
                "readlink-test",
                "metadata-ops",
                "namespace-ops",
                "--test-t25-*",
                "test-xattr-roundtrip",
                "test-acl-operations",
                "test-file-flags",
                "test-copyfile-clonefile",
                "test-getattrlist",
                "kqueue-doorbell-test",
                "collision-hygiene-test",
                "kevent-test",
                "dummy",
            ];

            #[cfg(target_os = "macos")]
            commands.push("fsevents-test");

            eprintln!("Available commands: {}", commands.join(", "));
            std::process::exit(1);
        }
    }
}

// =============================================================================
// macOS-specific test wrappers
// =============================================================================
//
// These functions delegate to the macos::tests module which contains the actual
// implementations that require daemon communication and macOS-specific APIs.

fn test_kqueue_doorbell(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_kqueue_doorbell(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("Testing kqueue doorbell mechanism");
        println!("kqueue doorbell test skipped (not on macOS)");
    }
}

fn test_collision_hygiene(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_collision_hygiene(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("Collision hygiene test skipped (not on macOS)");
    }
}

fn test_kevent_hook_injectable_queue(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_kevent_hook_injectable_queue(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("Kevent hook test skipped (not on macOS)");
    }
}

fn test_fsevents_interposition(args: &[String]) {
    println!(
        "DEBUG: test_fsevents_interposition called with {} args",
        args.len()
    );
    #[cfg(target_os = "macos")]
    {
        println!("DEBUG: Running macOS FSEvents test implementation");
        macos::tests::test_fsevents_interposition(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("FSEvents test skipped (not on macOS)");
    }
}

fn test_unicode_cfstring_extraction() {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_unicode_cfstring_extraction();
    }
    #[cfg(not(target_os = "macos"))]
    {
        println!("Running Unicode CFString extraction test only");
        println!("Unicode CFString extraction test skipped (not on macOS)");
    }
}

fn test_lifecycle_fd_close(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_lifecycle_fd_close(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("Lifecycle FD close test skipped (not on macOS)");
    }
}

fn test_lifecycle_process_exit(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_lifecycle_process_exit(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("Lifecycle process exit test skipped (not on macOS)");
    }
}

fn test_lifecycle_daemon_restart(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_lifecycle_daemon_restart(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("Lifecycle daemon restart test skipped (not on macOS)");
    }
}

fn test_t25_1_basic_dirfd_mapping(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_1_basic_dirfd_mapping(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_1_basic_dirfd_mapping skipped (not on macOS)");
    }
}

fn test_t25_2_at_fdcwd_special_case(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_2_at_fdcwd_special_case(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_2_at_fdcwd_special_case skipped (not on macOS)");
    }
}

fn test_t25_3_file_descriptor_duplication(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_3_file_descriptor_duplication(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_3_file_descriptor_duplication skipped (not on macOS)");
    }
}

fn test_t25_4_path_resolution_edge_cases(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_4_path_resolution_edge_cases(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_4_path_resolution_edge_cases skipped (not on macOS)");
    }
}

fn test_t25_5_directory_operations_with_dirfd(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_5_directory_operations_with_dirfd(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_5_directory_operations_with_dirfd skipped (not on macOS)");
    }
}

fn test_t25_6_rename_operations_with_dirfd(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_6_rename_operations_with_dirfd(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_6_rename_operations_with_dirfd skipped (not on macOS)");
    }
}

fn test_t25_7_link_operations_with_dirfd(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_7_link_operations_with_dirfd(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_7_link_operations_with_dirfd skipped (not on macOS)");
    }
}

fn test_t25_8_concurrent_access_thread_safety(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_8_concurrent_access_thread_safety(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_8_concurrent_access_thread_safety skipped (not on macOS)");
    }
}

fn test_t25_9_invalid_dirfd_handling(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_9_invalid_dirfd_handling(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_9_invalid_dirfd_handling skipped (not on macOS)");
    }
}

fn test_t25_10_performance_regression_tests(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_10_performance_regression_tests(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_10_performance_regression_tests skipped (not on macOS)");
    }
}

fn test_t25_11_overlay_filesystem_semantics(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_11_overlay_filesystem_semantics(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_11_overlay_filesystem_semantics skipped (not on macOS)");
    }
}

fn test_t25_12_process_isolation(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_12_process_isolation(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_12_process_isolation skipped (not on macOS)");
    }
}

fn test_t25_13_cross_process_fd_sharing(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_13_cross_process_fd_sharing(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_13_cross_process_fd_sharing skipped (not on macOS)");
    }
}

fn test_t25_14_memory_leak_prevention(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_14_memory_leak_prevention(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_14_memory_leak_prevention skipped (not on macOS)");
    }
}

fn test_t25_15_error_code_consistency(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_t25_15_error_code_consistency(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_t25_15_error_code_consistency skipped (not on macOS)");
    }
}

fn test_xattr_roundtrip(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_xattr_roundtrip(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_xattr_roundtrip skipped (not on macOS)");
    }
}

fn test_acl_operations(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_acl_operations(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_acl_operations skipped (not on macOS)");
    }
}

fn test_file_flags(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_file_flags(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_file_flags skipped (not on macOS)");
    }
}

fn test_copyfile_clonefile(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_copyfile_clonefile(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_copyfile_clonefile skipped (not on macOS)");
    }
}

fn test_getattrlist_operations(args: &[String]) {
    #[cfg(target_os = "macos")]
    {
        macos::tests::test_getattrlist_operations(args);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = args;
        println!("test_getattrlist_operations skipped (not on macOS)");
    }
}
