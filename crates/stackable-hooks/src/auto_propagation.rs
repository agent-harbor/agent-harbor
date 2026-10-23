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
#[no_mangle]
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
unsafe fn lookup_propagation_registry() -> *mut PropagationRegistry {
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
unsafe fn lookup_propagation_registry() -> *mut PropagationRegistry {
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

/// The shared registry, looked up once when this library loads.
///
/// Exec hooks read it from here: they run in the child of a `vfork`, and of a
/// `fork` from a multithreaded process, where neither `dlsym` (the loader's
/// lock) nor an allocation is safe (`specs/Command-Execution-Tracing.md` § 8,
/// "the rebuild allocates nothing").
static CACHED_REGISTRY: AtomicPtr<PropagationRegistry> = AtomicPtr::new(std::ptr::null_mut());

/// The shared registry: the cached pointer, or a lookup made before this
/// library's constructor ran.
unsafe fn get_propagation_registry() -> *mut PropagationRegistry {
    let cached = CACHED_REGISTRY.load(Ordering::Acquire);
    if !cached.is_null() {
        return cached;
    }
    let found = lookup_propagation_registry();
    CACHED_REGISTRY.store(found, Ordering::Release);
    found
}

/// The registry's list head as an atomic.
///
/// # Safety
///
/// `registry` must be the live shared registry.
unsafe fn head_of<'a>(registry: *mut PropagationRegistry) -> &'a AtomicPtr<PropagationNode> {
    // SAFETY: `head` is a pointer-sized, pointer-aligned field, which is the
    // layout `AtomicPtr` has; every access to it goes through this view.
    &*(core::ptr::addr_of!((*registry).head) as *const AtomicPtr<PropagationNode>)
}

/// The registry's list head, read without its lock.
///
/// Nodes are only ever added, at the front, each fully written before it is
/// published with a release store ([`publish_node`]), and never removed, so
/// an acquire load sees a complete list. Readers take no lock because a
/// `fork` while another thread held it would leave the child's exec hooks
/// waiting on it forever.
unsafe fn registry_head(registry: *mut PropagationRegistry) -> *mut PropagationNode {
    head_of(registry).load(Ordering::Acquire)
}

/// Publish `node` at the front of the registry's list. Call with the
/// registry's lock held: it orders concurrent writers (readers need none).
unsafe fn publish_node(registry: *mut PropagationRegistry, node: *mut PropagationNode) {
    (*node).next = registry_head(registry);
    head_of(registry).store(node, Ordering::Release);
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

        publish_node(registry, node_ptr);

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

/// Get every stackable-hooks library registered in this process, regardless of
/// whether it opted into propagation.
fn get_registered_libraries() -> Vec<Vec<u8>> {
    unsafe {
        let mut paths = Vec::new();
        let mut current = registry_head(get_propagation_registry());
        while !current.is_null() {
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
        let mut current = registry_head(get_propagation_registry());
        while !current.is_null() {
            if (*current).enabled.load(Ordering::Acquire) && !(*current).library_path.is_null() {
                let path = CStr::from_ptr((*current).library_path).to_bytes();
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
    let mut current = unsafe { registry_head(get_propagation_registry()) };
    while !current.is_null() {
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
    let mut buffer = [0u8; LIBRARY_LIST_CAPACITY];
    match libraries_to_propagate(&mut buffer) {
        Some(len) => crate::latched_env::EnvBuilder {
            source,
            inject_var: INJECT_VAR_NAME.as_bytes(),
            separator: if cfg!(unix) { b':' } else { b';' },
            libraries: Some(&buffer[..len]),
            inject_replacement: None,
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
