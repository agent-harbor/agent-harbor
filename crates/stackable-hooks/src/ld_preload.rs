// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use core::cell::Cell;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, Ordering};
use libc::c_char;

#[link(name = "dl")]
extern "C" {
    fn dlsym(handle: *const c_void, symbol: *const c_char) -> *const c_void;
}

const RTLD_NEXT: *const c_void = -1isize as *const c_void;

/// # Safety
///
/// Performs dynamic symbol resolution via `dlsym(RTLD_NEXT, ...)`.
/// The returned pointer may be invalid if the symbol is missing.
pub unsafe fn dlsym_next(symbol: &'static str) -> *const u8 {
    let ptr = dlsym(RTLD_NEXT, symbol.as_ptr() as *const c_char);
    if ptr.is_null() {
        panic!(
            "stackable-hooks: unable to find underlying function for {}",
            symbol
        );
    }
    ptr as *const u8
}

/// Returns true when debug logging is enabled via `STACKABLE_HOOKS_LOG=1`.
///
/// Used by the macro-generated hook dispatch code to gate verbose stderr output.
/// Quiet by default so end-users don't see interpose internals.
/// Checked once at first call via `libc::getenv` (avoids reentrancy through
/// hooked std::env functions) and cached in an atomic.
#[cfg(debug_assertions)]
pub fn debug_logging_enabled() -> bool {
    use core::sync::atomic::{AtomicU8, Ordering};
    // 0 = unchecked, 1 = disabled, 2 = enabled
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let enabled = unsafe {
                let val = libc::getenv(c"STACKABLE_HOOKS_LOG".as_ptr());
                !val.is_null() && *val == b'1' as libc::c_char
            };
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

static RUNTIME_READY: AtomicBool = AtomicBool::new(false);

thread_local! {
    // Use const initializer to satisfy clippy::missing_const_for_thread_local
    static HOOK_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Enable hooks to start intercepting function calls.
///
/// Hooks are automatically enabled during library initialization, but can
/// be manually controlled as needed.
pub fn enable_hooks() {
    RUNTIME_READY.store(true, Ordering::Release);
}

/// Disable hooks to stop intercepting function calls.
///
/// When hooks are disabled, hooked functions call the original system functions
/// directly without executing any hook logic.
pub fn disable_hooks() {
    RUNTIME_READY.store(false, Ordering::Release);
}

pub fn hooks_enabled() -> bool {
    RUNTIME_READY.load(Ordering::Acquire)
}

/// Returns true when hooks are allowed to run (no active reentrancy guard).
pub fn hooks_allowed() -> bool {
    HOOK_DEPTH.with(|cell| cell.get() == 0)
}

/// Execute `f` with reentrancy temporarily suppressed.
pub fn with_reentrancy<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    HOOK_DEPTH.with(|cell| {
        let current = cell.get();
        if current == 0 {
            f()
        } else {
            cell.set(current - 1);
            let result = f();
            cell.set(current);
            result
        }
    })
}

pub struct HookGuard;

impl HookGuard {
    pub fn new() -> Self {
        HOOK_DEPTH.with(|cell| cell.set(cell.get() + 1));
        HookGuard
    }
}

impl Default for HookGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        HOOK_DEPTH.with(|cell| {
            let current = cell.get();
            if current > 0 {
                cell.set(current - 1);
            }
        });
    }
}

#[ctor::ctor]
fn auto_enable_hooks() {
    enable_hooks();
}

/// # Safety
///
/// Returns a canonical pointer shared across every copy of the library.
pub unsafe fn canonical_symbol<T>(symbol: &'static str, local: *mut T) -> *mut T {
    let ptr = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr() as *const c_char);
    if ptr.is_null() { local } else { ptr as *mut T }
}

/// # Safety
///
/// Resolves the original (uninterposed) symbol.
///
/// `dlsym(RTLD_NEXT)` finds the next definition after the calling library.
/// When a second copy of a stackable-hooks library is loaded (a shim
/// preloaded on top of another copy of itself, or of another version), that
/// definition is the other copy's exported hook. Its body calls
/// `__stackable_dispatch_<symbol>`, which the dynamic linker binds to the
/// first copy's dispatcher by ordinary interposition, and that dispatcher
/// calls this resolved pointer again: the process recurses until its stack
/// overflows. Every copy shares one registry (`canonical_symbol`), so the
/// real function is the first definition loaded after the **last** copy
/// ([`skip_stackable_copies`]).
///
/// With one copy loaded (the usual case) this is `dlsym(RTLD_NEXT)` alone:
/// whether others are loaded is decided once ([`other_copies_loaded`]), so
/// a hooked call in a signal handler or a `vfork` child does no more than
/// before.
pub unsafe fn resolve_original(
    symbol: &'static str,
    _mach_symbol: &'static str,
    _dispatch: *const c_void,
) -> *const c_void {
    let real = find_original(symbol);
    if real.is_null() {
        panic!(
            "stackable-hooks: unable to find underlying function for {}",
            symbol
        );
    }
    real
}

/// [`resolve_original`]'s answer, or null when nothing after this library
/// defines `symbol`, for a hook's registration to cache before any call.
///
/// The lookup is `dlsym`, which takes glibc's `GL(dl_load_lock)` (and
/// `dladdr1`/`dlopen(RTLD_NOLOAD)` when several copies are loaded). Made on
/// a hook's first call, it can wait for ever on that lock: `dlopen` holds it
/// for the whole of a library's constructors, so a thread a constructor
/// starts and waits for (LTTng-UST's listener threads, loaded by CoreCLR)
/// deadlocks on its first call to a function no thread had called yet; and a
/// child forked while another thread held it never sees it released. The
/// registration constructors run before any hook can, outside any hooked
/// call, and with the lock either free (the copies loaded at start-up) or
/// held by the very thread that runs them (a copy loaded with `dlopen`; the
/// lock is recursive). Null leaves the resolution to the first call, which
/// fails as it did before when the function does not exist.
///
/// A lookup that finds nothing leaves its message for the next `dlerror()`
/// on the thread that runs the constructor (the main thread before `main`,
/// or the thread inside `dlopen`), so the message is discarded here: a
/// program that reads `dlerror()` after a `dlopen` or `dlsym` of its own
/// without clearing it first must not be handed the shim's.
///
/// # Safety
///
/// `symbol` must be NUL-terminated.
#[doc(hidden)]
pub unsafe fn preresolve_original(symbol: &'static str) -> *const c_void {
    let real = find_original(symbol);
    if real.is_null() {
        libc::dlerror();
    }
    real
}

/// [`resolve_original`]'s answer, or null when nothing after this library
/// (and after every other stackable-hooks copy) defines `symbol`.
///
/// # Safety
///
/// `symbol` must be NUL-terminated.
unsafe fn find_original(symbol: &'static str) -> *const c_void {
    let next = dlsym(RTLD_NEXT, symbol.as_ptr() as *const c_char);
    if next.is_null() || !other_copies_loaded() {
        return next;
    }
    skip_stackable_copies(symbol, next)
}

/// Whether the real function a hook on `symbol` would call exists.
///
/// A hook is exported whether or not the C library it runs over has the
/// function. For an entry point newer than the oldest C library the shim is
/// loaded over (`execveat`, glibc 2.34; `pidfd_spawn` and `pidfd_spawnp`,
/// glibc 2.39) that is visible: a program that asks
/// `dlsym(RTLD_DEFAULT, …)` whether the entry point exists, as Rust's `weak!`
/// and C programs probing for optional features do, finds the hook, calls it,
/// and the hook's call to the real function would abort the process in
/// [`resolve_original`]. Such a hook asks this first and fails the call as
/// the C library reports an entry point it does not implement, with `ENOSYS`.
///
/// `symbol` is NUL-terminated, as for [`resolve_original`]. `cache` is the
/// hook's own static (0 undecided, 1 absent, 2 present): the lookup runs on
/// the first call, every later call is one atomic load. Use the
/// [`real_exists!`](crate::real_exists) macro, which supplies it.
pub fn real_exists(symbol: &'static str, cache: &core::sync::atomic::AtomicU8) -> bool {
    debug_assert!(symbol.ends_with('\0'));
    match cache.load(Ordering::Acquire) {
        1 => false,
        2 => true,
        _ => {
            // SAFETY: `symbol` is NUL-terminated (asserted above, and the
            // macro appends the NUL).
            let present = unsafe { !find_original(symbol).is_null() };
            cache.store(if present { 2 } else { 1 }, Ordering::Release);
            present
        }
    }
}

/// `real_exists!("pidfd_spawn")`: [`real_exists`] with a per-call-site cache.
#[macro_export]
macro_rules! real_exists {
    ($symbol:literal) => {{
        static CACHE: ::core::sync::atomic::AtomicU8 = ::core::sync::atomic::AtomicU8::new(0);
        $crate::ld_preload::real_exists(concat!($symbol, "\0"), &CACHE)
    }};
}

/// [`later_copy_original`]'s cached answer for a symbol that this copy hooks
/// and dispatches itself: a non-null address no real function has (an
/// aligned dangling pointer).
const DISPATCH_HERE: *mut c_void = core::ptr::dangling_mut::<c_void>();

/// # Safety
///
/// The real function a later copy's exported hook passes `symbol` to, or
/// null when the hook dispatches as usual (DESIGN.md, Linux, item 3).
///
/// A copy is a later copy for `symbol` when another stackable-hooks copy that
/// hooks it is loaded before it ([`an_earlier_copy_hooks`]). ELF interposition
/// binds callers of the symbol to an earlier definition, so a call reaching
/// this copy's exported hook came from an earlier copy's dispatcher, as its
/// real function: an older earlier copy resolves its real function with
/// `dlsym(RTLD_NEXT)` alone, which finds this hook. That dispatcher has
/// already run the shared hook chain, so the hook passes the call to the real
/// function ([`resolve_original`], which skips every copy) instead of
/// dispatching it again, which would recurse until the stack overflows. The
/// one other way in, a caller that looks the symbol up in this copy's own
/// handle (`dlsym(handle, …)`), then reaches the real function without the
/// hooks.
///
/// `cache` is the hook's own static: null until decided, [`DISPATCH_HERE`],
/// or the real function. It is decided on the first call while other copies
/// are loaded; with one copy loaded this is a single atomic load.
pub unsafe fn later_copy_original(
    symbol: &'static str,
    cache: &core::sync::atomic::AtomicPtr<c_void>,
) -> *const c_void {
    if !other_copies_loaded() {
        return core::ptr::null();
    }
    match cache.load(Ordering::Acquire) {
        DISPATCH_HERE => return core::ptr::null(),
        decided if !decided.is_null() => return decided,
        _ => {}
    }
    let decided = if an_earlier_copy_hooks(symbol) {
        resolve_original(symbol, "", core::ptr::null()) as *mut c_void
    } else {
        DISPATCH_HERE
    };
    cache.store(decided, Ordering::Release);
    if decided == DISPATCH_HERE {
        core::ptr::null()
    } else {
        decided
    }
}

/// Whether a stackable-hooks copy that hooks `symbol` is loaded before this
/// copy (in link-map order), so that its `dlsym(RTLD_NEXT)` can find this
/// copy's hook. A library that interposes `symbol` without being such a copy
/// does not count: under it alone this copy's hooks still run. The order is
/// asked rather than which definition wins `dlsym(RTLD_DEFAULT)`, because an
/// unrelated interposer (or the main program) ahead of an older copy wins
/// that lookup while the older copy's resolver still lands here.
unsafe fn an_earlier_copy_hooks(symbol: &'static str) -> bool {
    // This copy's own object, found from a function that is not exported:
    // the address of an exported one may be the interposing copy's.
    let this_copy = object_of(count_copies as *const c_void);
    if this_copy.is_null() {
        return false;
    }
    let mut object = this_copy;
    while !(*object).l_prev.is_null() {
        object = (*object).l_prev;
        if is_stackable_copy(object, symbol) {
            return true;
        }
    }
    false
}

/// The propagation registry every stackable-hooks library exports, by which
/// a loaded copy is counted (every version since 0.6.16 has it).
const COPY_MARKER: &[u8] = b"__STACKABLE_PROPAGATION_REGISTRY\0";

/// The prefix of the per-symbol registry every stackable-hooks library
/// exports (`__STACKABLE_SHARED_<symbol>`), by which a copy hooking a given
/// symbol is recognised.
const SHARED_PREFIX: &[u8] = b"__STACKABLE_SHARED_";

/// [`other_copies_loaded`]'s answer: 0 not decided, 1 this copy alone, 2
/// several.
static COPIES: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Whether another stackable-hooks library is loaded beside this one.
/// Decided once, by this library's constructor (outside any hooked call),
/// or by a resolution that runs before it (a hooked call from an earlier
/// constructor). A copy loaded later by `dlopen` is not seen.
fn other_copies_loaded() -> bool {
    match COPIES.load(Ordering::Acquire) {
        1 => false,
        2 => true,
        _ => {
            let several = unsafe { count_copies() } > 1;
            COPIES.store(if several { 2 } else { 1 }, Ordering::Release);
            several
        }
    }
}

#[ctor::ctor]
fn decide_other_copies() {
    let _ = other_copies_loaded();
}

/// How many loaded objects are stackable-hooks libraries.
unsafe fn count_copies() -> usize {
    let mut object = object_of(count_copies as *const c_void);
    if object.is_null() {
        return 1;
    }
    while !(*object).l_prev.is_null() {
        object = (*object).l_prev;
    }
    let mut copies = 0;
    while !object.is_null() {
        if !defined_in(object, COPY_MARKER.as_ptr() as *const c_char).is_null() {
            copies += 1;
        }
        object = (*object).l_next;
    }
    copies
}

/// The leading fields of glibc's `struct link_map` (`<link.h>`), which are
/// public and stable; the rest of the structure is private to glibc.
#[allow(dead_code)] // `l_next` and `l_prev` are read; the others fix the layout.
#[repr(C)]
struct LinkMapPrefix {
    l_addr: usize,
    l_name: *const c_char,
    l_ld: *const c_void,
    l_next: *const LinkMapPrefix,
    l_prev: *const LinkMapPrefix,
}

const RTLD_DL_LINKMAP: libc::c_int = 2;

#[link(name = "dl")]
extern "C" {
    fn dladdr1(
        addr: *const c_void,
        info: *mut libc::Dl_info,
        extra_info: *mut *mut c_void,
        flags: libc::c_int,
    ) -> libc::c_int;
}

/// The loaded object that contains `addr`, as its `link_map`.
unsafe fn object_of(addr: *const c_void) -> *const LinkMapPrefix {
    let mut info: libc::Dl_info = core::mem::zeroed();
    let mut map: *mut c_void = core::ptr::null_mut();
    if dladdr1(addr, &mut info, &mut map, RTLD_DL_LINKMAP) == 0 {
        return core::ptr::null();
    }
    map as *const LinkMapPrefix
}

/// `symbol` (NUL-terminated) as defined by `object` itself, not by one of
/// its dependencies.
///
/// The lookup needs a `dlopen` handle: glibc fills an object's own search
/// list only for the main program and for objects opened with `dlopen`, so a
/// `link_map` of a preloaded library is not a usable `dlsym` handle (a first
/// version of this fix used one and found nothing). `RTLD_NOLOAD` returns the
/// handle of the already loaded object without loading anything; the result
/// is checked to lie in `object`, because the handle's search list continues
/// into its dependencies.
unsafe fn defined_in(object: *const LinkMapPrefix, symbol: *const c_char) -> *const c_void {
    let name = (*object).l_name;
    if name.is_null() || *name == 0 {
        // The main program and the vDSO, which come before every preloaded
        // library and define nothing the copies need.
        return core::ptr::null();
    }
    let handle = libc::dlopen(name, libc::RTLD_NOLOAD | libc::RTLD_LAZY);
    if handle.is_null() {
        return core::ptr::null();
    }
    let found = dlsym(handle, symbol);
    libc::dlclose(handle);
    if !found.is_null() && object_of(found) == object {
        found
    } else {
        core::ptr::null()
    }
}

/// Whether `object` is a copy of a stackable-hooks library hooking
/// `symbol`: it defines that symbol's registry.
unsafe fn is_stackable_copy(object: *const LinkMapPrefix, symbol: &str) -> bool {
    let name = symbol.trim_end_matches('\0').as_bytes();
    // A fixed buffer, NUL-terminated by its zeroes.
    let mut marker = [0u8; 160];
    let length = SHARED_PREFIX.len() + name.len();
    if length + 1 > marker.len() {
        return false;
    }
    marker[..SHARED_PREFIX.len()].copy_from_slice(SHARED_PREFIX);
    marker[SHARED_PREFIX.len()..length].copy_from_slice(name);
    !defined_in(object, marker.as_ptr() as *const c_char).is_null()
}

/// `next` (the result of `dlsym(RTLD_NEXT)`), or, when it lies in another
/// stackable-hooks copy, the first definition of `symbol` loaded after the
/// last such copy, in link-map (load) order. An unrelated library that
/// interposes `symbol` between two copies is skipped with them: its hook is
/// not called, which is better than the recursion it would close.
unsafe fn skip_stackable_copies(symbol: &'static str, next: *const c_void) -> *const c_void {
    let first = object_of(next);
    if first.is_null() || !is_stackable_copy(first, symbol) {
        return next;
    }
    let mut last = first;
    let mut object = (*first).l_next;
    while !object.is_null() {
        if is_stackable_copy(object, symbol) {
            last = object;
        }
        object = (*object).l_next;
    }
    let symbol_ptr = symbol.as_ptr() as *const c_char;
    let mut object = (*last).l_next;
    while !object.is_null() {
        let found = defined_in(object, symbol_ptr);
        if !found.is_null() {
            return found;
        }
        object = (*object).l_next;
    }
    core::ptr::null()
}

#[macro_export]
macro_rules! call_next {
    ($($args:expr ),* $(,)?) => {
        $crate::ld_preload::with_reentrancy(|| unsafe {
            __stackable_call_next_fn!()(__stackable_current_self!(), $($args),*)
        })
    };
}

#[macro_export]
macro_rules! call_real {
    ($real_fn:ident $(, $args:expr )* $(,)?) => {
        $crate::__stackable_paste! {
            $crate::ld_preload::with_reentrancy(|| unsafe {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                [<__stackable_call_real_ $real_fn>](shared, $($args),*)
            })
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __stackable_export_hook {
    (priority: $priority:expr, unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        $crate::__stackable_hook_impl!(
            $real_fn,
            $hook_fn,
            [ $( ($v : $t) ),* ],
            $r,
            $priority,
            $body
        );
    };

    (priority: $priority:expr, unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) => $hook_fn:ident $body:block) => {
        $crate::__stackable_export_hook! { priority: $priority, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        $crate::__stackable_export_hook! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> $r => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) => $hook_fn:ident $body:block) => {
        $crate::__stackable_export_hook! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __stackable_hook_register {
    (priority: $priority:expr, unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        $crate::__stackable_paste! {
            #[allow(non_camel_case_types)]
            #[repr(C)]
            struct [<__StackableNode_ $real_fn>] {
                _private: [u8; 0],
            }

            #[allow(non_camel_case_types)]
            #[repr(C)]
            struct [<__StackableShared_ $real_fn>] {
                _private: [u8; 0],
            }

            impl ::std::panic::RefUnwindSafe for [<__StackableNode_ $real_fn>] {}
            impl ::std::panic::UnwindSafe for [<__StackableNode_ $real_fn>] {}
            impl ::std::panic::RefUnwindSafe for [<__StackableShared_ $real_fn>] {}
            impl ::std::panic::UnwindSafe for [<__StackableShared_ $real_fn>] {}

            extern "C" {
                fn [<__stackable_get_shared_ $real_fn>]() -> *mut [<__StackableShared_ $real_fn>];
                fn [<__stackable_call_real_ $real_fn>](
                    shared: *mut [<__StackableShared_ $real_fn>],
                    $($v : $t),*
                ) -> $r;
                fn [<__stackable_call_next_ $real_fn>](
                    node: *mut [<__StackableNode_ $real_fn>],
                    $($v : $t),*
                ) -> $r;
                fn [<__stackable_register_dynamic_ $real_fn>](
                    priority: i32,
                    hook: unsafe extern "C" fn(*mut [<__StackableNode_ $real_fn>], $($t),*) -> $r,
                ) -> *mut [<__StackableNode_ $real_fn>];
            }

            #[allow(unreachable_code)] // Required for hooks on diverging functions (e.g., exit -> !)
            pub unsafe extern "C" fn $hook_fn(
                node: *mut [<__StackableNode_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                macro_rules! __stackable_current_self {
                    () => { node };
                }
                macro_rules! __stackable_call_next_fn {
                    () => {
                        $crate::__stackable_paste! { [<__stackable_call_next_ $real_fn>] }
                    };
                }
                match ::std::panic::catch_unwind(|| {
                    $body
                }) {
                    Ok(value) => value,
                    Err(_) => {
                        let shared = [<__stackable_get_shared_ $real_fn>]()
                            as *mut [<__StackableShared_ $real_fn>];
                        [<__stackable_call_real_ $real_fn>](shared, $($v),*)
                    }
                }
            }

            #[ctor::ctor]
            fn [<__stackable_attach_ $real_fn _ $hook_fn>]() {
                unsafe {
                    [<__stackable_register_dynamic_ $real_fn>]($priority, $hook_fn);
                }
            }
        }
    };

    (priority: $priority:expr, unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) => $hook_fn:ident $body:block) => {
        $crate::__stackable_hook_register! { priority: $priority, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        $crate::__stackable_hook_register! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> $r => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) => $hook_fn:ident $body:block) => {
        $crate::__stackable_hook_register! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };
}

#[macro_export]
macro_rules! hook {
    (priority: $priority:expr, unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        #[cfg(stackable_hooks_internal_export)]
        $crate::__stackable_export_hook! {
            priority: $priority,
            unsafe fn $real_fn ( $( $v : $t ),* ) -> $r => $hook_fn $body
        }
        #[cfg(not(stackable_hooks_internal_export))]
        $crate::__stackable_hook_register! {
            priority: $priority,
            unsafe fn $real_fn ( $( $v : $t ),* ) -> $r => $hook_fn $body
        }
    };

    (priority: $priority:expr, unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) => $hook_fn:ident $body:block) => {
        $crate::hook! { priority: $priority, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        $crate::hook! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> $r => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) => $hook_fn:ident $body:block) => {
        $crate::hook! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };
}

#[macro_export]
macro_rules! real {
    ($($tt:tt)*) => {
        compile_error!(
            "stackable_hooks::real!() has been replaced by stackable_hooks::call_next!()"
        );
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __stackable_hook_impl {
    ($real_fn:ident, $hook_fn:ident, [ $( ($v:ident : $t:ty) ),* ], $r:ty, $priority:expr, $body:block) => {
        $crate::__stackable_paste! {
            type [<__StackableHookFn_ $real_fn>] =
                unsafe extern "C" fn(*mut [<__StackableNode_ $real_fn>], $($t),*) -> $r;

            #[allow(non_camel_case_types)]
            #[repr(C)]
            pub struct [<__StackableNode_ $real_fn>] {
                next: *mut [<__StackableNode_ $real_fn>],
                hook: [<__StackableHookFn_ $real_fn>],
                priority: i32,
            }

            type [<__StackableDynHookFn_ $real_fn>] =
                unsafe extern "C" fn(*mut [<__StackableNode_ $real_fn>], $($t),*) -> $r;

            #[allow(non_camel_case_types)]
            #[repr(C)]
            pub struct [<__StackableShared_ $real_fn>] {
                lock: ::libc::pthread_mutex_t,
                head: *mut [<__StackableNode_ $real_fn>],
                real: *const ::core::ffi::c_void,
            }

            impl [<__StackableShared_ $real_fn>] {
                const fn new() -> Self {
                    Self {
                        lock: ::libc::PTHREAD_MUTEX_INITIALIZER,
                        head: ::core::ptr::null_mut(),
                        real: ::core::ptr::null(),
                    }
                }
            }

            #[allow(non_upper_case_globals)]
            #[cfg_attr(
                target_env = "gnu",
                link_section = concat!(".gnu.linkonce.b.__STACKABLE_SHARED_", stringify!($real_fn))
            )]
            #[no_mangle]
            static mut [<__STACKABLE_SHARED_ $real_fn>]: [<__StackableShared_ $real_fn>] =
                [<__StackableShared_ $real_fn>]::new();

            #[allow(non_upper_case_globals)]
            static mut [<__STACKABLE_NODE_ $real_fn _ $hook_fn>]: [<__StackableNode_ $real_fn>] =
                [<__StackableNode_ $real_fn>] {
                    next: ::core::ptr::null_mut(),
                    hook: $hook_fn,
                    priority: $priority,
                };

            #[cfg_attr(
                target_env = "gnu",
                link_section = concat!(".gnu.linkonce.t.__stackable_get_shared_", stringify!($real_fn))
            )]
            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_get_shared_ $real_fn>]() -> *mut [<__StackableShared_ $real_fn>] {
                static mut CACHED: *mut [<__StackableShared_ $real_fn>] = ::core::ptr::null_mut();
                if !CACHED.is_null() {
                    return CACHED;
                }
                let ptr = $crate::ld_preload::canonical_symbol(
                    concat!("__STACKABLE_SHARED_", stringify!($real_fn), "\0"),
                    &mut [<__STACKABLE_SHARED_ $real_fn>] as *mut _,
                );
                CACHED = ptr;
                ptr
            }

            #[cfg_attr(
                target_env = "gnu",
                link_section = concat!(".gnu.linkonce.t.__stackable_call_real_", stringify!($real_fn))
            )]
            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_call_real_ $real_fn>](
                shared: *mut [<__StackableShared_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                if (*shared).real.is_null() {
                    (*shared).real = $crate::ld_preload::resolve_original(
                        concat!(stringify!($real_fn), "\0"),
                        concat!("_", stringify!($real_fn), "\0"),
                        [<__stackable_dispatch_ $real_fn>] as *const () as *const ::core::ffi::c_void,
                    );
                    // Debug output gated behind both debug_assertions AND
                    // STACKABLE_HOOKS_LOG=1 at runtime, so debug builds stay quiet
                    // unless explicitly asked.
                    #[cfg(debug_assertions)]
                    if $crate::ld_preload::debug_logging_enabled() {
                        const PREFIX: &str =
                            concat!("[stackable-hooks] resolved ", stringify!($real_fn), " -> 0x");
                        const DISPATCH_PREFIX: &str =
                            concat!("[stackable-hooks] dispatch  ", stringify!($real_fn), " -> 0x");
                        let mut buf = [0u8; 96];
                        unsafe fn write_hex_prefix(
                            prefix: &str,
                            value: usize,
                            buf: &mut [u8],
                        ) -> usize {
                            let mut idx = 0;
                            let prefix_bytes = prefix.as_bytes();
                            while idx < prefix_bytes.len() {
                                buf[idx] = prefix_bytes[idx];
                                idx += 1;
                            }
                            let mut v = value;
                            if v == 0 {
                                buf[idx] = b'0';
                                idx += 1;
                            } else {
                                let mut digits = [0u8; ::core::mem::size_of::<usize>() * 2];
                                let mut d_idx = digits.len();
                                while v > 0 {
                                    let nibble = (v & 0xF) as u8;
                                    d_idx -= 1;
                                    digits[d_idx] = match nibble {
                                        0..=9 => b'0' + nibble,
                                        _ => b'a' + (nibble - 10),
                                    };
                                    v >>= 4;
                                }
                                while d_idx < digits.len() {
                                    buf[idx] = digits[d_idx];
                                    idx += 1;
                                    d_idx += 1;
                                }
                            }
                            buf[idx] = b'\n';
                            idx + 1
                        }
                        let len = write_hex_prefix(
                            PREFIX,
                            (*shared).real as *const () as usize,
                            &mut buf,
                        );
                        libc::write(
                            libc::STDERR_FILENO,
                            buf.as_ptr() as *const libc::c_void,
                            len,
                        );
                        let dispatch_len = write_hex_prefix(
                            DISPATCH_PREFIX,
                            [<__stackable_dispatch_ $real_fn>] as *const () as usize,
                            &mut buf,
                        );
                        libc::write(
                            libc::STDERR_FILENO,
                            buf.as_ptr() as *const libc::c_void,
                            dispatch_len,
                        );
                    }
                }
                let real_fn: unsafe extern "C" fn($($t),*) -> $r =
                    ::core::mem::transmute((*shared).real);
                real_fn($($v),*)
            }

            #[allow(clippy::too_many_arguments)]
            #[allow(unreachable_code)] // Required for hooks on diverging functions (e.g., exit -> !)
            #[allow(clippy::diverging_sub_expression)] // Required for hooks on diverging functions
            unsafe fn [<__stackable_call_chain_ $real_fn>](
                shared: *mut [<__StackableShared_ $real_fn>],
                start: *mut [<__StackableNode_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                if start.is_null() {
                    return [<__stackable_call_real_ $real_fn>](shared, $($v),*);
                }
                ((*start).hook)(start, $($v),*)
            }

            #[cfg_attr(
                target_env = "gnu",
                link_section = concat!(".gnu.linkonce.t.__stackable_dispatch_", stringify!($real_fn))
            )]
            #[no_mangle]
            #[allow(unreachable_code)] // Required for hooks on diverging functions (e.g., exit -> !)
            #[allow(clippy::diverging_sub_expression)] // Required for hooks on diverging functions
            pub unsafe extern "C" fn [<__stackable_dispatch_ $real_fn>]($($v : $t),*) -> $r {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                if !$crate::ld_preload::hooks_enabled() {
                    return [<__stackable_call_real_ $real_fn>](shared, $($v),*);
                }
                let head = (*shared).head;
                if head.is_null() || !$crate::hooks_allowed() {
                    return [<__stackable_call_real_ $real_fn>](shared, $($v),*);
                }
                let _stackable_guard = $crate::HookGuard::new();
                [<__stackable_call_chain_ $real_fn>](shared, head, $($v),*)
            }

            #[allow(non_snake_case)]
            #[allow(clippy::too_many_arguments)]
            #[allow(unreachable_code)] // Required for hooks on diverging functions (e.g., exit -> !)
            #[allow(clippy::diverging_sub_expression)] // Required for hooks on diverging functions
            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_call_next_ $real_fn>](
                node: *mut [<__StackableNode_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                if !$crate::ld_preload::hooks_enabled() {
                    return [<__stackable_call_real_ $real_fn>](shared, $($v),*);
                }
                let next = if node.is_null() {
                    (*shared).head
                } else {
                    (*node).next
                };
                [<__stackable_call_chain_ $real_fn>](shared, next, $($v),*)
            }

            unsafe fn [<__stackable_insert_node_ $real_fn>](
                shared: *mut [<__StackableShared_ $real_fn>],
                node: *mut [<__StackableNode_ $real_fn>],
            ) {
                let lock_rc = ::libc::pthread_mutex_lock(&mut (*shared).lock as *mut _);
                if lock_rc != 0 {
                    panic!(
                        "stackable-hooks: pthread_mutex_lock failed with code {}",
                        lock_rc
                    );
                }

                if (*shared).head.is_null() {
                    (*shared).head = node;
                } else {
                    // Insert in priority order (lower priority numbers = higher priority)
                    let node_priority = (*node).priority;
                    if node_priority <= (*(*shared).head).priority {
                        // Insert at head
                        (*node).next = (*shared).head;
                        (*shared).head = node;
                    } else {
                        // Find insertion point
                        let mut current = (*shared).head;
                        while !(*current).next.is_null() && (*(*current).next).priority < node_priority {
                            current = (*current).next;
                        }
                        (*node).next = (*current).next;
                        (*current).next = node;
                    }
                }

                let unlock_rc =
                    ::libc::pthread_mutex_unlock(&mut (*shared).lock as *mut _);
                if unlock_rc != 0 {
                    panic!(
                        "stackable-hooks: pthread_mutex_unlock failed with code {}",
                        unlock_rc
                    );
                }
            }

            unsafe fn [<__stackable_register_node_ $real_fn _ $hook_fn>]() {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                let node = &mut [<__STACKABLE_NODE_ $real_fn _ $hook_fn>] as *mut _;
                [<__stackable_insert_node_ $real_fn>](shared, node);
                // Resolve the real function now, in the constructor, rather
                // than on the hook's first call (see `preresolve_original`).
                // Only into this copy's own registry: an earlier copy's
                // registry is left to that copy's resolver (DESIGN.md, Linux,
                // "Limitations").
                if shared == ::core::ptr::addr_of_mut!([<__STACKABLE_SHARED_ $real_fn>])
                    && (*shared).real.is_null()
                {
                    (*shared).real = $crate::ld_preload::preresolve_original(
                        concat!(stringify!($real_fn), "\0"),
                    );
                }
            }

            #[ctor::ctor]
            fn [<__stackable_register_ $real_fn _ $hook_fn>]() {
                unsafe {
                    [<__stackable_register_node_ $real_fn _ $hook_fn>]();
                }
            }

            #[allow(unreachable_code)] // Required for hooks on diverging functions (e.g., exit -> !)
            pub unsafe extern "C" fn $hook_fn(
                node: *mut [<__StackableNode_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                macro_rules! __stackable_current_self {
                    () => { node };
                }
                macro_rules! __stackable_call_next_fn {
                    () => {
                        $crate::__stackable_paste! { [<__stackable_call_next_ $real_fn>] }
                    };
                }
                match ::std::panic::catch_unwind(|| {
                    $body
                }) {
                    Ok(value) => value,
                    Err(_) => {
                        let shared = [<__stackable_get_shared_ $real_fn>]()
                            as *mut [<__StackableShared_ $real_fn>];
                        [<__stackable_call_real_ $real_fn>](shared, $($v),*)
                    }
                }
            }

            #[cfg_attr(
                target_env = "gnu",
                link_section = concat!(".gnu.linkonce.t.", stringify!($real_fn))
            )]
            #[no_mangle]
            #[allow(unreachable_code)] // Required for hooks on diverging functions (e.g., exit -> !)
            #[allow(clippy::diverging_sub_expression)] // Required for hooks on diverging functions
            pub unsafe extern "C" fn $real_fn($($v : $t),*) -> $r {
                // Called as an earlier copy's real function, the hook passes
                // the call on rather than dispatching it a second time
                // (`later_copy_original`).
                static ORIGINAL: ::core::sync::atomic::AtomicPtr<::core::ffi::c_void> =
                    ::core::sync::atomic::AtomicPtr::new(::core::ptr::null_mut());
                let original = $crate::ld_preload::later_copy_original(
                    concat!(stringify!($real_fn), "\0"),
                    &ORIGINAL,
                );
                if !original.is_null() {
                    let real_fn: unsafe extern "C" fn($($t),*) -> $r =
                        ::core::mem::transmute(original);
                    return real_fn($($v),*);
                }
                [<__stackable_dispatch_ $real_fn>]($($v),*)
            }

            #[cfg_attr(
                target_env = "gnu",
                link_section = concat!(".gnu.linkonce.t.__stackable_register_dynamic_", stringify!($real_fn))
            )]
            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_register_dynamic_ $real_fn>](
                priority: i32,
                hook: [<__StackableDynHookFn_ $real_fn>],
            ) -> *mut [<__StackableNode_ $real_fn>] {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                let node = ::std::boxed::Box::into_raw(::std::boxed::Box::new(
                    [<__StackableNode_ $real_fn>] {
                        next: ::core::ptr::null_mut(),
                        hook,
                        priority,
                    },
                ));
                [<__stackable_insert_node_ $real_fn>](shared, node);
                node
            }
        }
    };
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod stub_dispatchers {
    #![allow(non_camel_case_types, non_snake_case, static_mut_refs)]

    const STUB_PRIORITY: i32 = i32::MAX;

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn getpid() -> libc::pid_t => __stackable_stub_getpid {
            call_next!()
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn fork() -> libc::pid_t => __stackable_stub_fork {
            call_next!()
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn clone(
            fn_: extern "C" fn(*mut libc::c_void) -> libc::c_int,
            child_stack: *mut libc::c_void,
            flags: libc::c_int,
            arg: *mut libc::c_void,
            ptid: *mut libc::pid_t,
            tls: *mut libc::c_void,
            ctid: *mut libc::pid_t
        ) -> libc::c_int => __stackable_stub_clone {
            call_next!(fn_, child_stack, flags, arg, ptid, tls, ctid)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn write(
            fd: libc::c_int,
            buf: *const libc::c_void,
            count: libc::size_t
        ) -> libc::ssize_t => __stackable_stub_write {
            call_next!(fd, buf, count)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn writev(
            fd: libc::c_int,
            iov: *const libc::iovec,
            iovcnt: libc::c_int
        ) -> libc::ssize_t => __stackable_stub_writev {
            call_next!(fd, iov, iovcnt)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn dup(oldfd: libc::c_int) -> libc::c_int => __stackable_stub_dup {
            call_next!(oldfd)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn dup2(oldfd: libc::c_int, newfd: libc::c_int) -> libc::c_int
            => __stackable_stub_dup2 {
            call_next!(oldfd, newfd)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn dup3(
            oldfd: libc::c_int,
            newfd: libc::c_int,
            flags: libc::c_int
        ) -> libc::c_int => __stackable_stub_dup3 {
            call_next!(oldfd, newfd, flags)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn close(fd: libc::c_int) -> libc::c_int => __stackable_stub_close {
            call_next!(fd)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        // Use c_ulong for the third argument because fcntl is variadic and the
        // actual argument may be either an int (F_DUPFD, F_SETFD, etc.) or a
        // pointer to a struct (F_SETLK, F_GETLK, etc.). Using c_int would
        // truncate pointer values on 64-bit platforms, causing EFAULT.
        unsafe fn fcntl(fd: libc::c_int, cmd: libc::c_int, arg: libc::c_ulong) -> libc::c_int
            => __stackable_stub_fcntl {
            call_next!(fd, cmd, arg)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn sendmsg(
            fd: libc::c_int,
            msg: *const libc::msghdr,
            flags: libc::c_int
        ) -> libc::ssize_t => __stackable_stub_sendmsg {
            call_next!(fd, msg, flags)
        }
    }

    // Wait family stubs - needed for CommandEnd event tracking in ah-command-trace-shim
    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn wait(status: *mut libc::c_int) -> libc::pid_t
            => __stackable_stub_wait {
            call_next!(status)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn waitpid(
            pid: libc::pid_t,
            status: *mut libc::c_int,
            options: libc::c_int
        ) -> libc::pid_t => __stackable_stub_waitpid {
            call_next!(pid, status, options)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn wait4(
            pid: libc::pid_t,
            status: *mut libc::c_int,
            options: libc::c_int,
            rusage: *mut libc::rusage
        ) -> libc::pid_t => __stackable_stub_wait4 {
            call_next!(pid, status, options, rusage)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn waitid(
            idtype: libc::idtype_t,
            id: libc::id_t,
            infop: *mut libc::siginfo_t,
            options: libc::c_int
        ) -> libc::c_int => __stackable_stub_waitid {
            call_next!(idtype, id, infop, options)
        }
    }

    // Exit stubs - needed for self-reporting CommandEnd in ah-command-trace-shim
    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn exit(status: libc::c_int) -> ! => __stackable_stub_exit {
            call_next!(status)
        }
    }

    crate::hook! {
        priority: STUB_PRIORITY,
        unsafe fn _exit(status: libc::c_int) -> ! => __stackable_stub__exit {
            call_next!(status)
        }
    }
}

/// A hook on an entry point the C library does not have, reached the one way
/// a program reaches it then, through `dlsym(RTLD_DEFAULT, …)`: guarded by
/// [`real_exists!`](crate::real_exists) it fails the call with `ENOSYS`, as
/// `pidfd_spawn`'s and `execveat`'s hooks do on a C library older than the
/// entry point. Without the guard its call to the real function aborts the
/// process (`resolve_original`), and the test binary with it.
#[cfg(all(test, target_os = "linux"))]
// The `hook!` expansion names its types after the C function and takes
// references to its own statics, as in `propagation_hooks.rs`.
#[allow(non_camel_case_types, private_interfaces, static_mut_refs)]
mod absent_entry_point_tests {
    use core::sync::atomic::AtomicU8;

    crate::hook! {
        unsafe fn ah_stackable_hooks_absent_entry_point(code: libc::c_int) -> libc::c_int => guarded_absent_entry_point {
            if !crate::real_exists!("ah_stackable_hooks_absent_entry_point") {
                return libc::ENOSYS;
            }
            crate::call_next!(code)
        }
    }

    #[test]
    fn a_hook_over_an_absent_entry_point_reports_enosys() {
        // The exported hook itself, which is what `dlsym(RTLD_DEFAULT, …)`
        // hands a probing program when the shim is preloaded. (A test
        // executable does not export its symbols dynamically, so it is
        // called by name rather than looked up.)
        assert_eq!(
            unsafe { ah_stackable_hooks_absent_entry_point(0) },
            libc::ENOSYS
        );
        assert_eq!(
            unsafe { ah_stackable_hooks_absent_entry_point(1) },
            libc::ENOSYS,
            "the cached answer"
        );
    }

    #[test]
    fn real_exists_finds_what_the_c_library_defines_and_nothing_else() {
        let cache = AtomicU8::new(0);
        assert!(super::real_exists("execve\0", &cache));
        assert!(super::real_exists("execve\0", &cache), "cached");
        let cache = AtomicU8::new(0);
        assert!(!super::real_exists(
            "ah_stackable_hooks_no_such_function\0",
            &cache
        ));
        assert!(!super::real_exists(
            "ah_stackable_hooks_no_such_function\0",
            &cache
        ));
    }

    /// What a hook's registration constructor caches: the real function when
    /// the C library has it, the same address the first call would resolve;
    /// null when it does not, and then no `dlerror()` message is left behind
    /// for the program (DESIGN.md, Linux, item 2).
    #[test]
    fn preresolve_original_finds_the_real_function_and_leaves_no_dlerror() {
        let real = unsafe { super::preresolve_original("execve\0") };
        assert!(!real.is_null());
        assert_eq!(real, unsafe {
            super::resolve_original("execve\0", "", core::ptr::null())
        });

        unsafe { libc::dlerror() };
        let absent = unsafe { super::preresolve_original("ah_stackable_hooks_no_such_function\0") };
        assert!(absent.is_null());
        assert!(
            unsafe { libc::dlerror() }.is_null(),
            "the failed lookup's message was left for the program"
        );
    }
}
