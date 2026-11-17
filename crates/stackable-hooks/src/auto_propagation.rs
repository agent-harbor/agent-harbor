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
const LIBRARY_LIST_CAPACITY: usize = 8192;

/// Write the libraries that opted into propagation into `buffer`, separated
/// as the injection variable separates them, without allocating (this runs in
/// exec hooks, including in a `vfork` child). Returns the length written, or
/// `None` when no library wants propagation.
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
/// without this process's registered libraries, whatever the caller inherited
/// or listed in the injection variable, and without adding them. Other
/// entries of the variable are kept. A process that carries the marker itself
/// propagates nothing (the ah shim reads the same variable at load), so the
/// whole subtree below the marked child stays outside the session.
///
/// It is ignored unless the process opted in ([`honour_leave_marker`]) and in
/// an *armed* process ([`crate::latched_env::armed`]): there the hooks are an
/// enforcement, and a child that could name its way out of them would escape
/// it. Hooks, tests and fixtures that must not run under
/// the hooks use it in sessions that only trace.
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
pub unsafe fn strip_registered_injection(envp: *const *mut libc::c_char) -> *mut *mut libc::c_char {
    strip_from(source_entries(envp))
}

/// `source` with the registered libraries removed from its injection
/// variable, or NULL when it names none of them. This is the path of a
/// process that propagates nothing, and it may allocate while deciding.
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
        disable_auto_propagation();
        assert_eq!(allocations, 0, "the rebuild allocated {allocations} times");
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
}
