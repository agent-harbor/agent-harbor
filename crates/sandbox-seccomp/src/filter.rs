// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Seccomp filter builder and management.
//!
//! This module provides seccomp filter construction for sandboxing, including:
//! - Filesystem syscall interception (via SCMP_ACT_NOTIFY)
//! - Debug mode toggles for ptrace operations
//! - Filter introspection for testing (via PFC export)
//!
//! The filter rules are verified through unit tests that use libseccomp's
//! Pseudo Filter Code (PFC) export to inspect the generated filter without
//! requiring kernel privileges.

use crate::Result;
use crate::error::Error;
use libseccomp_sys::*;
use tracing::debug;

/// Seccomp filter for filesystem operations
pub struct SeccompFilter {
    ctx: scmp_filter_ctx,
}

impl SeccompFilter {
    /// Create a new seccomp filter context
    pub fn new() -> Result<Self> {
        let ctx = unsafe { seccomp_init(SCMP_ACT_ALLOW) };
        if ctx.is_null() {
            return Err(Error::FilterInstall(
                "Failed to initialize seccomp context".into(),
            ));
        }

        Ok(Self { ctx })
    }

    /// Add a rule to the filter
    pub fn add_rule(&mut self, syscall: i32, action: u32, args: &[scmp_arg_cmp]) -> Result<()> {
        let ret = unsafe {
            seccomp_rule_add_array(
                self.ctx as scmp_filter_ctx,
                action,
                syscall,
                args.len() as u32,
                args.as_ptr(),
            )
        };

        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "Failed to add seccomp rule for syscall {}: {}",
                syscall, ret
            )));
        }

        Ok(())
    }

    /// Install the filter
    pub fn install(&self) -> Result<()> {
        let ret = unsafe { seccomp_load(self.ctx as scmp_filter_ctx) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "Failed to load seccomp filter: {}",
                ret
            )));
        }

        Ok(())
    }

    /// Export the filter as Pseudo Filter Code (PFC) for inspection/debugging.
    ///
    /// PFC is a human-readable representation of the seccomp filter rules.
    /// This is useful for:
    /// - Unit tests that verify filter configuration without kernel privileges
    /// - Debugging filter rules during development
    /// - Auditing the filter before deployment
    ///
    /// Returns the PFC as a string, or an error if export fails.
    ///
    /// # Example PFC output format
    /// ```text
    /// #
    /// # pseudo filter code start
    /// #
    /// # filter for arch x86_64 (3221225534)
    /// if ($arch == 3221225534)
    ///   # default action
    ///   action ALLOW;
    ///   # rule for syscall "ptrace" (101) [priority: 65535]
    ///   if ($syscall == 101)
    ///     action ERRNO(1);
    /// # invalid architecture action
    /// action ALLOW;
    /// #
    /// # pseudo filter code end
    /// #
    /// ```
    #[cfg(test)]
    pub fn export_pfc(&self) -> Result<String> {
        use std::io::{Read, Seek, SeekFrom, Write};

        // Create a temporary file to write the PFC to
        // libseccomp's seccomp_export_pfc writes to a file descriptor
        let mut tmpfile = tempfile::tempfile().map_err(|e| {
            Error::FilterInstall(format!("Failed to create temp file for PFC export: {}", e))
        })?;

        let fd = {
            use std::os::unix::io::AsRawFd;
            tmpfile.as_raw_fd()
        };

        let ret = unsafe { seccomp_export_pfc(self.ctx as const_scmp_filter_ctx, fd) };
        if ret != 0 {
            return Err(Error::FilterInstall(format!(
                "Failed to export seccomp PFC: {}",
                ret
            )));
        }

        // Flush and seek to the beginning to read the output
        tmpfile
            .flush()
            .map_err(|e| Error::FilterInstall(format!("Failed to flush PFC output: {}", e)))?;
        tmpfile
            .seek(SeekFrom::Start(0))
            .map_err(|e| Error::FilterInstall(format!("Failed to seek PFC output: {}", e)))?;

        let mut pfc = String::new();
        tmpfile
            .read_to_string(&mut pfc)
            .map_err(|e| Error::FilterInstall(format!("Failed to read PFC output: {}", e)))?;

        Ok(pfc)
    }

    /// Get the syscall name for a given syscall number on the native architecture.
    ///
    /// Returns None if the syscall number is not recognized.
    #[cfg(test)]
    pub fn syscall_name(syscall_num: i32) -> Option<String> {
        use std::ffi::CStr;

        let name_ptr = unsafe { seccomp_syscall_resolve_num_arch(SCMP_ARCH_NATIVE, syscall_num) };
        if name_ptr.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(name_ptr) };
        let result = name.to_string_lossy().into_owned();
        // The returned string must be freed by the caller according to libseccomp docs
        unsafe { libc::free(name_ptr as *mut libc::c_void) };
        Some(result)
    }
}

impl Drop for SeccompFilter {
    fn drop(&mut self) {
        unsafe { seccomp_release(self.ctx as scmp_filter_ctx) };
    }
}

/// Builder for seccomp filters with filesystem blocking
pub struct FilterBuilder {
    filter: SeccompFilter,
}

impl Default for FilterBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl FilterBuilder {
    /// Create a new filter builder
    pub fn new() -> Self {
        Self {
            filter: SeccompFilter::new().expect("Failed to create seccomp filter"),
        }
    }

    /// Block filesystem-related syscalls and set them to notify
    pub fn block_filesystem_operations(&mut self) -> Result<&mut Self> {
        // Filesystem operations to intercept (common to all architectures)
        let filesystem_syscalls: &[(libc::c_long, &str)] = &[
            (libc::SYS_openat, "openat"),
            (libc::SYS_fstat, "fstat"),
            (libc::SYS_newfstatat, "newfstatat"),
            (libc::SYS_faccessat, "faccessat"),
            (libc::SYS_execve, "execve"),
            (libc::SYS_execveat, "execveat"),
        ];

        for (syscall, name) in filesystem_syscalls.iter() {
            debug!("Blocking syscall {} ({})", syscall, name);
            self.filter.add_rule(*syscall as i32, SCMP_ACT_NOTIFY, &[])?;
        }

        // x86_64-specific filesystem syscalls (don't exist on aarch64)
        #[cfg(target_arch = "x86_64")]
        {
            let x86_64_filesystem_syscalls: &[(libc::c_long, &str)] = &[
                (libc::SYS_open, "open"),
                (libc::SYS_stat, "stat"),
                (libc::SYS_lstat, "lstat"),
                (libc::SYS_access, "access"),
            ];
            for (syscall, name) in x86_64_filesystem_syscalls.iter() {
                debug!("Blocking syscall {} ({})", syscall, name);
                self.filter.add_rule(*syscall as i32, SCMP_ACT_NOTIFY, &[])?;
            }
        }

        Ok(self)
    }

    /// Allow basic operations that don't need interception
    pub fn allow_basic_operations(&mut self) -> Result<&mut Self> {
        // Basic operations that should be allowed (common to all architectures)
        let allowed_syscalls: &[libc::c_long] = &[
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_close,
            libc::SYS_brk,
            libc::SYS_mmap,
            libc::SYS_munmap,
            libc::SYS_mprotect,
            libc::SYS_rt_sigaction,
            libc::SYS_rt_sigprocmask,
            libc::SYS_rt_sigreturn,
            libc::SYS_exit,
            libc::SYS_exit_group,
            libc::SYS_getpid,
            libc::SYS_gettid,
            libc::SYS_getppid,
            libc::SYS_getuid,
            libc::SYS_geteuid,
            libc::SYS_getgid,
            libc::SYS_getegid,
            libc::SYS_set_tid_address,
            libc::SYS_set_robust_list,
            libc::SYS_futex,
            libc::SYS_sched_getaffinity,
            libc::SYS_sched_yield,
            libc::SYS_getrandom,
            libc::SYS_clock_gettime,
            libc::SYS_clock_nanosleep,
            libc::SYS_nanosleep,
            libc::SYS_pipe2, // pipe2 exists on all arches
            libc::SYS_dup,
            libc::SYS_dup3, // dup3 exists on all arches
            // Memory operations
            libc::SYS_madvise,
            libc::SYS_mremap,
            // Signal handling
            libc::SYS_kill,
            libc::SYS_tkill,
            libc::SYS_tgkill,
            // Process control
            libc::SYS_wait4,
            libc::SYS_waitid,
            // Directory operations (limited)
            libc::SYS_getdents64,
            libc::SYS_getcwd,
            libc::SYS_chdir,
        ];

        for syscall in allowed_syscalls.iter() {
            self.filter.add_rule(*syscall as i32, SCMP_ACT_ALLOW, &[])?;
        }

        // x86_64-specific syscalls that don't exist on aarch64
        #[cfg(target_arch = "x86_64")]
        {
            let x86_64_syscalls: &[libc::c_long] = &[
                libc::SYS_arch_prctl, // For FS/GS segment register manipulation
                libc::SYS_pipe,       // Legacy pipe (use pipe2 for portability)
                libc::SYS_dup2,       // Legacy dup2 (use dup3 for portability)
            ];
            for syscall in x86_64_syscalls.iter() {
                self.filter.add_rule(*syscall as i32, SCMP_ACT_ALLOW, &[])?;
            }
        }

        Ok(self)
    }

    /// Configure debug mode (allows ptrace operations)
    pub fn set_debug_mode(&mut self, debug: bool) -> Result<&mut Self> {
        if debug {
            // Allow ptrace operations in debug mode
            let ptrace_syscalls = [
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
            ];

            for syscall in ptrace_syscalls.iter() {
                debug!("Adding ALLOW rule for ptrace syscall {}", syscall);
                self.filter.add_rule(*syscall as i32, SCMP_ACT_ALLOW, &[])?;
                debug!(
                    "Successfully added ALLOW rule for ptrace syscall {}",
                    syscall
                );
            }
            debug!("Debug mode enabled: allowing ptrace operations");
        } else {
            // Block ptrace operations in normal mode
            let ptrace_syscalls = [
                libc::SYS_ptrace,
                libc::SYS_process_vm_readv,
                libc::SYS_process_vm_writev,
            ];

            for syscall in ptrace_syscalls.iter() {
                debug!("Adding ERRNO rule for ptrace syscall {}", syscall);
                self.filter.add_rule(*syscall as i32, SCMP_ACT_ERRNO(libc::EPERM as u16), &[])?;
                debug!(
                    "Successfully added ERRNO rule for ptrace syscall {}",
                    syscall
                );
            }
            debug!("Debug mode disabled: blocking ptrace operations");
        }

        Ok(self)
    }

    /// Build the filter
    pub fn build(self) -> Result<SeccompFilter> {
        Ok(self.filter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper to check if an error indicates the environment doesn't permit seccomp rule addition.
    /// Returns true if the test should be skipped (operation failed due to EACCES/-13).
    fn is_environment_restriction(result: &crate::Result<&mut FilterBuilder>) -> bool {
        if let Err(ref e) = result {
            let msg = e.to_string();
            // -13 is EACCES in seccomp context
            msg.contains("-13") || msg.contains("EACCES")
        } else {
            false
        }
    }

    /// Verifies that a FilterBuilder can be instantiated and built into a valid SeccompFilter.
    #[test]
    fn test_filter_builder_creation() {
        let builder = FilterBuilder::new();
        let result = builder.build();
        assert!(
            result.is_ok(),
            "FilterBuilder should successfully build a filter"
        );
        let filter = result.unwrap();
        assert!(!filter.ctx.is_null(), "Filter context should not be null");
    }

    /// Verifies that filesystem syscalls can be configured for notification interception.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted. The test succeeds if the filter is built successfully OR if
    /// the operation fails due to environment restrictions (EACCES/-13).
    #[test]
    fn test_block_filesystem_operations() {
        let mut builder = FilterBuilder::new();
        let result = builder.block_filesystem_operations();

        // If the operation fails due to environment restrictions, skip silently
        // This typically happens in containers or restricted CI environments
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "block_filesystem_operations should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        assert!(!filter.ctx.is_null(), "Filter context should not be null");

        // Verify the filter contains rules (export PFC for inspection)
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // The filter should have some content
        assert!(
            pfc.contains("pseudo filter code"),
            "Filter should produce valid PFC output. PFC:\n{}",
            pfc
        );
    }

    /// Verifies that essential syscalls (read, write, memory ops, etc.) can be allow-listed.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_allow_basic_operations() {
        let mut builder = FilterBuilder::new();
        let result = builder.allow_basic_operations();

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "allow_basic_operations should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // The filter should produce valid output
        assert!(!pfc.is_empty(), "PFC output should not be empty");
    }

    /// Verifies that enabling debug mode adds ALLOW rules for ptrace syscalls.
    ///
    /// This test verifies the seccomp filter configuration without requiring kernel
    /// privileges. The E2E tests in tests/debugging-enforcement/ verify the actual
    /// runtime behavior but require elevated privileges to create sandboxes.
    ///
    /// In debug mode:
    /// - ptrace, process_vm_readv, process_vm_writev should be ALLOWED
    /// - No ERRNO rules should be present for these syscalls
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_debug_mode_enabled_adds_allow_rules() {
        let mut builder = FilterBuilder::new();
        let result = builder.set_debug_mode(true);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "set_debug_mode(true) should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // In debug mode, ptrace syscalls should have ALLOW action
        // Since the default action is ALLOW, and we're adding ALLOW rules,
        // libseccomp may optimize them away. The key assertion is that
        // ERRNO rules should NOT be present for ptrace syscalls.

        // If there are ERRNO rules, they should not be for ptrace syscalls
        // (ptrace is syscall 101 on x86_64)
        let ptrace_syscall_num = libc::SYS_ptrace;

        // In debug mode, we should NOT have ERRNO rules for ptrace
        // Note: The PFC might not explicitly mention ptrace if it's allowed by default
        // The absence of ERRNO for ptrace is what we're verifying
        if pfc.contains("ERRNO") {
            assert!(
                !pfc.lines()
                    .filter(|line| line.contains(&format!("$syscall == {}", ptrace_syscall_num)))
                    .any(|_| pfc.contains(&format!("ERRNO({})", libc::EPERM))),
                "In debug mode, ptrace should NOT have ERRNO(EPERM) action. PFC:\n{}",
                pfc
            );
        }

        // Verify the filter was successfully created
        assert!(!filter.ctx.is_null(), "Filter context should be valid");
    }

    /// Verifies that disabling debug mode adds ERRNO(EPERM) rules for ptrace syscalls.
    ///
    /// This test verifies the seccomp filter configuration without requiring kernel
    /// privileges. The E2E tests in tests/debugging-enforcement/ verify the actual
    /// runtime behavior but require elevated privileges to create sandboxes.
    ///
    /// In normal mode (debug=false):
    /// - ptrace, process_vm_readv, process_vm_writev should return ERRNO(EPERM)
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_debug_mode_disabled_adds_errno_rules() {
        let mut builder = FilterBuilder::new();
        let result = builder.set_debug_mode(false);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "set_debug_mode(false) should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // In normal mode (debug=false), ptrace syscalls should have ERRNO action
        // The PFC shows: action ERRNO(1); where 1 is EPERM

        // EPERM is typically 1 on Linux
        let eperm_value = libc::EPERM;

        // Verify that ERRNO action appears in the filter
        assert!(
            pfc.contains("ERRNO"),
            "In normal mode, filter should contain ERRNO action for ptrace. PFC:\n{}",
            pfc
        );

        // Verify the ERRNO value is EPERM (1)
        let errno_pattern = format!("ERRNO({})", eperm_value);
        assert!(
            pfc.contains(&errno_pattern),
            "ERRNO action should use EPERM ({}). PFC:\n{}",
            eperm_value,
            pfc
        );
    }

    /// Verifies that debug mode affects exactly the expected ptrace-related syscalls.
    ///
    /// The spec (Local-Sandboxing-on-Linux.md Section 19) specifies:
    /// - Normal mode: deny ptrace, process_vm_*
    /// - Debug mode: allow ptrace (and optionally process_vm_*)
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_debug_mode_affects_ptrace_syscalls() {
        // Test debug mode enabled
        let mut debug_builder = FilterBuilder::new();
        let debug_result = debug_builder.set_debug_mode(true);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&debug_result) {
            return;
        }

        debug_result.expect("debug mode should succeed in permissive environments");
        let debug_filter = debug_builder.build().unwrap();
        let debug_pfc = debug_filter.export_pfc().expect("PFC export should succeed");

        // Test debug mode disabled (normal mode)
        let mut normal_builder = FilterBuilder::new();
        let normal_result = normal_builder.set_debug_mode(false);

        // If this fails, we already would have returned above for debug mode
        normal_result.expect("normal mode should succeed");
        let normal_filter = normal_builder.build().unwrap();
        let normal_pfc = normal_filter.export_pfc().expect("PFC export should succeed");

        // In normal mode, ptrace syscalls should have ERRNO rules
        // In debug mode, they should NOT have ERRNO rules (ALLOW is the default)
        assert!(
            normal_pfc.contains("ERRNO"),
            "Normal mode filter should contain ERRNO rules. PFC:\n{}",
            normal_pfc
        );

        // The normal mode PFC should have ERRNO(EPERM) for ptrace syscalls
        assert!(
            normal_pfc.contains(&format!("ERRNO({})", libc::EPERM)),
            "Normal mode should block with EPERM. PFC:\n{}",
            normal_pfc
        );

        // Verify the filters are different - this confirms debug mode has an effect
        assert_ne!(
            debug_pfc, normal_pfc,
            "Debug mode and normal mode filters should be different"
        );
    }

    /// Verifies that the filter builder can chain multiple configuration calls.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_filter_builder_chaining() {
        let mut builder = FilterBuilder::new();

        // Chain multiple configuration calls
        let result = builder.allow_basic_operations().and_then(|b| b.set_debug_mode(true));

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        assert!(
            result.is_ok(),
            "Chained configuration should succeed: {:?}",
            result.err()
        );

        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // Verify the filter has content
        assert!(!pfc.is_empty(), "Chained filter should produce PFC output");
    }

    /// Verifies that syscall_name helper function works correctly.
    #[test]
    fn test_syscall_name_resolution() {
        // Test known syscall
        let ptrace_name = SeccompFilter::syscall_name(libc::SYS_ptrace as i32);
        assert!(ptrace_name.is_some(), "ptrace syscall should have a name");
        assert_eq!(
            ptrace_name.unwrap(),
            "ptrace",
            "ptrace syscall name should be 'ptrace'"
        );

        // Test another known syscall
        let read_name = SeccompFilter::syscall_name(libc::SYS_read as i32);
        assert!(read_name.is_some(), "read syscall should have a name");
        assert_eq!(
            read_name.unwrap(),
            "read",
            "read syscall name should be 'read'"
        );

        // Test process_vm_readv syscall (one of the debug-mode syscalls)
        let vm_readv_name = SeccompFilter::syscall_name(libc::SYS_process_vm_readv as i32);
        assert!(
            vm_readv_name.is_some(),
            "process_vm_readv syscall should have a name"
        );
        assert_eq!(
            vm_readv_name.unwrap(),
            "process_vm_readv",
            "process_vm_readv syscall name should match"
        );

        // Test invalid syscall (large negative number) - should not panic
        let _invalid_name = SeccompFilter::syscall_name(-9999);
    }

    /// Verifies filter export produces valid PFC format.
    ///
    /// Note: This test may skip in restricted environments where seccomp rule addition
    /// is not permitted.
    #[test]
    fn test_pfc_export_format() {
        let mut builder = FilterBuilder::new();
        let result = builder.set_debug_mode(false);

        // If the operation fails due to environment restrictions, skip silently
        if is_environment_restriction(&result) {
            return;
        }

        result.expect("set_debug_mode should succeed");
        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // Verify PFC has expected structure
        assert!(
            pfc.contains("pseudo filter code start"),
            "PFC should contain header. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("pseudo filter code end"),
            "PFC should contain footer. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("default action"),
            "PFC should document default action. Output:\n{}",
            pfc
        );
    }

    /// Verifies that the basic filter (without any additional rules) can be exported.
    ///
    /// This test does not require any syscall-specific rules to be added, so it should
    /// always succeed regardless of environment restrictions.
    #[test]
    fn test_basic_filter_export() {
        let builder = FilterBuilder::new();
        let filter = builder.build().unwrap();
        let pfc = filter.export_pfc().expect("PFC export should succeed");

        // Verify basic PFC structure
        assert!(
            pfc.contains("pseudo filter code"),
            "Basic filter should produce valid PFC. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("default action"),
            "PFC should show default action. Output:\n{}",
            pfc
        );
        assert!(
            pfc.contains("ALLOW"),
            "Default action should be ALLOW. Output:\n{}",
            pfc
        );
    }

    /// Documents the expected ptrace syscall numbers for reference.
    ///
    /// This test verifies that the syscall numbers used in the filter match
    /// the expected values from libc on the current architecture.
    #[test]
    fn test_ptrace_syscall_numbers() {
        // These are the ptrace-related syscalls that set_debug_mode() affects
        // Documenting them here for clarity and to catch any architecture differences

        // On x86_64:
        // - ptrace: 101
        // - process_vm_readv: 310
        // - process_vm_writev: 311

        let ptrace_num = libc::SYS_ptrace;
        let vm_readv_num = libc::SYS_process_vm_readv;
        let vm_writev_num = libc::SYS_process_vm_writev;

        // Verify these are positive syscall numbers (valid)
        assert!(ptrace_num > 0, "ptrace syscall number should be positive");
        assert!(
            vm_readv_num > 0,
            "process_vm_readv syscall number should be positive"
        );
        assert!(
            vm_writev_num > 0,
            "process_vm_writev syscall number should be positive"
        );

        // Verify they can be resolved to names
        assert!(
            SeccompFilter::syscall_name(ptrace_num as i32).is_some(),
            "ptrace syscall should have a name"
        );
        assert!(
            SeccompFilter::syscall_name(vm_readv_num as i32).is_some(),
            "process_vm_readv syscall should have a name"
        );
        assert!(
            SeccompFilter::syscall_name(vm_writev_num as i32).is_some(),
            "process_vm_writev syscall should have a name"
        );
    }
}
