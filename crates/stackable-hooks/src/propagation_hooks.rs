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

#[cfg(feature = "propagation-hooks-env-control")]
use core::sync::atomic::{AtomicBool, Ordering};

#[cfg(any(target_os = "macos", target_os = "ios"))]
use crate::auto_propagation::strip_registered_injection;
use crate::auto_propagation::{free_modified_envp, modify_envp_with_injection};
#[allow(unused_imports)]
use crate::{call_next, hook};

// Import SIP rewriting on macOS
#[cfg(any(target_os = "macos", target_os = "ios"))]
use crate::env_script_rewrite::EnvScriptRewrite;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use crate::sip_rewrite::SipRewriteState;

// Use a low priority (high number) so these hooks run after application hooks
const PROPAGATION_PRIORITY: i32 = 1000;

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
    PROPAGATION_HOOKS_ACTIVE.load(Ordering::Acquire)
}

#[cfg(not(feature = "propagation-hooks-env-control"))]
#[inline(always)]
fn propagation_hooks_enabled() -> bool {
    true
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
/// such a target the propagated environment is replaced by `envp` with the
/// registered libraries removed: the child runs untraced instead of being
/// killed. `search`: `target` is a `posix_spawnp` file, looked up in `PATH`
/// as that call does; otherwise it is the path the kernel is given
/// (`execve`, `posix_spawn`: a bare name is relative to the working
/// directory). Returns the environment to use and free (NULL: use `envp`
/// unchanged).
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
        let modified_envp = modify_envp_with_injection(envp);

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
        // Note: execvp doesn't take an envp parameter, so we can't modify it here.
        // However, we've already modified the process environment via setenv if needed.
        // Just pass through to the next hook.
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
        // Like execvp, this uses the current environment, so just pass through.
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
        let modified_envp = modify_envp_with_injection(envp);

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
        if !propagation_hooks_enabled() {
            return call_next!(dirfd, pathname, argv, envp, flags);
        }
        let modified_envp = modify_envp_with_injection(envp);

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
        let modified_envp = modify_envp_with_injection(envp);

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
        let modified_envp = modify_envp_with_injection(envp);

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
