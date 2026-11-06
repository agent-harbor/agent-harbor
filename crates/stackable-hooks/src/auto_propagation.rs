// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Auto-propagation of library injection to child processes.
//!
//! This module provides per-library tracking of auto-propagation preferences.
//! Each library that uses stackable-hooks can independently enable or disable
//! auto-propagation. Only libraries that enable it will be propagated to child
//! processes.

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::ffi::{CStr, CString};

// External reference to the global environment pointer
// https://pubs.opengroup.org/onlinepubs/9699919799/functions/environ.html
extern "C" {
    #[allow(improper_ctypes)]
    static mut environ: *mut *mut libc::c_char;
}

/// Node in the per-library propagation registry
///
/// Each library that uses stackable-hooks gets one static node that tracks
/// whether that library wants auto-propagation enabled.
#[repr(C)]
struct PropagationNode {
    next: *mut PropagationNode,
    library_path: *const libc::c_char,
    enabled: AtomicBool,
}

/// Global registry of libraries and their propagation preferences
///
/// This registry is shared across all libraries via the canonical_symbol mechanism,
/// ensuring all libraries see the same list.
///
/// `lock` serialises the writers (registration, in each library's
/// constructor). Readers walk the list without it: the exec and spawn
/// propagation hooks read it in children forked from multithreaded processes,
/// where a lock another thread held at the fork is never released, so a
/// reader taking it could wait forever. The list only grows, at its head, and
/// a node is fully written before it is published there (see
/// [`registry_head`]), so a reader sees a consistent prefix.
#[repr(C)]
struct PropagationRegistry {
    lock: libc::pthread_mutex_t,
    head: *mut PropagationNode,
}

impl PropagationRegistry {
    const fn new() -> Self {
        Self {
            lock: libc::PTHREAD_MUTEX_INITIALIZER,
            head: std::ptr::null_mut(),
        }
    }
}

/// Global registry shared across all libraries
#[no_mangle]
static mut __STACKABLE_PROPAGATION_REGISTRY: PropagationRegistry = PropagationRegistry::new();

/// Per-library propagation node
///
/// Each library that links stackable-hooks gets its own static instance of this node.
/// It's registered in the global registry during library initialization.
///
/// It is deliberately **not** exported (`#[no_mangle]`): an exported node is
/// interposed like any other exported symbol, so a second copy of the library
/// (a shim preloaded on top of another copy of itself) registered the first
/// copy's node again, linking it to itself, and every walk of the registry
/// looped forever (each `execve` then grew the process until the host ran out
/// of memory). The registry itself stays exported: it is meant to be shared.
static mut __STACKABLE_PROPAGATION_NODE: PropagationNode = PropagationNode {
    next: std::ptr::null_mut(),
    library_path: std::ptr::null(),
    enabled: AtomicBool::new(false),
};

/// Environment variable name for Linux library injection
#[cfg(target_env = "gnu")]
const INJECT_VAR_NAME: &str = "LD_PRELOAD";

/// Environment variable name for macOS library injection
#[cfg(any(target_os = "macos", target_os = "ios"))]
const INJECT_VAR_NAME: &str = "DYLD_INSERT_LIBRARIES";

/// Get the canonical (shared) propagation registry across all libraries
///
/// # Safety
///
/// Returns a pointer to the shared registry. The caller must not hold the registry
/// lock when calling functions that might recursively acquire it.
#[cfg(any(target_os = "macos", target_os = "ios"))]
unsafe fn resolve_propagation_registry() -> *mut PropagationRegistry {
    crate::dyld_insert_libraries::canonical_symbol(
        "__STACKABLE_PROPAGATION_REGISTRY\0",
        core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_REGISTRY),
    )
}

/// Get the canonical (shared) propagation registry across all libraries (Linux version)
///
/// On Linux with glibc, we use dlsym(RTLD_DEFAULT) which is similar to canonical_symbol
///
/// # Safety
///
/// Returns a pointer to the shared registry.
#[cfg(target_env = "gnu")]
unsafe fn resolve_propagation_registry() -> *mut PropagationRegistry {
    let sym_name = CString::new("__STACKABLE_PROPAGATION_REGISTRY").unwrap();
    let ptr = libc::dlsym(libc::RTLD_DEFAULT, sym_name.as_ptr());
    if ptr.is_null() {
        core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_REGISTRY)
    } else {
        ptr as *mut PropagationRegistry
    }
}

/// The registry this library uses, resolved once (by the constructor that
/// registers this library) and then read without a symbol lookup, so the
/// propagation hooks neither allocate a name nor enter the dynamic loader on
/// every exec.
static REGISTRY: AtomicPtr<PropagationRegistry> = AtomicPtr::new(std::ptr::null_mut());

/// The shared registry (see [`REGISTRY`]).
///
/// # Safety
///
/// As [`resolve_propagation_registry`].
unsafe fn get_propagation_registry() -> *mut PropagationRegistry {
    let cached = REGISTRY.load(Ordering::Acquire);
    if !cached.is_null() {
        return cached;
    }
    let resolved = resolve_propagation_registry();
    REGISTRY.store(resolved, Ordering::Release);
    resolved
}

/// The registry's `head`, viewed as the atomic it is used as: published by
/// writers with release ordering after the node is complete, read with
/// acquire ordering. `AtomicPtr<T>` has the size and alignment of `*mut T`,
/// so the shared `#[repr(C)]` layout is unchanged for other loaded copies.
///
/// # Safety
///
/// `registry` must point to a live registry.
unsafe fn registry_head<'a>(registry: *mut PropagationRegistry) -> &'a AtomicPtr<PropagationNode> {
    &*(core::ptr::addr_of_mut!((*registry).head) as *const AtomicPtr<PropagationNode>)
}

/// The most nodes a walk of the registry visits: far more libraries than any
/// process preloads. Two older copies (which still export their node) loaded
/// together can link the registry into a loop; this bound keeps this copy's
/// walks finite, though the older copies' own walks still loop.
const MAX_REGISTRY_NODES: usize = 64;

/// Whether `node` is already linked into `registry` (the caller holds its
/// lock).
unsafe fn registry_contains(
    registry: *mut PropagationRegistry,
    node: *mut PropagationNode,
) -> bool {
    let mut current = registry_head(registry).load(Ordering::Acquire);
    let mut visited = 0;
    while !current.is_null() && visited < MAX_REGISTRY_NODES {
        if current == node {
            return true;
        }
        visited += 1;
        current = (*current).next;
    }
    false
}

/// Register this library's propagation node in the global registry.
///
/// This captures the library path using dladdr and adds the node to the registry.
///
/// # Safety
///
/// Must be called during library initialization.
unsafe fn register_propagation_node() {
    // Get our library path using dladdr on a symbol from this library
    let mut dl_info: MaybeUninit<libc::Dl_info> = MaybeUninit::uninit();
    let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
    if libc::dladdr(node_ptr as *const c_void, dl_info.as_mut_ptr()) != 0 {
        let dl_info = dl_info.assume_init();
        (*node_ptr).library_path = dl_info.dli_fname;

        // Register in the global registry
        let registry = get_propagation_registry();
        let lock_rc = libc::pthread_mutex_lock(&mut (*registry).lock as *mut _);
        if lock_rc != 0 {
            // Can't panic in ctor, just return
            return;
        }

        // Add to front of list. The check is defensive: no other copy can
        // name this node now that it is private.
        if !registry_contains(registry, node_ptr) {
            let head = registry_head(registry);
            (*node_ptr).next = head.load(Ordering::Acquire);
            head.store(node_ptr, Ordering::Release);
        }

        libc::pthread_mutex_unlock(&mut (*registry).lock as *mut _);
    }
}

/// Enable automatic propagation of this library to child processes.
///
/// When enabled, this specific library will be included in the LD_PRELOAD or
/// DYLD_INSERT_LIBRARIES environment variables of spawned subprocesses.
///
/// This must be called explicitly to opt into auto-propagation. Each library
/// can independently choose whether to propagate.
pub fn enable_auto_propagation() {
    unsafe {
        let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
        (*node_ptr).enabled.store(true, Ordering::Release);
    }
}

/// Disable automatic propagation of this library to child processes.
pub fn disable_auto_propagation() {
    unsafe {
        let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
        (*node_ptr).enabled.store(false, Ordering::Release);
    }
}

/// Get the libraries to propagate to child processes: every registered
/// library that enabled auto-propagation, in registry order.
///
/// Returns an empty list if no library wants propagation.
fn get_libraries_to_propagate() -> Vec<Vec<u8>> {
    unsafe {
        // No lock: see `PropagationRegistry`.
        let registry = get_propagation_registry();
        let mut paths: Vec<Vec<u8>> = Vec::new();
        let mut current = registry_head(registry).load(Ordering::Acquire);

        let mut visited = 0;
        while !current.is_null() && visited < MAX_REGISTRY_NODES {
            visited += 1;
            if (*current).enabled.load(Ordering::Acquire) && !(*current).library_path.is_null() {
                let path = CStr::from_ptr((*current).library_path).to_bytes();
                if !paths.iter().any(|existing| existing.as_slice() == path) {
                    paths.push(path.to_vec());
                }
            }
            current = (*current).next;
        }

        paths
    }
}

/// The separator written between entries of the injection variable.
const INJECT_VAR_SEPARATOR: u8 = if cfg!(unix) { b':' } else { b';' };

/// Whether `byte` separates entries of the injection variable as the loader
/// reads it: glibc's `ld.so` splits `LD_PRELOAD` on colons and spaces, dyld
/// splits `DYLD_INSERT_LIBRARIES` on colons.
fn is_inject_var_separator(byte: u8) -> bool {
    byte == INJECT_VAR_SEPARATOR || (cfg!(target_env = "gnu") && byte == b' ')
}

/// The injection variable's value for a child: `existing` (the value the
/// caller passed, `None` when it passed none) with each of `libs` that it
/// does not already name appended, in order.
///
/// The caller's entries are kept exactly as they were, order included: the
/// child must still load every library its parent asked for (another
/// tracer, a sanitizer runtime, a filesystem monitor), and a library already
/// named keeps its place. `same_library(entry, lib)` decides whether an
/// existing entry that is not `lib` itself is another path to it.
fn merge_injection_value(
    existing: Option<&[u8]>,
    libs: &[Vec<u8>],
    same_library: impl Fn(&[u8], &[u8]) -> bool,
) -> Vec<u8> {
    let existing = existing.unwrap_or_default();
    let entries: Vec<&[u8]> = existing
        .split(|byte| is_inject_var_separator(*byte))
        .filter(|entry| !entry.is_empty())
        .collect();
    let mut value = existing.to_vec();
    for lib in libs {
        let named = entries.contains(&lib.as_slice())
            || entries.iter().any(|entry| same_library(entry, lib));
        if named {
            continue;
        }
        if value.last().is_some_and(|byte| !is_inject_var_separator(*byte)) {
            value.push(INJECT_VAR_SEPARATOR);
        }
        value.extend_from_slice(lib);
    }
    value
}

/// Whether the injection-variable entry `entry` is another path to the
/// library at `lib`: both resolve to the same file.
fn names_library(entry: &[u8], lib: &[u8]) -> bool {
    match (realpath_bytes(entry), realpath_bytes(lib)) {
        (Some(entry), Some(lib)) => entry == lib,
        _ => false,
    }
}

/// Get every stackable-hooks library registered in this process, regardless of
/// whether it opted into propagation.
fn get_registered_libraries() -> Vec<Vec<u8>> {
    unsafe {
        // No lock: see `PropagationRegistry`.
        let registry = get_propagation_registry();
        let mut paths = Vec::new();
        let mut current = registry_head(registry).load(Ordering::Acquire);
        let mut visited = 0;
        while !current.is_null() && visited < MAX_REGISTRY_NODES {
            visited += 1;
            if !(*current).library_path.is_null() {
                let path = CStr::from_ptr((*current).library_path);
                push_library_path_variants(&mut paths, path.to_bytes());
            }
            current = (*current).next;
        }

        // Be defensive for early spawn paths: if the registry node was not
        // linked into the shared registry for any reason, dladdr on this
        // library's static node still tells us which injected image is running.
        let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
        let mut dl_info: MaybeUninit<libc::Dl_info> = MaybeUninit::uninit();
        if libc::dladdr(node_ptr as *const c_void, dl_info.as_mut_ptr()) != 0 {
            let dl_info = dl_info.assume_init();
            if !dl_info.dli_fname.is_null() {
                let path = CStr::from_ptr(dl_info.dli_fname);
                push_library_path_variants(&mut paths, path.to_bytes());
            }
        }

        paths
    }
}

fn push_library_path_variants(paths: &mut Vec<Vec<u8>>, path: &[u8]) {
    if !paths.iter().any(|existing| existing.as_slice() == path) {
        paths.push(path.to_vec());
    }
    if let Some(real_path) = realpath_bytes(path) {
        if !paths.iter().any(|existing| existing == &real_path) {
            paths.push(real_path);
        }
    }
}

fn realpath_bytes(path: &[u8]) -> Option<Vec<u8>> {
    let path = CString::new(path).ok()?;
    unsafe {
        let resolved = libc::realpath(path.as_ptr(), std::ptr::null_mut());
        if resolved.is_null() {
            return None;
        }
        let resolved_bytes = CStr::from_ptr(resolved).to_bytes().to_vec();
        libc::free(resolved as *mut libc::c_void);
        Some(resolved_bytes)
    }
}

/// Build a replacement injection entry for disabled auto-propagation.
///
/// When a stackable-hooks library is injected into a parent process, the raw
/// preload environment variable is often still present in the process
/// environment. If a child inherits that variable unchanged, the library is
/// effectively auto-propagated even though this library did not opt in. Strip
/// only registered stackable-hooks library paths; unrelated manual preload
/// entries are preserved.
unsafe fn disabled_injection_replacement(
    source_envp: *mut *mut libc::c_char,
    inject_var_index: isize,
) -> Option<Option<CString>> {
    let registered = get_registered_libraries();
    if registered.is_empty() {
        return None;
    }

    let entry = CStr::from_ptr(*source_envp.offset(inject_var_index)).to_bytes();
    let prefix = format!("{INJECT_VAR_NAME}=");
    let prefix = prefix.as_bytes();
    let value = entry.strip_prefix(prefix)?;

    let separator = if cfg!(unix) { b':' } else { b';' };
    let mut removed_registered_library = false;
    let mut kept = Vec::new();
    for part in value.split(|byte| *byte == separator) {
        let part_realpath = realpath_bytes(part);
        let is_registered = registered.iter().any(|path| {
            path.as_slice() == part
                || part_realpath
                    .as_ref()
                    .map(|realpath| realpath.as_slice() == path.as_slice())
                    .unwrap_or(false)
        });
        if is_registered {
            removed_registered_library = true;
        } else if !part.is_empty() {
            kept.push(part);
        }
    }

    if !removed_registered_library {
        return None;
    }
    if kept.is_empty() {
        return Some(None);
    }

    let mut replacement = Vec::new();
    replacement.extend_from_slice(prefix);
    for (index, part) in kept.iter().enumerate() {
        if index > 0 {
            replacement.push(separator);
        }
        replacement.extend_from_slice(part);
    }
    CString::new(replacement).ok().map(Some)
}

/// Modify an environment array to include the library injection variable.
///
/// # Safety
///
/// The caller must ensure that:
/// - `envp` is either NULL or points to a NULL-terminated array of valid C strings
/// - The returned pointer must be freed using `free_modified_envp` when no longer needed
/// - The original `envp` array remains valid during this call
///
/// # Returns
///
/// Returns a new NULL-terminated array in which the injection variable names
/// every library that wants propagation, after the entries the caller's
/// environment already had, which are kept in their order
/// (`merge_injection_value`); the variable is added when the environment has
/// none. If no libraries want propagation, returns NULL and leaves the caller's
/// environment unchanged. When no library opted into propagation, inherited
/// preload entries for registered stackable-hooks libraries are stripped so
/// disabled auto-propagation cannot leak through the raw process environment.
/// Unrelated explicit preload entries are preserved.
/// Returns NULL only if memory allocation fails.
pub unsafe fn modify_envp_with_injection(envp: *const *mut libc::c_char) -> *mut *mut libc::c_char {
    // Get the libraries to propagate
    let libs_to_inject = get_libraries_to_propagate();

    // Determine the source environment
    let source_envp = if envp.is_null() {
        environ
    } else {
        envp as *mut *mut libc::c_char
    };

    // Count existing environment variables and check if injection var already exists
    let mut count = 0;
    let mut has_inject_var = false;
    let mut inject_var_index = 0;

    if !source_envp.is_null() {
        while !(*source_envp.offset(count)).is_null() {
            let entry = CStr::from_ptr(*source_envp.offset(count)).to_bytes();
            if entry.starts_with(INJECT_VAR_NAME.as_bytes())
                && entry.get(INJECT_VAR_NAME.len()) == Some(&b'=')
            {
                has_inject_var = true;
                inject_var_index = count;
            }
            count += 1;
        }
    }

    if libs_to_inject.is_empty() {
        return strip_from(source_envp, count, has_inject_var, inject_var_index);
    }

    // Keep what the caller put in the injection variable and add the
    // libraries it lacks (`merge_injection_value`); a child whose
    // environment has no injection variable gets one naming them.
    let prefix = format!("{INJECT_VAR_NAME}=");
    let existing = if has_inject_var {
        CStr::from_ptr(*source_envp.offset(inject_var_index))
            .to_bytes()
            .strip_prefix(prefix.as_bytes())
    } else {
        None
    };
    let mut inject_entry = prefix.into_bytes();
    inject_entry.extend(merge_injection_value(
        existing,
        &libs_to_inject,
        names_library,
    ));
    let inject_cstring = match CString::new(inject_entry) {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };

    // Allocate new environment array
    let new_size = if has_inject_var {
        (count + 1) as usize // Replace existing entry
    } else {
        (count + 2) as usize // Add new entry + NULL terminator
    };

    let new_envp = libc::malloc(new_size * core::mem::size_of::<*mut libc::c_char>())
        as *mut *mut libc::c_char;
    if new_envp.is_null() {
        return std::ptr::null_mut();
    }

    // Copy existing entries, replacing or adding the injection variable
    let mut dest_idx = 0;
    let mut src_idx = 0;

    while src_idx < count {
        if has_inject_var && src_idx == inject_var_index {
            // Replace the existing injection variable
            *new_envp.offset(dest_idx) = libc::strdup(inject_cstring.as_ptr());
        } else {
            // Copy the existing entry
            *new_envp.offset(dest_idx) = libc::strdup(*source_envp.offset(src_idx));
        }
        dest_idx += 1;
        src_idx += 1;
    }

    // If we didn't replace an existing entry, add a new one
    if !has_inject_var {
        *new_envp.offset(dest_idx) = libc::strdup(inject_cstring.as_ptr());
        dest_idx += 1;
    }

    // NULL terminator
    *new_envp.offset(dest_idx) = std::ptr::null_mut();

    new_envp
}

/// An environment array without this process's registered stackable-hooks
/// libraries in the injection variable — for a child that must not receive
/// them (see `image_compat`): unrelated entries are kept, and the variable is
/// dropped when nothing else is in it.
///
/// Returns NULL when there is nothing to strip (the caller then passes its
/// environment unchanged), or when allocation fails.
///
/// # Safety
///
/// As [`modify_envp_with_injection`]; free the result with
/// [`free_modified_envp`].
pub unsafe fn strip_registered_injection(envp: *const *mut libc::c_char) -> *mut *mut libc::c_char {
    let source_envp = if envp.is_null() {
        environ
    } else {
        envp as *mut *mut libc::c_char
    };
    let mut count = 0;
    let mut has_inject_var = false;
    let mut inject_var_index = 0;
    if !source_envp.is_null() {
        while !(*source_envp.offset(count)).is_null() {
            let entry = CStr::from_ptr(*source_envp.offset(count)).to_bytes();
            if entry.starts_with(INJECT_VAR_NAME.as_bytes())
                && entry.get(INJECT_VAR_NAME.len()) == Some(&b'=')
            {
                has_inject_var = true;
                inject_var_index = count;
            }
            count += 1;
        }
    }
    strip_from(source_envp, count, has_inject_var, inject_var_index)
}

/// The environment `source_envp` (of `count` entries) with the registered
/// libraries removed from the injection variable at `inject_var_index`.
unsafe fn strip_from(
    source_envp: *mut *mut libc::c_char,
    count: isize,
    has_inject_var: bool,
    inject_var_index: isize,
) -> *mut *mut libc::c_char {
    if !has_inject_var {
        return std::ptr::null_mut();
    }
    let replacement = match disabled_injection_replacement(source_envp, inject_var_index) {
        Some(replacement) => replacement,
        None => return std::ptr::null_mut(),
    };

    let new_size = if replacement.is_some() {
        (count + 1) as usize
    } else {
        count as usize
    };
    let new_envp = libc::malloc(new_size * core::mem::size_of::<*mut libc::c_char>())
        as *mut *mut libc::c_char;
    if new_envp.is_null() {
        return std::ptr::null_mut();
    }

    let mut dest_idx = 0;
    let mut src_idx = 0;
    while src_idx < count {
        if src_idx == inject_var_index {
            if let Some(entry) = replacement.as_ref() {
                *new_envp.offset(dest_idx) = libc::strdup(entry.as_ptr());
                dest_idx += 1;
            }
        } else {
            *new_envp.offset(dest_idx) = libc::strdup(*source_envp.offset(src_idx));
            dest_idx += 1;
        }
        src_idx += 1;
    }
    *new_envp.offset(dest_idx) = std::ptr::null_mut();

    new_envp
}

/// Free an environment array created by `modify_envp_with_injection`.
///
/// # Safety
///
/// The caller must ensure that `envp` was created by `modify_envp_with_injection`
/// and has not been freed already.
pub unsafe fn free_modified_envp(envp: *mut *mut libc::c_char) {
    if envp.is_null() {
        return;
    }

    // Free each string in the array
    let mut i = 0;
    while !(*envp.offset(i)).is_null() {
        libc::free(*envp.offset(i) as *mut libc::c_void);
        i += 1;
    }

    // Free the array itself
    libc::free(envp as *mut libc::c_void);
}

/// Initialize the auto-propagation module.
/// This is called automatically via a ctor function.
#[ctor::ctor]
fn init_auto_propagation() {
    unsafe {
        register_propagation_node();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that enable/disable auto-propagation functions can be called
    /// without crashing or deadlocking.
    #[test]
    fn test_enable_disable() {
        disable_auto_propagation();
        enable_auto_propagation();
        disable_auto_propagation();
        // Can't easily test the atomic bool from outside, but at least it doesn't crash
    }

    fn merged(existing: Option<&str>, libs: &[&str]) -> String {
        let libs: Vec<Vec<u8>> = libs.iter().map(|lib| lib.as_bytes().to_vec()).collect();
        let value = merge_injection_value(existing.map(str::as_bytes), &libs, |entry, lib| {
            entry == b"/alias/shim.so" && lib == b"/lib/shim.so"
        });
        String::from_utf8(value).unwrap()
    }

    /// A child keeps every library its parent preloaded, in its order, and
    /// the propagated library is added after them
    /// (specs/Command-Execution-Tracing.md § "Runtime Modes").
    #[test]
    fn propagation_appends_to_the_callers_preloads() {
        assert_eq!(
            merged(Some("/lib/x.so"), &["/lib/shim.so"]),
            "/lib/x.so:/lib/shim.so"
        );
        assert_eq!(
            merged(Some("/lib/x.so:/lib/y.so"), &["/lib/shim.so"]),
            "/lib/x.so:/lib/y.so:/lib/shim.so"
        );
        assert_eq!(
            merged(Some("/lib/x.so"), &["/lib/shim.so", "/lib/other.so"]),
            "/lib/x.so:/lib/shim.so:/lib/other.so"
        );
        assert_eq!(
            merged(Some("/lib/x.so:"), &["/lib/shim.so"]),
            "/lib/x.so:/lib/shim.so"
        );
    }

    /// A library the caller already preloads keeps its place and is not
    /// named twice, whichever path the caller named it by.
    #[test]
    fn propagation_keeps_a_library_already_named_where_it_is() {
        for value in [
            "/lib/shim.so",
            "/lib/shim.so:/lib/x.so",
            "/lib/x.so:/lib/shim.so:/lib/y.so",
            "/lib/x.so:/alias/shim.so",
        ] {
            assert_eq!(merged(Some(value), &["/lib/shim.so"]), value);
        }
    }

    /// glibc's loader also splits `LD_PRELOAD` on spaces.
    #[cfg(target_env = "gnu")]
    #[test]
    fn propagation_reads_space_separated_preloads() {
        assert_eq!(
            merged(Some("/lib/x.so /lib/shim.so"), &["/lib/shim.so"]),
            "/lib/x.so /lib/shim.so"
        );
        assert_eq!(
            merged(Some("/lib/x.so "), &["/lib/shim.so"]),
            "/lib/x.so /lib/shim.so"
        );
    }

    /// A child whose environment has no (or an empty) injection variable
    /// gets one naming the propagated libraries.
    #[test]
    fn propagation_adds_the_variable_when_the_caller_has_none() {
        assert_eq!(merged(None, &["/lib/shim.so"]), "/lib/shim.so");
        assert_eq!(merged(Some(""), &["/lib/shim.so"]), "/lib/shim.so");
        assert_eq!(
            merged(None, &["/lib/shim.so", "/lib/other.so"]),
            "/lib/shim.so:/lib/other.so"
        );
    }

    #[test]
    fn disabled_auto_propagation_preserves_explicit_injection_env() {
        disable_auto_propagation();

        let inject_entry = CString::new(format!("{INJECT_VAR_NAME}=/tmp/manual-shim")).unwrap();
        let other_entry =
            CString::new("AH_CMDTRACE_CONNECT_REDIRECTS=127.0.0.1:9=127.0.0.1:10").unwrap();
        let envp = [
            inject_entry.as_ptr() as *mut libc::c_char,
            other_entry.as_ptr() as *mut libc::c_char,
            std::ptr::null_mut(),
        ];

        let modified = unsafe { modify_envp_with_injection(envp.as_ptr()) };

        assert!(
            modified.is_null(),
            "disabled auto-propagation must not allocate an envp that strips {INJECT_VAR_NAME}"
        );
    }

    #[test]
    fn disabled_auto_propagation_strips_registered_injection_env() {
        disable_auto_propagation();

        unsafe {
            let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
            let original_path = (*node_ptr).library_path;
            let registered_path = CString::new("/tmp/registered-stackable-shim").unwrap();
            (*node_ptr).library_path = registered_path.as_ptr();

            let inject_entry = CString::new(format!(
                "{INJECT_VAR_NAME}=/tmp/manual-shim:/tmp/registered-stackable-shim"
            ))
            .unwrap();
            let other_entry =
                CString::new("AH_CMDTRACE_CONNECT_REDIRECTS=127.0.0.1:9=127.0.0.1:10").unwrap();
            let envp = [
                inject_entry.as_ptr() as *mut libc::c_char,
                other_entry.as_ptr() as *mut libc::c_char,
                std::ptr::null_mut(),
            ];

            let modified = modify_envp_with_injection(envp.as_ptr());
            (*node_ptr).library_path = original_path;

            assert!(
                !modified.is_null(),
                "disabled auto-propagation should sanitize inherited registered libraries"
            );
            let first = CStr::from_ptr(*modified).to_string_lossy().into_owned();
            assert_eq!(first, format!("{INJECT_VAR_NAME}=/tmp/manual-shim"));
            free_modified_envp(modified);
        }
    }
}
