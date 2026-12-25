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
use std::ffi::CStr;
#[cfg(any(
    test,
    all(
        any(target_os = "macos", target_os = "ios"),
        not(ah_shim_own_strip_macos)
    )
))]
use std::ffi::CString;

// External reference to the global environment pointer (macOS reads a NULL
// `envp` as it; see `source_entries`)
// https://pubs.opengroup.org/onlinepubs/9699919799/functions/environ.html
#[cfg(any(target_os = "macos", target_os = "ios"))]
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
    let ptr = libc::dlsym(
        libc::RTLD_DEFAULT,
        c"__STACKABLE_PROPAGATION_REGISTRY".as_ptr(),
    );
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
    // An inactive copy of a library (macOS: one of several copies, not the
    // one whose hooks run) propagates nothing: the active copy does, and the
    // copies would otherwise each add their own file to every child.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if !crate::dyld_insert_libraries::this_copy_is_active() {
        return;
    }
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

/// Whether two injection entries name the same file: the same device and
/// inode, read with `stat(2)` through stack buffers, so nothing is allocated
/// (the rebuild runs in `vfork` children). A path that cannot be read names
/// nothing.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
fn same_file(entry: &[u8], library: &[u8]) -> bool {
    fn identity(path: &[u8]) -> Option<(libc::dev_t, libc::ino_t)> {
        let mut buffer = [0u8; libc::PATH_MAX as usize];
        if path.is_empty() || path.len() >= buffer.len() || path.contains(&0) {
            return None;
        }
        buffer[..path.len()].copy_from_slice(path);
        let mut status = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: a NUL-terminated path in `buffer`, and room for the result.
        if unsafe { libc::stat(buffer.as_ptr().cast(), status.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: stat succeeded and filled it.
        let status = unsafe { status.assume_init() };
        Some((status.st_dev, status.st_ino))
    }
    matches!((identity(entry), identity(library)), (Some(a), Some(b)) if a == b)
}

/// Get every stackable-hooks library registered in this process, regardless of
/// whether it opted into propagation.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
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

#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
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

#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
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
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
unsafe fn disabled_injection_replacement(entry: &[u8]) -> Option<Option<CString>> {
    let registered = get_registered_libraries();
    if registered.is_empty() {
        return None;
    }

    let prefix = format!("{INJECT_VAR_NAME}=");
    let prefix = prefix.as_bytes();
    let value = entry.strip_prefix(prefix)?;

    let separator = if cfg!(unix) { b':' } else { b';' };
    let mut removed_registered_library = false;
    let mut kept = Vec::new();
    // glibc's and musl's loaders also split the variable on spaces.
    let splits_on_space = cfg!(target_os = "linux");
    for part in value.split(|byte| *byte == separator || (splits_on_space && *byte == b' ')) {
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

/// The capacity of the stack buffer the propagated library list is built in.
/// A list longer than this is truncated at a library boundary, so a library
/// is never half-named; in practice it holds a few paths.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
const LIBRARY_LIST_CAPACITY: usize = 8192;

/// Write the libraries that opted into propagation into `buffer`, separated
/// as the injection variable separates them, without allocating (this runs in
/// exec hooks, including in a `vfork` child). Returns the length written, or
/// `None` when no library wants propagation.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
fn libraries_to_propagate(buffer: &mut [u8]) -> Option<usize> {
    let separator = if cfg!(unix) { b':' } else { b';' };
    let mut used = 0;
    unsafe {
        // No lock: see `PropagationRegistry`.
        let mut current = registry_head(get_propagation_registry()).load(Ordering::Acquire);
        let mut visited = 0;
        while !current.is_null() && visited < MAX_REGISTRY_NODES {
            visited += 1;
            if (*current).enabled.load(Ordering::Acquire) && !(*current).library_path.is_null() {
                let path = CStr::from_ptr((*current).library_path).to_bytes();
                // A library named twice (two copies registering one path)
                // is listed once.
                if buffer[..used].split(|byte| *byte == separator).any(|listed| listed == path) {
                    current = (*current).next;
                    continue;
                }
                let needed = path.len() + usize::from(used > 0);
                if used + needed <= buffer.len() {
                    if used > 0 {
                        buffer[used] = separator;
                        used += 1;
                    }
                    buffer[used..used + path.len()].copy_from_slice(path);
                    used += path.len();
                }
            }
            current = (*current).next;
        }
    }
    (used > 0).then_some(used)
}

/// Fast-path stack buffer size for `stat(2)` in [`same_file`]. Paths longer
/// than this use a temporary anonymous `mmap` page so hook frames stay well
/// below a small thread stack budget while making zero heap allocations.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
const SAME_FILE_STACK_BUF: usize = 256;

/// Whether two injection entries name the same file: the same device and
/// inode, read with `stat(2)` without heap allocations (the rebuild runs in
/// `vfork` children) and with a tiny stack frame. A path that cannot be read
/// names nothing.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
fn same_file(entry: &[u8], library: &[u8]) -> bool {
    if entry == library {
        return !entry.is_empty();
    }

    #[inline(never)]
    fn stat_path(cpath: *const libc::c_char) -> Option<(libc::dev_t, libc::ino_t)> {
        let mut status = MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `cpath` is NUL-terminated and `status` has room for the result.
        if unsafe { libc::stat(cpath, status.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: `stat` succeeded and filled `status`.
        let status = unsafe { status.assume_init() };
        Some((status.st_dev, status.st_ino))
    }

    #[inline(never)]
    fn identity(path: &[u8]) -> Option<(libc::dev_t, libc::ino_t)> {
        if path.is_empty() || path.len() >= libc::PATH_MAX as usize || path.contains(&0) {
            return None;
        }
        if path.len() < SAME_FILE_STACK_BUF {
            let mut buffer = [0u8; SAME_FILE_STACK_BUF];
            buffer[..path.len()].copy_from_slice(path);
            return stat_path(buffer.as_ptr().cast());
        }
        // Long-path fallback: one anonymous page via mmap/munmap (zero heap
        // allocation, zero large stack frame).
        let map_len = (path.len() + 1).max(4096);
        let page = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                map_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if page == libc::MAP_FAILED {
            return None;
        }
        let ptr = page.cast::<u8>();
        unsafe {
            core::ptr::copy_nonoverlapping(path.as_ptr(), ptr, path.len());
            *ptr.add(path.len()) = 0;
        }
        let result = stat_path(ptr.cast());
        unsafe {
            libc::munmap(page, map_len);
        }
        result
    }
    matches!((identity(entry), identity(library)), (Some(a), Some(b)) if a == b)
}

/// This library's own path from its private propagation node (captured at load
/// by `register_propagation_node` via `dladdr`, with a `dladdr` fallback if
/// called before registration). Never walks the shared registry and allocates
/// nothing.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
pub fn own_library_path_bytes() -> Option<&'static [u8]> {
    unsafe {
        let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
        if !(*node_ptr).library_path.is_null() {
            let bytes = CStr::from_ptr((*node_ptr).library_path).to_bytes();
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
        let mut dl_info: MaybeUninit<libc::Dl_info> = MaybeUninit::uninit();
        if libc::dladdr(node_ptr as *const c_void, dl_info.as_mut_ptr()) != 0 {
            let dl_info = dl_info.assume_init();
            if !dl_info.dli_fname.is_null() {
                let bytes = CStr::from_ptr(dl_info.dli_fname).to_bytes();
                if !bytes.is_empty() {
                    return Some(bytes);
                }
            }
        }
        None
    }
}

/// Whether `entry` matches this library's own path or any loaded copy of the
/// same library on macOS (matching `LC_ID_DYLIB`). Never matches another
/// library. Allocates nothing and uses no large stack buffers.
#[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
fn entry_matches_own_library(entry: &[u8], own_path: &[u8]) -> bool {
    if entry == own_path || same_file(entry, own_path) {
        return true;
    }
    let mut matched = false;
    unsafe {
        crate::dyld_insert_libraries::visit_own_copy_paths(&mut |copy| {
            if !matched && (entry == copy || same_file(entry, copy)) {
                matched = true;
            }
        });
    }
    matched
}

/// Visit enabled libraries in the shared propagation registry without
/// allocating heap memory or large stack buffers (safe in `vfork` children
/// and small-stack threads).
///
/// - `exclude_own`: skip this library's own node and any node matching its
///   own library (keep propagating other enabled libraries when this
///   library omits itself).
/// - `own_only`: visit ONLY this library's own node if enabled (used when a
///   sibling library may intentionally omit itself for the child).
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
fn visit_enabled_libraries(exclude_own: bool, own_only: bool, emit: &mut dyn FnMut(&[u8])) {
    let own_node = core::ptr::addr_of!(__STACKABLE_PROPAGATION_NODE);
    if own_only {
        let enabled = unsafe { (*own_node).enabled.load(Ordering::Acquire) };
        if enabled {
            if let Some(path) = own_library_path_bytes() {
                emit(path);
            }
        }
        return;
    }
    let own_path = if exclude_own {
        own_library_path_bytes()
    } else {
        None
    };
    unsafe {
        // No lock: see `PropagationRegistry`.
        let mut current = registry_head(get_propagation_registry()).load(Ordering::Acquire);
        let mut visited = 0;
        while !current.is_null() && visited < MAX_REGISTRY_NODES {
            visited += 1;
            if exclude_own && current.cast_const() == own_node {
                current = (*current).next;
                continue;
            }
            if (*current).enabled.load(Ordering::Acquire) && !(*current).library_path.is_null() {
                let path = CStr::from_ptr((*current).library_path).to_bytes();
                #[cfg(not(any(target_os = "macos", target_os = "ios")))]
                let excluded =
                    exclude_own && own_path.is_some_and(|own| path == own || same_file(path, own));
                #[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
                let excluded =
                    exclude_own && own_path.is_some_and(|own| entry_matches_own_library(path, own));
                if !path.is_empty() && !excluded {
                    emit(path);
                }
            }
            current = (*current).next;
        }
    }
}

/// Whether [`visit_enabled_libraries`] yields at least one library.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
fn has_any_enabled_library(exclude_own: bool, own_only: bool) -> bool {
    let mut found = false;
    visit_enabled_libraries(exclude_own, own_only, &mut |lib| {
        if !lib.is_empty() {
            found = true;
        }
    });
    found
}

/// Must a child's environment be rebuilt for its exec to go ahead?
///
/// True in an armed process (`crate::latched_env::armed`) that propagates a
/// library: there a NULL from [`modify_envp_with_injection`] is a failure — the
/// block could not be mapped, or the environment changed under the rebuild —
/// and passing the caller's environment instead could start a child without
/// the hooks or the session's configuration. The exec hooks then refuse with
/// `ENOMEM` (`specs/Command-Execution-Tracing.md` § 8). Allocates nothing.
pub fn rebuild_required() -> bool {
    if !crate::latched_env::armed() {
        return false;
    }
    // No lock: see `PropagationRegistry`.
    let mut current = unsafe { registry_head(get_propagation_registry()) }.load(Ordering::Acquire);
    let mut visited = 0;
    while !current.is_null() && visited < MAX_REGISTRY_NODES {
        visited += 1;
        // SAFETY: a published node stays valid for the life of the process.
        unsafe {
            if (*current).enabled.load(Ordering::Acquire) {
                return true;
            }
            current = (*current).next;
        }
    }
    false
}

/// The caller's environment entries. A NULL `envp` is an empty environment on
/// Linux (execve(2), <https://man7.org/linux/man-pages/man2/execve.2.html>);
/// on macOS the hooks have always read it as the process environment, and
/// that is kept.
unsafe fn source_entries<'a>(envp: *const *mut libc::c_char) -> &'a [*const libc::c_char] {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    let envp = if envp.is_null() {
        environ as *const *mut libc::c_char
    } else {
        envp
    };
    crate::latched_env::entries(envp)
}

/// The variable that marks a child as leaving the session: a hooked exec or
/// spawn whose environment carries it (with any value) starts the child
/// without this library's own preload entry, while preserving every other
/// library (including co-loaded isolation shims) and continuing to propagate
/// other enabled libraries. A process that carries the marker
/// itself propagates nothing for its own library (the ah shim reads the same
/// variable at load), so the whole subtree below the marked child stays
/// outside command tracing.
///
/// It is ignored unless the process opted in ([`honour_leave_marker`]) and in
/// an *armed* process ([`crate::latched_env::armed`]): there the hooks are an
/// enforcement and all enabled libraries stay propagated. Hooks, tests and
/// fixtures that must not run under command tracing use it in sessions that
/// only trace.
///
/// The name is the ah shim's `ENV_DISABLE_AUTO_PROPAGATION`; a test in the
/// shim crate keeps the two equal.
pub const LEAVE_MARKER: &str = "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION";

/// Whether this process honours [`LEAVE_MARKER`]. Off until the library that
/// owns the hooks turns it on, once it knows no enforcement is configured: a
/// process nobody has vouched for keeps propagating, which is the safe side.
/// (The armed check alone is not enough: not every platform declares the
/// pinned group that makes a process armed.)
static HONOUR_LEAVE_MARKER: AtomicBool = AtomicBool::new(false);

/// Honour [`LEAVE_MARKER`] in this process's children. Call it from the
/// library's constructor only when no exec veto (or other enforcement that
/// the children must meet) is configured.
pub fn honour_leave_marker() {
    HONOUR_LEAVE_MARKER.store(true, Ordering::Release);
}

/// Whether this library opted into [`honour_leave_marker`] and is not armed.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
pub fn leave_marker_honoured() -> bool {
    HONOUR_LEAVE_MARKER.load(Ordering::Acquire) && !crate::latched_env::armed()
}

/// Environment variable that arms the exec-time veto in a child process.
#[cfg(target_os = "linux")]
const EXEC_VETO_ENV: &[u8] = b"AH_SAFETY_EXEC_VETO";

#[cfg(target_os = "linux")]
fn trim_ascii_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Whether `envp` arms `AH_SAFETY_EXEC_VETO` (matching
/// `ah_command_trace_proto::exec_veto::veto_enabled_by`). Allocates nothing.
///
/// # Safety
///
/// `envp` must be NULL or a NULL-terminated array of valid C strings.
#[cfg(target_os = "linux")]
pub unsafe fn child_env_arms_exec_veto(envp: *const *mut libc::c_char) -> bool {
    let source = source_entries(envp);
    source.iter().any(|&raw| {
        let entry = CStr::from_ptr(raw).to_bytes();
        let Some(rest) = entry.strip_prefix(EXEC_VETO_ENV) else {
            return false;
        };
        let Some(val) = rest.strip_prefix(b"=") else {
            return false;
        };
        let trimmed = trim_ascii_bytes(val);
        !(trimmed.is_empty() || trimmed == b"0" || trimmed.eq_ignore_ascii_case(b"false"))
    })
}

/// Whether an executable basename names a recognised Linux ptrace or
/// binary-instrumentation debugger (`specs/Command-Execution-Tracing.md` § 10a).
/// Allocates nothing.
#[cfg(target_os = "linux")]
pub fn is_ptrace_debugger_basename(name: &[u8]) -> bool {
    matches!(
        name,
        b"rr"
            | b".rr-wrapped"
            | b"strace"
            | b"gdb"
            | b".gdb-wrapped"
            | b"lldb"
            | b".lldb-wrapped"
            | b"valgrind"
    ) || name.starts_with(b"memcheck-")
        || name.starts_with(b"callgrind-")
        || name.starts_with(b"helgrind-")
        || name.starts_with(b"drd-")
        || name.starts_with(b"massif-")
        || name.starts_with(b"cachegrind-")
}

/// Whether a C path argument passed to an exec/spawn call names a recognised
/// ptrace/instrumentation debugger by basename. Allocates nothing.
///
/// # Safety
///
/// `target` must be NULL or a valid NUL-terminated C string.
#[cfg(target_os = "linux")]
pub unsafe fn target_is_ptrace_debugger(target: *const libc::c_char) -> bool {
    if target.is_null() {
        return false;
    }
    let bytes = CStr::from_ptr(target).to_bytes();
    let basename = match bytes.iter().rposition(|&b| b == b'/') {
        Some(idx) => &bytes[idx + 1..],
        None => bytes,
    };
    is_ptrace_debugger_basename(basename)
}

/// Whether `source` carries [`LEAVE_MARKER`]. Allocates nothing.
fn marks_child_as_leaving(source: &[*const libc::c_char]) -> bool {
    source.iter().any(|&raw| {
        // SAFETY: entries come from a NULL-terminated array of C strings.
        let entry = unsafe { CStr::from_ptr(raw) }.to_bytes();
        entry.starts_with(LEAVE_MARKER.as_bytes()) && entry.get(LEAVE_MARKER.len()) == Some(&b'=')
    })
}

/// Build the child environment for a hooked exec or spawn.
///
/// The child receives the caller's environment rebuilt from this library's
/// latched configuration (`crate::latched_env`): pinned variables at their
/// values from load, emptied overridable ones restored, `LD_AUDIT` dropped in
/// an armed process, and the injection variable carrying every propagated
/// library merged with whatever else the caller listed there. This is what
/// keeps `env -i`, `env -u LD_PRELOAD`, an empty `envp` or a redirected veto
/// endpoint from producing a child that has lost the hooks or their
/// configuration (`specs/Command-Execution-Tracing.md` § 8).
///
/// When no library opted into propagation, inherited preload entries for
/// registered stackable-hooks libraries are stripped instead, so disabled
/// propagation cannot leak through the raw process environment; unrelated
/// entries are kept, and NULL is returned when there is nothing to strip.
///
/// The result lives in a mapped block, never on the heap: this runs in exec
/// hooks, including in the child of a `vfork`.
///
/// # Safety
///
/// `envp` must be NULL or a NULL-terminated array of valid C strings that
/// stays valid during the call. Release the result with
/// [`free_modified_envp`]. Returns NULL also when the block cannot be built;
/// the caller then refuses the exec when [`rebuild_required`], and passes its
/// environment unchanged otherwise.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
pub unsafe fn modify_envp_with_injection(envp: *const *mut libc::c_char) -> *mut *mut libc::c_char {
    let source = source_entries(envp);
    // A child that says it leaves the session gets none of the libraries,
    // and loses the ones its caller inherited. Armed processes ignore the
    // marker: their children must meet the hooks (see [`LEAVE_MARKER`]).
    if HONOUR_LEAVE_MARKER.load(Ordering::Acquire)
        && !crate::latched_env::armed()
        && marks_child_as_leaving(source)
    {
        return strip_from(source);
    }
    let mut buffer = [0u8; LIBRARY_LIST_CAPACITY];
    match libraries_to_propagate(&mut buffer) {
        Some(len) => crate::latched_env::EnvBuilder {
            source,
            inject_var: INJECT_VAR_NAME.as_bytes(),
            separator: if cfg!(unix) { b':' } else { b';' },
            libraries: Some(&buffer[..len]),
            inject_replacement: None,
            same_library: same_file,
        }
        .build(),
        None => strip_from(source),
    }
}

/// An environment array without this process's registered stackable-hooks
/// libraries in the injection variable — for a child that must not receive
/// them (see `image_compat`): unrelated entries are kept, and the variable is
/// dropped when nothing else is in it.
///
/// Returns NULL when there is nothing to strip (the caller then passes its
/// environment unchanged), or when the mapping fails.
///
/// # Safety
///
/// As [`modify_envp_with_injection`]; free the result with
/// [`free_modified_envp`].
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
pub unsafe fn strip_registered_injection(envp: *const *mut libc::c_char) -> *mut *mut libc::c_char {
    strip_from(source_entries(envp))
}

/// `source` with the registered libraries removed from its injection
/// variable, or NULL when it names none of them. This is the path of a
/// process that propagates nothing, and it may allocate while deciding.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
unsafe fn strip_from(source: &[*const libc::c_char]) -> *mut *mut libc::c_char {
    let Some(entry) = source.iter().map(|&raw| CStr::from_ptr(raw).to_bytes()).find(|entry| {
        entry.starts_with(INJECT_VAR_NAME.as_bytes())
            && entry.get(INJECT_VAR_NAME.len()) == Some(&b'=')
    }) else {
        return std::ptr::null_mut();
    };
    let Some(replacement) = disabled_injection_replacement(entry) else {
        return std::ptr::null_mut();
    };
    crate::latched_env::EnvBuilder {
        source,
        inject_var: INJECT_VAR_NAME.as_bytes(),
        separator: if cfg!(unix) { b':' } else { b';' },
        libraries: None,
        inject_replacement: Some(replacement.as_ref().map(|entry| entry.as_bytes())),
        same_library: same_file,
    }
    .build()
}

/// Build the child environment for a hooked exec or spawn.
///
/// The child receives the caller's environment rebuilt from this library's
/// latched configuration (`crate::latched_env`): pinned variables at their
/// values from load, emptied overridable ones restored, `LD_AUDIT` dropped in
/// an armed process, and the injection variable carrying every propagated
/// library merged with whatever else the caller listed there. This is what
/// keeps `env -i`, `env -u LD_PRELOAD`, an empty `envp` or a redirected veto
/// endpoint from producing a child that has lost the hooks or their
/// configuration (`specs/Command-Execution-Tracing.md` § 8).
///
/// When this library omits itself (because it honours
/// [`LEAVE_MARKER`] while unarmed, or because its own auto-propagation is
/// disabled), ONLY this library's own path is stripped from the injection
/// variable; every other library (including co-loaded isolation shims) is
/// preserved and any other enabled libraries continue to propagate.
///
/// The result lives in a mapped block, never on the heap: this runs in exec
/// hooks, including in the child of a `vfork`.
///
/// # Safety
///
/// `envp` must be NULL or a NULL-terminated array of valid C strings that
/// stays valid during the call. Release the result with
/// [`free_modified_envp`]. Returns NULL also when the block cannot be built;
/// the caller then refuses the exec when [`rebuild_required`], and passes its
/// environment unchanged otherwise.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
pub unsafe fn modify_envp_with_injection(envp: *const *mut libc::c_char) -> *mut *mut libc::c_char {
    let source = source_entries(envp);
    let child_leaving = marks_child_as_leaving(source);
    let armed = crate::latched_env::armed();
    if leave_marker_honoured() && child_leaving {
        return strip_own_from(source, true);
    }
    let own_enabled = (*core::ptr::addr_of!(__STACKABLE_PROPAGATION_NODE))
        .enabled
        .load(Ordering::Acquire);
    if !own_enabled {
        return strip_own_from(source, armed || !child_leaving);
    }
    // When this process is unarmed and another library in it may honour
    // LEAVE_MARKER for this child, propagate only this library's own node so
    // sibling libraries that intentionally omitted themselves are not
    // re-added. When armed, enforcement applies to the whole process and all
    // enabled registered libraries remain propagated.
    let own_only = child_leaving && !armed;
    if has_any_enabled_library(false, own_only) {
        let visit = |emit: &mut dyn FnMut(&[u8])| {
            visit_enabled_libraries(false, own_only, emit);
        };
        crate::latched_env::EnvBuilder {
            source,
            inject_var: INJECT_VAR_NAME.as_bytes(),
            separator: if cfg!(unix) { b':' } else { b';' },
            injection: crate::latched_env::InjectionPlan::Merge { visit: &visit },
            same_library: same_file,
        }
        .build()
    } else {
        strip_own_from(source, false)
    }
}

/// An environment array without THIS library's own path (and any loaded
/// copies of the same library) in the injection variable, without re-adding
/// sibling registered libraries (used when withholding from an incompatible
/// image so each loaded library omits itself independently without touching
/// other components).
///
/// Returns NULL when there is nothing to strip or when the mapping fails.
///
/// # Safety
///
/// As [`modify_envp_with_injection`]; free the result with
/// [`free_modified_envp`].
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
pub unsafe fn strip_registered_injection(envp: *const *mut libc::c_char) -> *mut *mut libc::c_char {
    strip_own_from(source_entries(envp), false)
}

/// An environment array without THIS library's own path in the injection
/// variable while preserving every other library (including isolation shims)
/// and continuing to propagate other enabled libraries (§ 10a).
///
/// # Safety
///
/// As [`modify_envp_with_injection`]; free the result with
/// [`free_modified_envp`].
#[cfg(target_os = "linux")]
pub(crate) unsafe fn strip_own_and_propagate_others(
    envp: *const *mut libc::c_char,
) -> *mut *mut libc::c_char {
    strip_own_from(source_entries(envp), true)
}

/// Like [`modify_envp_with_injection`], propagating only this library's own
/// node (never re-adding sibling libraries that may have intentionally omitted
/// themselves for a debugger target; § 10a).
///
/// # Safety
///
/// As [`modify_envp_with_injection`]; free the result with
/// [`free_modified_envp`].
#[cfg(target_os = "linux")]
pub(crate) unsafe fn modify_envp_with_own_only(
    envp: *const *mut libc::c_char,
) -> *mut *mut libc::c_char {
    let source = source_entries(envp);
    let own_enabled = (*core::ptr::addr_of!(__STACKABLE_PROPAGATION_NODE))
        .enabled
        .load(Ordering::Acquire);
    if !own_enabled {
        return strip_own_from(source, false);
    }
    if has_any_enabled_library(false, true) {
        let visit = |emit: &mut dyn FnMut(&[u8])| {
            visit_enabled_libraries(false, true, emit);
        };
        crate::latched_env::EnvBuilder {
            source,
            inject_var: INJECT_VAR_NAME.as_bytes(),
            separator: if cfg!(unix) { b':' } else { b';' },
            injection: crate::latched_env::InjectionPlan::Merge { visit: &visit },
            same_library: same_file,
        }
        .build()
    } else {
        strip_own_from(source, false)
    }
}

/// `source` with ONLY this library's own path removed from its injection
/// variable, keeping all other preload entries intact without truncation and
/// (when `propagate_others` is true) merging any other enabled registered
/// libraries. Fails closed if this library's own path cannot be resolved.
/// Allocates nothing from the heap and uses no large stack buffers (safe in
/// `vfork` children and small-stack threads).
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub(crate) unsafe fn strip_own_from(
    source: &[*const libc::c_char],
    propagate_others: bool,
) -> *mut *mut libc::c_char {
    let separator = if cfg!(unix) { b':' } else { b';' };
    let own_path = own_library_path_bytes();

    let existing_value = source
        .iter()
        .map(|&raw| CStr::from_ptr(raw).to_bytes())
        .find(|entry| {
            entry.starts_with(INJECT_VAR_NAME.as_bytes())
                && entry.get(INJECT_VAR_NAME.len()) == Some(&b'=')
        })
        .map(|entry| &entry[INJECT_VAR_NAME.len() + 1..]);

    let removed_own = match (existing_value, own_path) {
        (Some(value), Some(own)) => value
            .split(|byte| crate::latched_env::is_injection_separator(*byte, separator))
            .filter(|part| !part.is_empty())
            .any(|part| part == own || same_file(part, own)),
        _ => false,
    };

    let mut added_other = false;
    if propagate_others {
        visit_enabled_libraries(true, false, &mut |lib| {
            if added_other || lib.is_empty() {
                return;
            }
            let already_present = existing_value.is_some_and(|value| {
                value
                    .split(|byte| crate::latched_env::is_injection_separator(*byte, separator))
                    .filter(|part| !part.is_empty())
                    .filter(|part| {
                        !own_path.is_some_and(|own| *part == own || same_file(part, own))
                    })
                    .any(|part| part == lib || same_file(part, lib))
            });
            if !already_present {
                added_other = true;
            }
        });
    }

    if !removed_own && !added_other && !crate::latched_env::armed() {
        return std::ptr::null_mut();
    }

    let visit_extra = |emit: &mut dyn FnMut(&[u8])| {
        if propagate_others {
            visit_enabled_libraries(true, false, emit);
        }
    };

    crate::latched_env::EnvBuilder {
        source,
        inject_var: INJECT_VAR_NAME.as_bytes(),
        separator,
        injection: crate::latched_env::InjectionPlan::StripOwnAndMerge {
            strip_own: own_path,
            visit_extra: &visit_extra,
        },
        same_library: same_file,
    }
    .build()
}

/// Core own-library stripping helper accepting an optional matcher selecting
/// entries belonging to this library (including any loaded copies of the same
/// library on macOS). Fails closed when `is_own` is `None`.
#[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
pub(crate) unsafe fn strip_matching_from(
    source: &[*const libc::c_char],
    is_own: Option<crate::latched_env::OwnLibraryMatcher<'_>>,
    propagate_others: bool,
) -> *mut *mut libc::c_char {
    let separator = if cfg!(unix) { b':' } else { b';' };

    let existing_value = source
        .iter()
        .map(|&raw| CStr::from_ptr(raw).to_bytes())
        .find(|entry| {
            entry.starts_with(INJECT_VAR_NAME.as_bytes())
                && entry.get(INJECT_VAR_NAME.len()) == Some(&b'=')
        })
        .map(|entry| &entry[INJECT_VAR_NAME.len() + 1..]);

    let removed_own = match (existing_value, is_own) {
        (Some(value), Some(matcher)) => value
            .split(|byte| crate::latched_env::is_injection_separator(*byte, separator))
            .filter(|part| !part.is_empty())
            .any(matcher),
        _ => false,
    };

    let mut added_other = false;
    if propagate_others {
        visit_enabled_libraries(true, false, &mut |lib| {
            if added_other || lib.is_empty() {
                return;
            }
            if is_own.is_some_and(|matcher| matcher(lib)) {
                return;
            }
            let already_present = existing_value.is_some_and(|value| {
                value
                    .split(|byte| crate::latched_env::is_injection_separator(*byte, separator))
                    .filter(|part| !part.is_empty())
                    .filter(|part| !is_own.is_some_and(|matcher| matcher(part)))
                    .any(|part| part == lib || same_file(part, lib))
            });
            if !already_present {
                added_other = true;
            }
        });
    }

    if !removed_own && !added_other && !crate::latched_env::armed() {
        return std::ptr::null_mut();
    }

    let visit_extra = |emit: &mut dyn FnMut(&[u8])| {
        if propagate_others {
            visit_enabled_libraries(true, false, &mut |lib| {
                if !is_own.is_some_and(|matcher| matcher(lib)) {
                    emit(lib);
                }
            });
        }
    };

    crate::latched_env::EnvBuilder {
        source,
        inject_var: INJECT_VAR_NAME.as_bytes(),
        separator,
        injection: crate::latched_env::InjectionPlan::StripOwnAndMerge {
            is_own,
            visit_extra: &visit_extra,
        },
        same_library: same_file,
    }
    .build()
}

/// `source` with ONLY this library's own path (and any loaded copies of the
/// same library on macOS) removed from its injection variable, keeping all
/// other preload entries intact without truncation and (when `propagate_others`
/// is true) merging any other enabled registered libraries. Fails closed if
/// this library's own path cannot be resolved. Allocates nothing from the heap
/// and uses no large stack buffers (safe in `vfork` children and small-stack
/// threads).
#[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
pub(crate) unsafe fn strip_own_from(
    source: &[*const libc::c_char],
    propagate_others: bool,
) -> *mut *mut libc::c_char {
    if let Some(own) = own_library_path_bytes() {
        let matcher = |entry: &[u8]| entry_matches_own_library(entry, own);
        strip_matching_from(source, Some(&matcher), propagate_others)
    } else {
        strip_matching_from(source, None, propagate_others)
    }
}

/// Free an environment array created by `modify_envp_with_injection` or
/// `strip_registered_injection`.
///
/// # Safety
///
/// The caller must ensure that `envp` was created by one of them and has not
/// been freed already.
pub unsafe fn free_modified_envp(envp: *mut *mut libc::c_char) {
    crate::latched_env::release(envp);
}

/// Initialize the auto-propagation module.
/// This is called automatically via a ctor function.
#[ctor::ctor]
fn init_auto_propagation() {
    unsafe {
        // Look the shared registry up now, so no exec hook ever has to.
        let _ = get_propagation_registry();
        register_propagation_node();
    }
}

/// The rebuild runs in exec hooks, including in a `vfork` child and in the
/// child of a `fork` from a multithreaded process, so it must not allocate:
/// this counts the heap allocations the calling thread makes during one
/// propagating rebuild through an armed table.
#[cfg(all(test, target_os = "linux"))]
mod allocation_tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicI64, AtomicUsize};

    struct Counting;

    /// The thread whose allocations are counted (0: none).
    static COUNTED_THREAD: AtomicI64 = AtomicI64::new(0);
    static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

    fn note() {
        // SAFETY: gettid has no preconditions and does not allocate.
        if COUNTED_THREAD.load(Ordering::Relaxed) == i64::from(unsafe { libc::gettid() }) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
    }

    // SAFETY: every call is forwarded to the system allocator unchanged.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note();
            System.alloc(layout)
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout)
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            note();
            System.realloc(ptr, layout, size)
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    #[test]
    fn a_propagating_rebuild_allocates_nothing() {
        crate::latched_env::declare_pinned_group(&["AH_ALLOCATION_TEST_PINNED"], true);
        crate::latched_env::declare_overridable(&["AH_ALLOCATION_TEST_OVERRIDABLE"]);
        enable_auto_propagation();
        let entries = [
            CString::new(format!("{INJECT_VAR_NAME}=/tmp/a-users-library.so")).unwrap(),
            CString::new("AH_ALLOCATION_TEST_PINNED=caller").unwrap(),
            CString::new("LD_AUDIT=/tmp/an-audit-module.so").unwrap(),
            CString::new("UNRELATED=1").unwrap(),
        ];
        let mut envp: Vec<*mut libc::c_char> =
            entries.iter().map(|entry| entry.as_ptr() as *mut libc::c_char).collect();
        envp.push(std::ptr::null_mut());

        // SAFETY: gettid has no preconditions.
        COUNTED_THREAD.store(i64::from(unsafe { libc::gettid() }), Ordering::SeqCst);
        // SAFETY: `envp` is NULL-terminated over live C strings.
        let rebuilt = unsafe { modify_envp_with_injection(envp.as_ptr()) };
        let required = rebuild_required();
        COUNTED_THREAD.store(0, Ordering::SeqCst);
        let allocations = ALLOCATIONS.load(Ordering::SeqCst);

        assert!(!rebuilt.is_null(), "a propagating rebuild produces a block");
        assert!(
            required,
            "an armed, propagating process requires the rebuild"
        );
        // SAFETY: the block came from `modify_envp_with_injection`.
        unsafe { free_modified_envp(rebuilt) };

        // Also verify zero heap allocations on the leave-marker / own-strip path
        // with an over-8 KiB injection value.
        honour_leave_marker();
        let mut long_entries = Vec::new();
        for i in 0..250 {
            long_entries.push(format!("/opt/extra/lib_entry_{i:04}_padding_library.so"));
        }
        let own_path = own_library_path_bytes().map(|b| String::from_utf8_lossy(b).into_owned());
        if let Some(ref own) = own_path {
            long_entries.push(own.clone());
        }
        let long_inject =
            CString::new(format!("{INJECT_VAR_NAME}={}", long_entries.join(":"))).unwrap();
        let leave_marker = CString::new(format!("{LEAVE_MARKER}=1")).unwrap();
        let strip_entries = [long_inject, leave_marker];
        let mut strip_envp: Vec<*mut libc::c_char> =
            strip_entries.iter().map(|entry| entry.as_ptr() as *mut libc::c_char).collect();
        strip_envp.push(std::ptr::null_mut());

        ALLOCATIONS.store(0, Ordering::SeqCst);
        COUNTED_THREAD.store(i64::from(unsafe { libc::gettid() }), Ordering::SeqCst);
        let stripped = unsafe { strip_registered_injection(strip_envp.as_ptr()) };
        COUNTED_THREAD.store(0, Ordering::SeqCst);
        let strip_allocations = ALLOCATIONS.load(Ordering::SeqCst);
        if !stripped.is_null() {
            unsafe { free_modified_envp(stripped) };
        }

        disable_auto_propagation();
        assert_eq!(allocations, 0, "the rebuild allocated {allocations} times");
        assert_eq!(
            strip_allocations, 0,
            "the own-strip rebuild allocated {strip_allocations} times"
        );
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

    /// The merged injection value for `existing` and `libs`, with
    /// `/alias/shim.so` standing for another path to `/lib/shim.so`.
    fn merged(existing: Option<&str>, libs: &[&str]) -> String {
        let libraries = libs.join(":");
        let mut parts: [&[u8]; 16] = [&[]; 16];
        let used = crate::latched_env::merge_injection_parts(
            existing.map(str::as_bytes),
            libraries.as_bytes(),
            b":",
            |entry, lib| entry == b"/alias/shim.so" && lib == b"/lib/shim.so",
            &mut parts,
        );
        String::from_utf8(parts[..used].concat()).unwrap()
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

    /// `envp` for the entries, kept alive by the returned strings.
    fn env_block(entries: &[&str]) -> (Vec<CString>, Vec<*mut libc::c_char>) {
        let owned: Vec<CString> =
            entries.iter().map(|entry| CString::new(*entry).unwrap()).collect();
        let mut block: Vec<*mut libc::c_char> =
            owned.iter().map(|entry| entry.as_ptr() as *mut libc::c_char).collect();
        block.push(std::ptr::null_mut());
        (owned, block)
    }

    /// Runs `with` after registering `/tmp/registered-stackable-shim` as this
    /// process's library, with propagation enabled, and restores both.
    fn with_registered_library(with: impl FnOnce()) {
        honour_leave_marker();
        enable_auto_propagation();
        unsafe {
            let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
            let original_path = (*node_ptr).library_path;
            let registered_path = CString::new("/tmp/registered-stackable-shim").unwrap();
            (*node_ptr).library_path = registered_path.as_ptr();
            with();
            (*node_ptr).library_path = original_path;
        }
        disable_auto_propagation();
    }

    fn injected_value(block: *mut *mut libc::c_char) -> Option<String> {
        let prefix = format!("{INJECT_VAR_NAME}=");
        unsafe { crate::latched_env::entries(block as *const *mut libc::c_char) }
            .iter()
            .map(|&raw| unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned())
            .find_map(|entry| entry.strip_prefix(&prefix).map(str::to_owned))
    }

    /// A child marked as leaving the session gets no registered library: the
    /// one its caller inherited is removed, the others stay, and none is added
    /// when the caller listed no injection variable.
    #[test]
    fn a_marked_child_is_started_without_the_registered_library() {
        with_registered_library(|| {
            let marker = format!("{LEAVE_MARKER}=1");
            let inherited =
                format!("{INJECT_VAR_NAME}=/tmp/kept.so:/tmp/registered-stackable-shim");
            let (_owned, envp) = env_block(&[&inherited, &marker, "UNRELATED=1"]);
            let rebuilt = unsafe { modify_envp_with_injection(envp.as_ptr()) };
            assert!(
                !rebuilt.is_null(),
                "the inherited registered library must be stripped"
            );
            assert_eq!(injected_value(rebuilt).as_deref(), Some("/tmp/kept.so"));
            unsafe { free_modified_envp(rebuilt) };

            let only = format!("{INJECT_VAR_NAME}=/tmp/registered-stackable-shim");
            let (_owned, envp) = env_block(&[&only, &marker]);
            let rebuilt = unsafe { modify_envp_with_injection(envp.as_ptr()) };
            assert!(!rebuilt.is_null());
            assert_eq!(
                injected_value(rebuilt),
                None,
                "an emptied variable is dropped"
            );
            unsafe { free_modified_envp(rebuilt) };

            let (_owned, envp) = env_block(&[&marker, "UNRELATED=1"]);
            let rebuilt = unsafe { modify_envp_with_injection(envp.as_ptr()) };
            assert!(
                rebuilt.is_null(),
                "nothing to add, nothing to strip: the caller's block is used"
            );
        });
    }

    /// Without the marker the same environments propagate, and a name that
    /// only starts like the marker is not it.
    #[test]
    fn an_unmarked_child_still_gets_the_registered_library() {
        with_registered_library(|| {
            for entries in [
                vec!["UNRELATED=1"],
                vec!["AH_CMDTRACE_DISABLE_AUTO_PROPAGATION_X=1"],
                vec!["XAH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1"],
            ] {
                let (_owned, envp) = env_block(&entries);
                let rebuilt = unsafe { modify_envp_with_injection(envp.as_ptr()) };
                assert!(!rebuilt.is_null(), "{entries:?}");
                assert_eq!(
                    injected_value(rebuilt).as_deref(),
                    Some("/tmp/registered-stackable-shim"),
                    "{entries:?}"
                );
                unsafe { free_modified_envp(rebuilt) };
            }
        });
    }

    /// An armed process ignores the marker: its children must meet the hooks,
    /// so the registered library is propagated whatever the child's
    /// environment says. Arming is process-wide and permanent, so this runs
    /// in a process of its own under nextest (the repository's runner).
    #[test]
    fn an_armed_process_ignores_the_marker() {
        crate::latched_env::declare_pinned_group(&["AH_MARKER_TEST_PINNED"], true);
        with_registered_library(|| {
            let marker = format!("{LEAVE_MARKER}=1");
            let (_owned, envp) = env_block(&[&marker, "UNRELATED=1"]);
            let rebuilt = unsafe { modify_envp_with_injection(envp.as_ptr()) };
            assert!(!rebuilt.is_null());
            assert_eq!(
                injected_value(rebuilt).as_deref(),
                Some("/tmp/registered-stackable-shim"),
                "an armed process propagates to a marked child"
            );
            unsafe { free_modified_envp(rebuilt) };
        });
    }

    /// glibc splits the injection variable on spaces too: a space-separated
    /// value naming the library loses it, and keeps the rest.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_marked_child_loses_a_space_separated_registered_library() {
        with_registered_library(|| {
            let marker = format!("{LEAVE_MARKER}=1");
            for (inherited, kept) in [
                (
                    "/tmp/kept.so /tmp/registered-stackable-shim",
                    Some("/tmp/kept.so"),
                ),
                (
                    "/tmp/registered-stackable-shim /tmp/kept.so",
                    Some("/tmp/kept.so"),
                ),
                (
                    "/tmp/a.so /tmp/registered-stackable-shim:/tmp/b.so",
                    Some("/tmp/a.so:/tmp/b.so"),
                ),
                ("/tmp/registered-stackable-shim", None),
            ] {
                let entry = format!("{INJECT_VAR_NAME}={inherited}");
                let (_owned, envp) = env_block(&[&entry, &marker]);
                let rebuilt = unsafe { modify_envp_with_injection(envp.as_ptr()) };
                assert!(!rebuilt.is_null(), "{inherited}");
                assert_eq!(injected_value(rebuilt).as_deref(), kept, "{inherited}");
                unsafe { free_modified_envp(rebuilt) };
            }
        });
    }

    /// A process that never opted in propagates to a marked child: the
    /// marker is honoured only where the owner of the hooks vouched for it.
    /// Opting in is process-wide and permanent, so this runs in a process of
    /// its own under nextest, like the armed case.
    #[test]
    fn a_process_that_did_not_opt_in_ignores_the_marker() {
        enable_auto_propagation();
        unsafe {
            let node_ptr = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
            let original = (*node_ptr).library_path;
            let registered = CString::new("/tmp/registered-stackable-shim").unwrap();
            (*node_ptr).library_path = registered.as_ptr();
            let marker = format!("{LEAVE_MARKER}=1");
            let (_owned, envp) = env_block(&[&marker]);
            let rebuilt = modify_envp_with_injection(envp.as_ptr());
            (*node_ptr).library_path = original;
            assert!(!rebuilt.is_null());
            assert_eq!(
                injected_value(rebuilt).as_deref(),
                Some("/tmp/registered-stackable-shim")
            );
            free_modified_envp(rebuilt);
        }
        disable_auto_propagation();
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

    /// removing a library's own preload entry must preserve every
    /// other registered library (such as an isolation shim) in the injection
    /// variable and keep propagating other enabled libraries.
    #[cfg(not(all(
        any(target_os = "macos", target_os = "ios"),
        not(ah_shim_own_strip_macos)
    )))]
    #[test]
    fn shim_own_strip_leave_marker_preserves_other_registered_shims() {
        honour_leave_marker();
        enable_auto_propagation();
        unsafe {
            let own_node = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
            let original_path = (*own_node).library_path;
            let own_path = CString::new("/opt/shims/libah_command_trace_shim.so").unwrap();
            let iso_path = CString::new("/opt/shims/libagentharborfs_interpose_shim.so").unwrap();
            (*own_node).library_path = own_path.as_ptr();

            let registry = get_propagation_registry();
            let head = registry_head(registry);
            let saved_head = head.load(Ordering::Acquire);

            let mut iso_node = PropagationNode {
                next: saved_head,
                library_path: iso_path.as_ptr(),
                enabled: AtomicBool::new(true),
            };
            head.store(core::ptr::addr_of_mut!(iso_node), Ordering::Release);

            let marker = format!("{LEAVE_MARKER}=1");

            // Case 1: inherited preload contains both shims; only own shim is removed.
            let both = format!(
                "{INJECT_VAR_NAME}=/opt/shims/libagentharborfs_interpose_shim.so:/opt/shims/libah_command_trace_shim.so"
            );
            let (_owned, envp) = env_block(&[&both, &marker]);
            let rebuilt = modify_envp_with_injection(envp.as_ptr());
            assert!(
                !rebuilt.is_null(),
                "rebuilding child env must remove own shim while retaining isolation shim"
            );
            assert_eq!(
                injected_value(rebuilt).as_deref(),
                Some("/opt/shims/libagentharborfs_interpose_shim.so"),
                "isolation shim must remain in {INJECT_VAR_NAME}"
            );
            free_modified_envp(rebuilt);

            // Case 2: empty preload with leave marker still propagates enabled isolation shim.
            let (_owned, envp) = env_block(&[&marker, "UNRELATED=1"]);
            let rebuilt = modify_envp_with_injection(envp.as_ptr());
            assert!(
                !rebuilt.is_null(),
                "enabled isolation shim must still propagate"
            );
            assert_eq!(
                injected_value(rebuilt).as_deref(),
                Some("/opt/shims/libagentharborfs_interpose_shim.so"),
                "only the enabled isolation shim must be propagated"
            );
            free_modified_envp(rebuilt);

            head.store(saved_head, Ordering::Release);
            (*own_node).library_path = original_path;
        }
        disable_auto_propagation();
    }

    /// co-loaded libraries must be preserved without truncation even
    /// when the injection variable is longer than 8 KiB.
    #[cfg(not(all(
        any(target_os = "macos", target_os = "ios"),
        not(ah_shim_own_strip_macos)
    )))]
    #[test]
    fn shim_own_strip_preserves_co_loaded_libraries_without_truncation() {
        honour_leave_marker();
        enable_auto_propagation();
        unsafe {
            let own_node = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
            let original_path = (*own_node).library_path;
            let own_path = CString::new("/opt/shims/libah_command_trace_shim.so").unwrap();
            let iso_path = CString::new("/opt/shims/libagentharborfs_interpose_shim.so").unwrap();
            (*own_node).library_path = own_path.as_ptr();

            let registry = get_propagation_registry();
            let head = registry_head(registry);
            let saved_head = head.load(Ordering::Acquire);

            let mut iso_node = PropagationNode {
                next: saved_head,
                library_path: iso_path.as_ptr(),
                enabled: AtomicBool::new(true),
            };
            head.store(core::ptr::addr_of_mut!(iso_node), Ordering::Release);

            let mut entries = Vec::new();
            for i in 0..300 {
                entries.push(format!("/opt/extra/lib_entry_{i:04}_padding_library.so"));
            }
            entries.push("/opt/shims/libah_command_trace_shim.so".to_string());
            entries.push("/opt/shims/libagentharborfs_interpose_shim.so".to_string());
            let raw_val = entries.join(":");
            assert!(raw_val.len() > 12_000, "test input must exceed 12 KiB");

            let preload = format!("{INJECT_VAR_NAME}={raw_val}");
            let marker = format!("{LEAVE_MARKER}=1");
            let (_owned, envp) = env_block(&[&preload, &marker]);
            let rebuilt = modify_envp_with_injection(envp.as_ptr());
            assert!(
                !rebuilt.is_null(),
                "rebuilding long injection entry must succeed"
            );
            let out = injected_value(rebuilt).expect("injection variable preserved");
            assert!(
                out.split(':').any(|e| e == "/opt/shims/libagentharborfs_interpose_shim.so"),
                "co-loaded isolation shim must be preserved without truncation (len={})",
                out.len()
            );
            assert!(
                !out.split(':').any(|e| e == "/opt/shims/libah_command_trace_shim.so"),
                "own shim must be omitted"
            );
            free_modified_envp(rebuilt);

            head.store(saved_head, Ordering::Release);
            (*own_node).library_path = original_path;
        }
        disable_auto_propagation();
    }

    /// incompatible-image withholding removes only this library's own
    /// path without re-adding sibling registered libraries, so sequential hooks
    /// from multiple loaded shims leave an incompatible image free of those
    /// shims while preserving unrelated entries.
    #[cfg(not(all(
        any(target_os = "macos", target_os = "ios"),
        not(ah_shim_own_strip_macos)
    )))]
    #[test]
    fn shim_own_strip_incompatible_image_strip_omits_own_without_readding_siblings() {
        enable_auto_propagation();
        unsafe {
            let own_node = core::ptr::addr_of_mut!(__STACKABLE_PROPAGATION_NODE);
            let original_path = (*own_node).library_path;
            let lib_a = CString::new("/opt/shims/lib_a.so").unwrap();
            let lib_b = CString::new("/opt/shims/lib_b.so").unwrap();
            let unrelated = "/opt/user/lib_unrelated.so";

            let registry = get_propagation_registry();
            let head = registry_head(registry);
            let saved_head = head.load(Ordering::Acquire);

            let mut node_b = PropagationNode {
                next: saved_head,
                library_path: lib_b.as_ptr(),
                enabled: AtomicBool::new(true),
            };
            head.store(core::ptr::addr_of_mut!(node_b), Ordering::Release);

            // Step 1: lib_a withholds itself on an incompatible image.
            (*own_node).library_path = lib_a.as_ptr();
            let initial =
                format!("{INJECT_VAR_NAME}={unrelated}:/opt/shims/lib_a.so:/opt/shims/lib_b.so");
            let (_owned, envp) = env_block(&[&initial]);
            let after_a = strip_registered_injection(envp.as_ptr());
            assert!(!after_a.is_null(), "lib_a must be removed");
            assert_eq!(
                injected_value(after_a).as_deref(),
                Some("/opt/user/lib_unrelated.so:/opt/shims/lib_b.so"),
                "lib_a removes only itself without touching lib_b or unrelated entries"
            );

            // Step 2: lib_b then withholds itself from `after_a` without re-adding lib_a.
            (*own_node).library_path = lib_b.as_ptr();
            (*core::ptr::addr_of_mut!(node_b)).library_path = lib_a.as_ptr();
            let after_b = strip_registered_injection(after_a);
            assert!(!after_b.is_null(), "lib_b must be removed");
            assert_eq!(
                injected_value(after_b).as_deref(),
                Some(unrelated),
                "after both libraries withhold themselves, neither is re-added and unrelated entries remain"
            );

            free_modified_envp(after_b);
            free_modified_envp(after_a);
            head.store(saved_head, Ordering::Release);
            (*own_node).library_path = original_path;
        }
        disable_auto_propagation();
    }

    /// when a library's own path is unavailable, stripping fails
    /// closed by preserving the caller's existing injection entries intact.
    #[cfg(not(all(
        any(target_os = "macos", target_os = "ios"),
        not(ah_shim_own_strip_macos)
    )))]
    #[test]
    fn shim_own_strip_strip_fails_closed_when_own_path_is_unknown() {
        let initial = format!(
            "{INJECT_VAR_NAME}=/opt/shims/libagentharborfs_interpose_shim.so:/opt/user/lib_extra.so"
        );
        let (_owned, envp) = env_block(&[&initial]);
        let visit_none = |_emit: &mut dyn FnMut(&[u8])| {};
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let plan = crate::latched_env::InjectionPlan::StripOwnAndMerge {
            strip_own: None,
            visit_extra: &visit_none,
        };
        #[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
        let plan = crate::latched_env::InjectionPlan::StripOwnAndMerge {
            is_own: None,
            visit_extra: &visit_none,
        };
        let rebuilt = unsafe {
            crate::latched_env::EnvBuilder {
                source: source_entries(envp.as_ptr()),
                inject_var: INJECT_VAR_NAME.as_bytes(),
                separator: b':',
                injection: plan,
                same_library: same_file,
            }
            .build()
        };
        assert!(!rebuilt.is_null());
        assert_eq!(
            injected_value(rebuilt).as_deref(),
            Some("/opt/shims/libagentharborfs_interpose_shim.so:/opt/user/lib_extra.so"),
            "unknown own path must fail closed and preserve every entry intact"
        );
        unsafe { free_modified_envp(rebuilt) };
    }

    /// when two copies of the same library are loaded alongside an
    /// isolation shim, removing that library strips both of its copies while
    /// preserving the isolation shim, and a sequential incompatible-image
    /// withhold by each component leaves no library re-added.
    #[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
    #[test]
    fn shim_own_strip_two_copies_of_own_library_are_both_stripped_while_isolation_survives() {
        let copy_a = b"/opt/v1/libah_command_trace_shim.dylib";
        let copy_b = b"/opt/v2/libah_command_trace_shim.dylib";
        let iso = b"/opt/shims/libagentharborfs_interpose_shim.dylib";
        let unrelated = "/opt/user/lib_unrelated.dylib";

        let initial = format!(
            "{INJECT_VAR_NAME}={unrelated}:{}:{}:{}",
            std::str::from_utf8(copy_a).unwrap(),
            std::str::from_utf8(iso).unwrap(),
            std::str::from_utf8(copy_b).unwrap(),
        );
        let (_owned, envp) = env_block(&[&initial]);
        let match_cmdtrace = |entry: &[u8]| entry == copy_a || entry == copy_b;
        let match_iso = |entry: &[u8]| entry == iso;

        // Leave-marker / single-component strip removes both copies of
        // cmdtrace while keeping the co-loaded isolation shim and unrelated entry.
        let after_cmdtrace = unsafe {
            strip_matching_from(source_entries(envp.as_ptr()), Some(&match_cmdtrace), false)
        };
        assert!(!after_cmdtrace.is_null());
        assert_eq!(
            injected_value(after_cmdtrace).as_deref(),
            Some("/opt/user/lib_unrelated.dylib:/opt/shims/libagentharborfs_interpose_shim.dylib"),
            "both copies of own library must be removed while isolation shim survives"
        );

        // Incompatible-image withhold: the second component then removes its
        // own library, leaving only unrelated entries and re-adding neither copy.
        let after_iso =
            unsafe { strip_matching_from(source_entries(after_cmdtrace), Some(&match_iso), false) };
        assert!(!after_iso.is_null());
        assert_eq!(
            injected_value(after_iso).as_deref(),
            Some(unrelated),
            "sequential withhold must leave only unrelated entries"
        );

        unsafe {
            free_modified_envp(after_iso);
            free_modified_envp(after_cmdtrace);
        }
    }

    /// when session policy is armed, a leave marker in the child
    /// environment must NOT narrow propagation to own-only — every enabled
    /// registered library (including co-loaded isolation shims) continues to
    /// propagate even when the child clears its injection variable.
    #[cfg(not(all(
        any(target_os = "macos", target_os = "ios"),
        not(ah_shim_own_strip_macos)
    )))]
    #[test]
    fn shim_own_strip_armed_policy_propagates_all_enabled_libraries_with_leave_marker() {
        crate::latched_env::declare_pinned_group(&["AH_ARMED_PROPAGATION_TEST_VAR"], true);
        enable_auto_propagation();

        let iso_path = CString::new("/opt/shims/libagentharborfs_interpose_shim.so").unwrap();
        let own_path = own_library_path_bytes()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .expect("own path available");

        unsafe {
            let registry = get_propagation_registry();
            let head = registry_head(registry);
            let saved_head = head.load(Ordering::Acquire);
            let mut iso_node = PropagationNode {
                next: saved_head,
                library_path: iso_path.as_ptr(),
                enabled: AtomicBool::new(true),
            };
            head.store(core::ptr::addr_of_mut!(iso_node), Ordering::Release);

            let leave = format!("{LEAVE_MARKER}=1");
            let (_owned, envp) = env_block(&[&leave]);
            let rebuilt = modify_envp_with_injection(envp.as_ptr());
            assert!(
                !rebuilt.is_null(),
                "armed rebuild must produce an env block"
            );
            let val = injected_value(rebuilt).expect("injection var must be present");
            assert!(
                val.split(':').any(|p| p == own_path),
                "armed policy must keep own library propagated, got: {val:?}"
            );
            assert!(
                val.split(':').any(|p| p == "/opt/shims/libagentharborfs_interpose_shim.so"),
                "armed policy must keep co-loaded isolation shim propagated even with leave marker, got: {val:?}"
            );

            free_modified_envp(rebuilt);
            head.store(saved_head, Ordering::Release);
        }
        disable_auto_propagation();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ptrace_debugger_basename_recognition() {
        for name in [
            "rr",
            ".rr-wrapped",
            "strace",
            "gdb",
            ".gdb-wrapped",
            "lldb",
            ".lldb-wrapped",
            "valgrind",
            "memcheck-amd64-linux",
            "callgrind-amd64-linux",
        ] {
            assert!(
                is_ptrace_debugger_basename(name.as_bytes()),
                "{name} should be recognised"
            );
        }
        for name in ["", "sh", "bash", "cargo", "rr-tool", "my-gdb", "strace2"] {
            assert!(
                !is_ptrace_debugger_basename(name.as_bytes()),
                "{name} must not be recognised"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn child_env_arms_exec_veto_matches_truthy_rules() {
        let (_o, armed) = env_block(&["AH_SAFETY_EXEC_VETO=1"]);
        assert!(unsafe { child_env_arms_exec_veto(armed.as_ptr()) });
        let (_o, armed_true) = env_block(&["AH_SAFETY_EXEC_VETO=true"]);
        assert!(unsafe { child_env_arms_exec_veto(armed_true.as_ptr()) });
        let (_o, armed_yes) = env_block(&["AH_SAFETY_EXEC_VETO= yes "]);
        assert!(unsafe { child_env_arms_exec_veto(armed_yes.as_ptr()) });

        for entries in [
            vec!["UNRELATED=1"],
            vec!["AH_SAFETY_EXEC_VETO="],
            vec!["AH_SAFETY_EXEC_VETO=0"],
            vec!["AH_SAFETY_EXEC_VETO=false"],
            vec!["AH_SAFETY_EXEC_VETO=FALSE"],
            vec!["AH_SAFETY_EXEC_VETO_X=1"],
        ] {
            let (_o, envp) = env_block(&entries);
            assert!(
                !unsafe { child_env_arms_exec_veto(envp.as_ptr()) },
                "{entries:?} must not count as arming veto"
            );
        }
    }
}
