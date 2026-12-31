// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Low-priority hooks for subprocess spawning that automatically propagate library injection.
//!
//! These hooks intercept subprocess spawning functions (execve, posix_spawn, etc.) and
//! automatically modify the environment to include LD_PRELOAD or DYLD_INSERT_LIBRARIES
//! when auto-propagation is enabled.
//!
//! On macOS, when propagation is active, SIP-protected binaries (under /bin, /usr/bin, etc.)
//! are automatically rewritten to use sandbox-tools equivalents when available. This ensures
//! that DYLD_INSERT_LIBRARIES is not stripped by SIP, allowing shim injection to work
//! transitively through child processes.
//!
//! The hooks use a low priority (1000) to ensure they run after application-specific hooks.

// Suppress expected warnings from macro-generated code
#![allow(non_camel_case_types)]
#![allow(private_interfaces)]
#![allow(static_mut_refs)]

#[cfg(any(target_os = "linux", feature = "propagation-hooks-env-control"))]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(any(target_os = "macos", target_os = "ios"))]
use crate::auto_propagation::strip_registered_injection;
#[cfg(target_os = "linux")]
use crate::auto_propagation::{
    child_env_arms_exec_veto, leave_marker_honoured, modify_envp_with_own_only,
    strip_own_and_propagate_others, target_is_ptrace_debugger,
};
use crate::auto_propagation::{free_modified_envp, modify_envp_with_injection, rebuild_required};
#[allow(unused_imports)]
use crate::{call_next, hook};

// Import SIP rewriting on macOS
#[cfg(any(target_os = "macos", target_os = "ios"))]
use crate::env_script_rewrite::EnvScriptRewrite;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use crate::sip_rewrite::SipRewriteState;

// Use a low priority (high number) so these hooks run after application hooks
const PROPAGATION_PRIORITY: i32 = 1000;

/// Per-library in-process bypass latch (`specs/Command-Execution-Tracing.md` § 10a).
/// Set only by a library's own constructor when trace-only policy determines
/// this library must pass through untouched in the current process (never
/// affects other co-loaded libraries).
#[cfg(target_os = "linux")]
static BYPASS_PROPAGATION_HOOKS: AtomicBool = AtomicBool::new(false);

/// Bypass THIS library's propagation hooks in the current process.
#[cfg(target_os = "linux")]
pub fn bypass_propagation_hooks_in_process() {
    BYPASS_PROPAGATION_HOOKS.store(true, Ordering::Release);
}

/// The environment block for a child of `envp`: NULL to pass `envp`
/// unchanged, or a rebuilt block to pass and then free. `Err` when the block
/// is required but could not be built ([`rebuild_required`]): the exec is
/// refused rather than started without the hooks (Command-Execution-Tracing.md
/// § 8).
unsafe fn child_env(envp: *const *mut libc::c_char) -> Result<*mut *mut libc::c_char, ()> {
    let modified = modify_envp_with_injection(envp);
    if modified.is_null() && rebuild_required() {
        Err(())
    } else {
        Ok(modified)
    }
}

/// Target-aware child environment on Linux: when spawning a recognised ptrace
/// or binary-instrumentation debugger under a trace-only policy where the
/// child's environment does NOT arm `AH_SAFETY_EXEC_VETO`, strip ONLY this
/// library's own preload entry while preserving every other library (including
/// isolation shims) (`specs/Command-Execution-Tracing.md` § 10a).
#[cfg(target_os = "linux")]
unsafe fn child_env_for_target(
    target: *const libc::c_char,
    envp: *const *mut libc::c_char,
) -> Result<*mut *mut libc::c_char, ()> {
    if !crate::latched_env::armed()
        && target_is_ptrace_debugger(target)
        && !child_env_arms_exec_veto(envp)
    {
        if leave_marker_honoured() {
            return Ok(strip_own_and_propagate_others(envp));
        }
        // An unarmed sibling library that does not honour leave markers (such
        // as an isolation shim) propagates only its own node so another library
        // that omitted itself for the debugger target is not re-added.
        let modified = modify_envp_with_own_only(envp);
        return if modified.is_null() && rebuild_required() {
            Err(())
        } else {
            Ok(modified)
        };
    }
    child_env(envp)
}

#[cfg(not(target_os = "linux"))]
#[inline(always)]
unsafe fn child_env_for_target(
    _target: *const libc::c_char,
    envp: *const *mut libc::c_char,
) -> Result<*mut *mut libc::c_char, ()> {
    child_env(envp)
}

/// An `exec*` refused for want of a child environment: `ENOMEM`, as the
/// kernel reports an exec it has no memory for.
fn refuse_exec() -> libc::c_int {
    fail_with(libc::ENOMEM)
}

/// `-1` with `errno` set to `code`, as an `exec*` reports failure.
fn fail_with(code: libc::c_int) -> libc::c_int {
    // SAFETY: both accessors return this thread's errno.
    unsafe {
        #[cfg(target_os = "linux")]
        {
            *libc::__errno_location() = code;
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            *libc::__error() = code;
        }
    }
    -1
}

#[cfg(feature = "propagation-hooks-env-control")]
const PROPAGATION_ENV_VAR: &str = "STACKABLE_PROPAGATION_HOOKS";

#[cfg(feature = "propagation-hooks-env-control")]
static PROPAGATION_HOOKS_ACTIVE: AtomicBool = AtomicBool::new(true);

#[cfg(feature = "propagation-hooks-env-control")]
fn compute_propagation_hook_state() -> bool {
    match std::env::var(PROPAGATION_ENV_VAR) {
        Ok(value) => {
            let normalized = value.trim().to_ascii_lowercase();
            !(normalized.is_empty()
                || normalized == "0"
                || normalized == "false"
                || normalized == "off")
        }
        Err(std::env::VarError::NotPresent) => true,
        Err(_) => true,
    }
}

#[cfg(feature = "propagation-hooks-env-control")]
#[ctor::ctor]
fn initialize_propagation_guard() {
    let enabled = compute_propagation_hook_state();
    PROPAGATION_HOOKS_ACTIVE.store(enabled, Ordering::Release);
}

#[cfg(feature = "propagation-hooks-env-control")]
#[inline]
fn propagation_hooks_enabled() -> bool {
    #[cfg(target_os = "linux")]
    {
        !BYPASS_PROPAGATION_HOOKS.load(Ordering::Acquire)
            && PROPAGATION_HOOKS_ACTIVE.load(Ordering::Acquire)
    }
    #[cfg(not(target_os = "linux"))]
    {
        PROPAGATION_HOOKS_ACTIVE.load(Ordering::Acquire)
    }
}

#[cfg(not(feature = "propagation-hooks-env-control"))]
#[inline(always)]
fn propagation_hooks_enabled() -> bool {
    #[cfg(target_os = "linux")]
    {
        !BYPASS_PROPAGATION_HOOKS.load(Ordering::Acquire)
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

/// macOS: create, at load and so before this process forks, the table the
/// exec targets' pointer-authentication observations are cached in. A shell
/// judges each program it runs in the child it forks for it; with the table
/// made here, what one child observes reaches the shell and its later
/// children, and `/bin/date` run a thousand times is observed once
/// (`exec_image_compat::share_observations_with_forked_children`).
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[ctor::ctor]
fn share_exec_image_observations_with_forked_children() {
    // An inactive copy's exec hooks never run, so it needs no table.
    if !crate::dyld_insert_libraries::this_copy_is_active() {
        return;
    }
    crate::image_compat::share_observations_with_forked_children();
}

/// macOS: the environment for a child that runs `target` (after any SIP
/// rewrite), given `injected` — the environment
/// [`modify_envp_with_injection`] built from `envp`.
///
/// dyld terminates a process whose inserted library it cannot load: an image
/// without a slice of this architecture, an `arm64e` image the kernel runs
/// with pointer authentication enabled (`/usr/bin/env`, `git`, `ls`, … —
/// but not the shells, which run with it disabled and load the libraries),
/// or a Node.js single executable application (`crate::image_compat`). For
/// such a target the propagated environment is replaced by `envp` with
/// registered libraries removed (or with only this library and any loaded
/// copies of it removed when `cfg(ah_shim_own_strip_macos)` is enabled;
/// default builds keep standard macOS behavior): the child runs untraced
/// instead of being killed.
/// `search`: `target` is a `posix_spawnp` file, looked up in `PATH` as that
/// call does; otherwise it is the path the kernel is given (`execve`,
/// `posix_spawn`: a bare name is relative to the working directory). Returns
/// the environment to use and free (NULL: use `envp` unchanged).
#[cfg(any(target_os = "macos", target_os = "ios"))]
unsafe fn withhold_from_incompatible_image(
    target: *const libc::c_char,
    search: bool,
    envp: *const *mut libc::c_char,
    injected: *mut *mut libc::c_char,
) -> *mut *mut libc::c_char {
    if injected.is_null() || target.is_null() {
        return injected;
    }
    let target = std::ffi::CStr::from_ptr(target);
    let resolved = search.then(|| crate::image_compat::resolve_executable(target)).flatten();
    let image = resolved.as_deref().unwrap_or(target);
    if crate::image_compat::can_load_injected_libraries(image) {
        return injected;
    }
    free_modified_envp(injected);
    strip_registered_injection(envp)
}

// execve: int execve(const char *pathname, char *const argv[], char *const envp[])
//
// Reference: https://man7.org/linux/man-pages/man2/execve.2.html
// This is the fundamental exec system call. All other exec variants eventually call this.
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn execve(
        pathname: *const libc::c_char,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => propagate_execve {
        if !propagation_hooks_enabled() {
            return call_next!(pathname, argv, envp);
        }
        // Modify the environment to include library injection
        let Ok(modified_envp) = child_env_for_target(pathname, envp) else {
            return refuse_exec();
        };

        // On macOS a `#!/usr/bin/env NAME` script runs through `NAME`
        // directly, so the libraries reach it (`EnvScriptRewrite`).
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let env_script = if !modified_envp.is_null() {
            EnvScriptRewrite::for_exec(pathname, argv, envp)
        } else {
            None
        };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let (pathname, argv) = match &env_script {
            Some(rewrite) => (rewrite.path(), rewrite.argv()),
            None => (pathname, argv),
        };

        // On macOS, if we're propagating libraries (modified_envp is non-null),
        // try to rewrite SIP-protected paths to sandbox-tools equivalents.
        // This ensures DYLD_INSERT_LIBRARIES isn't stripped by SIP.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let sip_state = if !modified_envp.is_null() {
            SipRewriteState::from_c_path(pathname)
        } else {
            SipRewriteState { rewritten_path: None }
        };

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let final_pathname = sip_state.path_ptr().unwrap_or(pathname);

        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let final_pathname = pathname;

        // ... and never into an image that cannot load them.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let modified_envp = withhold_from_incompatible_image(final_pathname, false, envp, modified_envp);

        // Use modified environment if available, otherwise use original
        let final_envp = if !modified_envp.is_null() {
            modified_envp as *const *mut libc::c_char
        } else {
            envp
        };

        // Call the next hook in the chain
        let result = call_next!(final_pathname, argv, final_envp);

        // Clean up the modified environment
        if !modified_envp.is_null() {
            free_modified_envp(modified_envp);
        }

        result
    }
}

// execvp: int execvp(const char *file, char *const argv[])
//
// Reference: https://man7.org/linux/man-pages/man3/exec.3.html
// This variant searches for the file in PATH and uses the current environment.
// We need to hook this to ensure propagation even when the caller doesn't specify envp.
#[cfg(any(target_os = "macos", target_os = "linux"))]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn execvp(
        file: *const libc::c_char,
        argv: *const *mut libc::c_char
    ) -> libc::c_int => propagate_execvp {
        if !propagation_hooks_enabled() {
            return call_next!(file, argv);
        }
        #[cfg(target_os = "linux")]
        {
            // glibc runs `execvp` through its internal `__execve` with the
            // process environment, which this hook would never see again:
            // passing it through let a caller that had cleared `environ`
            // start an unhooked child. So the environment is rebuilt here
            // and the real `execvpe` — the same `PATH` search and `ENOEXEC`
            // retry — is given it (Command-Execution-Tracing.md § 8).
            return exec_with_rebuilt_environ_for_target(file, |envp| {
                crate::call_real!(execvpe, file, argv, envp)
            });
        }
        #[cfg(not(target_os = "linux"))]
        call_next!(file, argv)
    }
}

// execv: int execv(const char *path, char *const argv[])
//
// Reference: https://man7.org/linux/man-pages/man3/exec.3.html
// Similar to execvp but doesn't search PATH.
#[cfg(any(target_os = "macos", target_os = "linux"))]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn execv(
        path: *const libc::c_char,
        argv: *const *mut libc::c_char
    ) -> libc::c_int => propagate_execv {
        if !propagation_hooks_enabled() {
            return call_next!(path, argv);
        }
        #[cfg(target_os = "linux")]
        {
            // As `execvp`: rebuilt here, then the real `execve`.
            return exec_with_rebuilt_environ_for_target(path, |envp| {
                crate::call_real!(execve, path, argv, envp)
            });
        }
        #[cfg(not(target_os = "linux"))]
        call_next!(path, argv)
    }
}

// execvpe: int execvpe(const char *file, char *const argv[], char *const envp[])
//
// Reference: https://man7.org/linux/man-pages/man3/exec.3.html
// GNU extension that searches PATH and accepts envp.
#[cfg(target_os = "linux")]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn execvpe(
        file: *const libc::c_char,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => propagate_execvpe {
        if !propagation_hooks_enabled() {
            return call_next!(file, argv, envp);
        }
        let Ok(modified_envp) = child_env_for_target(file, envp) else {
            return refuse_exec();
        };

        let final_envp = if !modified_envp.is_null() {
            modified_envp as *const *mut libc::c_char
        } else {
            envp
        };

        let result = call_next!(file, argv, final_envp);

        if !modified_envp.is_null() {
            free_modified_envp(modified_envp);
        }

        result
    }
}

// execveat: int execveat(int dirfd, const char *pathname, char *const argv[],
//                        char *const envp[], int flags)
//
// Reference: https://man7.org/linux/man-pages/man2/execveat.2.html
// Linux-specific variant that can execute relative to a directory fd.
#[cfg(target_os = "linux")]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn execveat(
        dirfd: libc::c_int,
        pathname: *const libc::c_char,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char,
        flags: libc::c_int
    ) -> libc::c_int => propagate_execveat {
        // glibc 2.34; on an older C library a caller only reaches this
        // hook through `dlsym` (`crate::ld_preload::real_exists`).
        if !crate::real_exists!("execveat") {
            return fail_with(libc::ENOSYS);
        }
        if !propagation_hooks_enabled() {
            return call_next!(dirfd, pathname, argv, envp, flags);
        }
        let Ok(modified_envp) = child_env_for_target(pathname, envp) else {
            return refuse_exec();
        };

        let final_envp = if !modified_envp.is_null() {
            modified_envp as *const *mut libc::c_char
        } else {
            envp
        };

        let result = call_next!(dirfd, pathname, argv, final_envp, flags);

        if !modified_envp.is_null() {
            free_modified_envp(modified_envp);
        }

        result
    }
}

// posix_spawn: int posix_spawn(pid_t *pid, const char *path,
//                               const posix_spawn_file_actions_t *file_actions,
//                               const posix_spawnattr_t *attrp,
//                               char *const argv[], char *const envp[])
//
// Reference: https://pubs.opengroup.org/onlinepubs/9699919799/functions/posix_spawn.html
// POSIX standard function for spawning processes with more control than fork+exec.
#[cfg(any(target_os = "macos", target_os = "linux"))]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn posix_spawn(
        pid: *mut libc::pid_t,
        path: *const libc::c_char,
        file_actions: *const libc::posix_spawn_file_actions_t,
        attrp: *const libc::posix_spawnattr_t,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => propagate_posix_spawn {
        if !propagation_hooks_enabled() {
            return call_next!(pid, path, file_actions, attrp, argv, envp);
        }
        let Ok(modified_envp) = child_env_for_target(path, envp) else {
            return libc::ENOMEM;
        };

        // A `#!/usr/bin/env NAME` script runs through `NAME` directly.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let env_script = if !modified_envp.is_null() {
            EnvScriptRewrite::for_exec(path, argv, envp)
        } else {
            None
        };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let (path, argv) = match &env_script {
            Some(rewrite) => (rewrite.path(), rewrite.argv()),
            None => (path, argv),
        };

        // On macOS, if we're propagating libraries, try SIP path rewriting
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let sip_state = if !modified_envp.is_null() {
            SipRewriteState::from_c_path(path)
        } else {
            SipRewriteState { rewritten_path: None }
        };

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let final_path = sip_state.path_ptr().unwrap_or(path);

        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let final_path = path;

        // Never into an image that cannot load the propagated libraries.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let modified_envp = withhold_from_incompatible_image(final_path, false, envp, modified_envp);

        let final_envp = if !modified_envp.is_null() {
            modified_envp as *const *mut libc::c_char
        } else {
            envp
        };

        let result = call_next!(pid, final_path, file_actions, attrp, argv, final_envp);

        if !modified_envp.is_null() {
            free_modified_envp(modified_envp);
        }

        result
    }
}

// posix_spawnp: int posix_spawnp(pid_t *pid, const char *file,
//                                 const posix_spawn_file_actions_t *file_actions,
//                                 const posix_spawnattr_t *attrp,
//                                 char *const argv[], char *const envp[])
//
// Reference: https://pubs.opengroup.org/onlinepubs/9699919799/functions/posix_spawn.html
// Like posix_spawn but searches PATH for the file.
#[cfg(any(target_os = "macos", target_os = "linux"))]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn posix_spawnp(
        pid: *mut libc::pid_t,
        file: *const libc::c_char,
        file_actions: *const libc::posix_spawn_file_actions_t,
        attrp: *const libc::posix_spawnattr_t,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => propagate_posix_spawnp {
        if !propagation_hooks_enabled() {
            return call_next!(pid, file, file_actions, attrp, argv, envp);
        }
        let Ok(modified_envp) = child_env_for_target(file, envp) else {
            return libc::ENOMEM;
        };

        // A `#!/usr/bin/env NAME` script (found in PATH) runs through `NAME`
        // directly; posix_spawnp takes the interpreter's absolute path as is.
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let env_script = if !modified_envp.is_null() {
            EnvScriptRewrite::for_spawnp(file, argv, envp)
        } else {
            None
        };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let (file, argv) = match &env_script {
            Some(rewrite) => (rewrite.path(), rewrite.argv()),
            None => (file, argv),
        };

        // On macOS, if we're propagating libraries, try SIP path rewriting
        // This only applies if file is an absolute path
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let sip_state = if !modified_envp.is_null() {
            SipRewriteState::from_c_path(file)
        } else {
            SipRewriteState { rewritten_path: None }
        };

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let final_file = sip_state.path_ptr().unwrap_or(file);

        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let final_file = file;

        // Never into an image that cannot load the propagated libraries
        // (`file` is looked up in PATH, as posix_spawnp does).
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let modified_envp = withhold_from_incompatible_image(final_file, true, envp, modified_envp);

        let final_envp = if !modified_envp.is_null() {
            modified_envp as *const *mut libc::c_char
        } else {
            envp
        };

        let result = call_next!(pid, final_file, file_actions, attrp, argv, final_envp);

        if !modified_envp.is_null() {
            free_modified_envp(modified_envp);
        }

        result
    }
}

// ── Linux: the entry points glibc implements over its internal symbols ────
//
// `execv`/`execvp` above rebuild and call the real `execve`/`execvpe`,
// because an application hook (the command-trace shim's) has already seen
// them. The cost: no other library's `execve` hook sees that exec, and the
// rebuild applies the latched table of the library whose propagation hook
// ran first. Only the command-trace shim declares a table today, so that is
// the whole configuration; a second library that declares one must make
// these two go through the hooked `execve` instead (guarding against its own
// hooks running twice). The ones below have no application hook, so they start the child
// through the exported, hooked symbol instead — the whole chain runs, the
// exec-time veto included. The variadic and stream-shaped ones (`execl*`,
// `system`, `popen`, `wordexp`) are in `exec_wrappers.c`
// (Command-Execution-Tracing.md § 8).

/// Run `exec` with the process environment rebuilt for `target`, and release
/// the rebuilt block if `exec` returns. `errno` is what `exec` left.
#[cfg(target_os = "linux")]
unsafe fn exec_with_rebuilt_environ_for_target(
    target: *const libc::c_char,
    exec: impl FnOnce(*const *mut libc::c_char) -> libc::c_int,
) -> libc::c_int {
    extern "C" {
        static mut environ: *mut *mut libc::c_char;
    }
    let current = environ as *const *mut libc::c_char;
    let Ok(rebuilt) = child_env_for_target(target, current) else {
        return refuse_exec();
    };
    let envp = if rebuilt.is_null() {
        current
    } else {
        rebuilt as *const *mut libc::c_char
    };
    let result = exec(envp);
    let saved = *libc::__errno_location();
    if !rebuilt.is_null() {
        free_modified_envp(rebuilt);
    }
    *libc::__errno_location() = saved;
    result
}

/// The `/proc/self/fd/N` path of `fd`, NUL-terminated, in `buffer`.
#[cfg(target_os = "linux")]
fn proc_fd_path(fd: libc::c_int, buffer: &mut [u8; 32]) -> *const libc::c_char {
    const PREFIX: &[u8] = b"/proc/self/fd/";
    buffer[..PREFIX.len()].copy_from_slice(PREFIX);
    let mut digits = [0u8; 12];
    let mut value = fd.unsigned_abs();
    let mut count = 0;
    loop {
        digits[count] = b'0' + (value % 10) as u8;
        count += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    for index in 0..count {
        buffer[PREFIX.len() + index] = digits[count - 1 - index];
    }
    buffer[PREFIX.len() + count] = 0;
    buffer.as_ptr().cast()
}

// fexecve: int fexecve(int fd, char *const argv[], char *const envp[])
//
// Reference: https://man7.org/linux/man-pages/man3/fexecve.3.html — glibc
// runs the descriptor through `/proc/self/fd/N` (or `execveat`) internally.
// Here the same path goes through the hooked `execve`.
#[cfg(target_os = "linux")]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn fexecve(
        fd: libc::c_int,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => propagate_fexecve {
        if !propagation_hooks_enabled() || fd < 0 {
            return call_next!(fd, argv, envp);
        }
        let mut buffer = [0u8; 32];
        let path = proc_fd_path(fd, &mut buffer);
        crate::ld_preload::with_reentrancy(|| libc::execve(path, argv.cast(), envp.cast()))
    }
}

// pidfd_spawn: int pidfd_spawn(int *pidfd, const char *path,
//     const posix_spawn_file_actions_t *, const posix_spawnattr_t *,
//     char *const argv[], char *const envp[])
//
// Reference: https://man7.org/linux/man-pages/man3/pidfd_spawn.3.html
// (glibc 2.39). glibc creates the descriptor with the process
// (`CLONE_PIDFD`) and execs with the `envp` it is given, so the rebuilt
// environment is all this hook supplies; the exec-time veto is the
// command-trace shim's own `pidfd_spawn` hook. Emulating the call over
// `posix_spawn` and `pidfd_open` instead would race with a caller that has
// `SIGCHLD` ignored, or another thread's `waitpid(-1)`, reaping the child
// before its descriptor is opened.
#[cfg(target_os = "linux")]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn pidfd_spawn(
        pidfd: *mut libc::c_int,
        path: *const libc::c_char,
        file_actions: *const libc::posix_spawn_file_actions_t,
        attrp: *const libc::posix_spawnattr_t,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => propagate_pidfd_spawn {
        // glibc 2.39; on an older C library a caller only reaches this
        // hook through `dlsym` (`crate::ld_preload::real_exists`), and the
        // function returns its error rather than setting `errno`.
        if !crate::real_exists!("pidfd_spawn") {
            return libc::ENOSYS;
        }
        if !propagation_hooks_enabled() {
            return call_next!(pidfd, path, file_actions, attrp, argv, envp);
        }
        let Ok(modified_envp) = child_env_for_target(path, envp) else {
            return libc::ENOMEM;
        };
        let final_envp = if modified_envp.is_null() { envp } else { modified_envp as *const _ };
        let result = call_next!(pidfd, path, file_actions, attrp, argv, final_envp);
        if !modified_envp.is_null() {
            free_modified_envp(modified_envp);
        }
        result
    }
}

#[cfg(target_os = "linux")]
hook! {
    priority: PROPAGATION_PRIORITY,
    unsafe fn pidfd_spawnp(
        pidfd: *mut libc::c_int,
        file: *const libc::c_char,
        file_actions: *const libc::posix_spawn_file_actions_t,
        attrp: *const libc::posix_spawnattr_t,
        argv: *const *mut libc::c_char,
        envp: *const *mut libc::c_char
    ) -> libc::c_int => propagate_pidfd_spawnp {
        // glibc 2.39; on an older C library a caller only reaches this
        // hook through `dlsym` (`crate::ld_preload::real_exists`), and the
        // function returns its error rather than setting `errno`.
        if !crate::real_exists!("pidfd_spawnp") {
            return libc::ENOSYS;
        }
        if !propagation_hooks_enabled() {
            return call_next!(pidfd, file, file_actions, attrp, argv, envp);
        }
        let Ok(modified_envp) = child_env_for_target(file, envp) else {
            return libc::ENOMEM;
        };
        let final_envp = if modified_envp.is_null() { envp } else { modified_envp as *const _ };
        let result = call_next!(pidfd, file, file_actions, attrp, argv, final_envp);
        if !modified_envp.is_null() {
            free_modified_envp(modified_envp);
        }
        result
    }
}

/// Make the process environment what a child of it would be given, for
/// `exec_wrappers.c`'s `wordexp`.
///
/// `wordexp` runs command substitution through glibc's internal exec with the
/// process environment, which no hook sees. Swapping `environ` for the
/// duration of the call would leave the C library holding pointers into a
/// block that is unmapped afterwards (and lose a `setenv` made meanwhile, by
/// another thread or by `wordexp`'s own `${X=value}`), so instead the
/// difference is written into the process environment with `setenv` and
/// `unsetenv`, and stays: every entry the rebuild has is set to its value, and
/// every variable the rebuild drops is unset. The process then carries the
/// session's configuration it latched at load — what its children get anyway.
///
/// This allocates, as `setenv` does; `wordexp` is not an exec-time call and
/// allocates itself. Returns 0, or -1 when an armed rebuild failed.
#[cfg(target_os = "linux")]
unsafe extern "C" fn apply_child_environment() -> libc::c_int {
    extern "C" {
        static mut environ: *mut *mut libc::c_char;
    }
    let Ok(rebuilt) = child_env(environ as *const *mut libc::c_char) else {
        return -1;
    };
    if rebuilt.is_null() {
        return 0;
    }
    let split = |entry: &[u8]| -> (Vec<u8>, Vec<u8>) {
        let at = entry.iter().position(|byte| *byte == b'=').unwrap_or(entry.len());
        (
            entry[..at].to_vec(),
            entry.get(at + 1..).unwrap_or_default().to_vec(),
        )
    };
    let wanted: Vec<(Vec<u8>, Vec<u8>)> = crate::latched_env::entries(rebuilt)
        .iter()
        .map(|&raw| split(std::ffi::CStr::from_ptr(raw).to_bytes()))
        .collect();
    free_modified_envp(rebuilt);

    for (name, value) in &wanted {
        let (Ok(name), Ok(value)) = (
            std::ffi::CString::new(name.as_slice()),
            std::ffi::CString::new(value.as_slice()),
        ) else {
            continue;
        };
        let now = libc::getenv(name.as_ptr());
        if now.is_null() || std::ffi::CStr::from_ptr(now) != value.as_c_str() {
            libc::setenv(name.as_ptr(), value.as_ptr(), 1);
        }
    }
    // Collected first: `unsetenv` rewrites the array being walked.
    let dropped: Vec<std::ffi::CString> =
        crate::latched_env::entries(environ as *const *mut libc::c_char)
            .iter()
            .map(|&raw| split(std::ffi::CStr::from_ptr(raw).to_bytes()).0)
            .filter(|name| !wanted.iter().any(|(kept, _)| kept == name))
            .filter_map(|name| std::ffi::CString::new(name).ok())
            .collect();
    for name in dropped {
        libc::unsetenv(name.as_ptr());
    }
    0
}

/// Hand `exec_wrappers.c` the environment step its `wordexp` uses.
#[cfg(target_os = "linux")]
#[ctor::ctor]
fn register_environ_callbacks() {
    extern "C" {
        fn stackable_hooks_set_environ_callback(apply: unsafe extern "C" fn() -> libc::c_int);
    }
    unsafe { stackable_hooks_set_environ_callback(apply_child_environment) };
}
