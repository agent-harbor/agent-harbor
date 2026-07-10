// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};
use libc::{c_char, c_int};

#[cfg(target_pointer_width = "64")]
#[allow(deprecated)] // macOS system header defines mach_header_64; keep for ABI compatibility
type MachHeader = libc::mach_header_64;

#[cfg(target_pointer_width = "32")]
type MachHeader = libc::mach_header;

extern "C" {
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_header(index: u32) -> *const MachHeader;
    fn NSLookupSymbolInImage(
        image: *const MachHeader,
        symbol_name: *const c_char,
        options: u32,
    ) -> *mut c_void;
    fn NSAddressOfSymbol(symbol: *mut c_void) -> *mut c_void;
}

const NSLOOKUPSYMBOLINIMAGE_OPTION_BIND: u32 = 0x00000001;
const NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR: u32 = 0x00000008;

/// Returns true when debug logging is enabled via `STACKABLE_HOOKS_LOG=1`.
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
    static HOOK_DEPTH: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// Enable hooks to start intercepting function calls.
///
/// On macOS, hooks are automatically enabled during library initialization, but can
/// be manually controlled if needed. On Linux, hooks are always enabled.
///
/// # Example
///
/// ```rust
/// // Re-enable hooks after temporarily disabling them
/// stackable_hooks::enable_hooks();
/// ```
pub fn enable_hooks() {
    RUNTIME_READY.store(true, Ordering::Release);
}

/// Disable hooks to stop intercepting function calls.
///
/// When hooks are disabled, hooked functions will call the original system functions
/// directly without executing any hook logic. This can be useful for temporarily
/// bypassing all hooks in performance-critical sections or during cleanup.
///
/// # Example
///
/// ```rust
/// // Temporarily disable all hooks
/// stackable_hooks::disable_hooks();
/// // ... perform operations without hooks ...
/// stackable_hooks::enable_hooks();
/// ```
pub fn disable_hooks() {
    RUNTIME_READY.store(false, Ordering::Release);
}

pub fn hooks_enabled() -> bool {
    RUNTIME_READY.load(Ordering::Acquire)
}

/// Automatically enable hooks during library initialization.
///
/// This constructor runs alongside hook registration constructors. While the exact
/// order is undefined, this is safe because:
/// - Hook registration modifies the shared registry (thread-safe via mutex)
/// - The dispatcher reads from the registry on each call
/// - If a hook registers after enabling, it's still added to the registry and will
///   be called on subsequent function calls
///
/// The only minor edge case is if a hooked function is called during initialization
/// before all hooks have registered - those hooks will miss that specific call. This
/// is acceptable and would occur even with manual enabling.
#[ctor::ctor]
fn auto_enable_hooks() {
    enable_hooks();
}

#[repr(C)]
pub struct Interpose {
    pub replacement: *const (),
    pub replacee: *const (),
}

unsafe impl Sync for Interpose {}

#[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
core::arch::global_asm!(
    ".globl ___stackable_call_macos_variadic_open",
    ".p2align 2",
    "___stackable_call_macos_variadic_open:",
    "sub sp, sp, #32",
    "stp x29, x30, [sp, #16]",
    "add x29, sp, #16",
    "str x3, [sp]",
    "mov x8, x0",
    "mov x0, x1",
    "mov w1, w2",
    "blr x8",
    "ldp x29, x30, [sp, #16]",
    "add sp, sp, #32",
    "ret",
    ".globl ___stackable_call_macos_variadic_openat",
    ".p2align 2",
    "___stackable_call_macos_variadic_openat:",
    "sub sp, sp, #32",
    "stp x29, x30, [sp, #16]",
    "add x29, sp, #16",
    "str x4, [sp]",
    "mov x8, x0",
    "mov w0, w1",
    "mov x1, x2",
    "mov w2, w3",
    "blr x8",
    "ldp x29, x30, [sp, #16]",
    "add sp, sp, #32",
    "ret",
    ".globl ___stackable_call_macos_variadic_fcntl",
    ".p2align 2",
    "___stackable_call_macos_variadic_fcntl:",
    "sub sp, sp, #32",
    "stp x29, x30, [sp, #16]",
    "add x29, sp, #16",
    "str x3, [sp]",
    "mov x8, x0",
    "mov w0, w1",
    "mov w1, w2",
    "blr x8",
    "ldp x29, x30, [sp, #16]",
    "add sp, sp, #32",
    "ret",
);

#[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
unsafe extern "C" {
    fn __stackable_call_macos_variadic_open(
        real: *const c_void,
        path: *const c_char,
        flags: c_int,
        mode: c_int,
    ) -> c_int;

    fn __stackable_call_macos_variadic_openat(
        real: *const c_void,
        dirfd: c_int,
        path: *const c_char,
        flags: c_int,
        mode: c_int,
    ) -> c_int;

    fn __stackable_call_macos_variadic_fcntl(
        real: *const c_void,
        fd: c_int,
        cmd: c_int,
        arg: libc::c_ulong,
    ) -> c_int;
}

#[doc(hidden)]
#[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
pub unsafe fn call_macos_variadic_open(
    real: *const c_void,
    path: *const c_char,
    flags: c_int,
    mode: c_int,
) -> c_int {
    unsafe { __stackable_call_macos_variadic_open(real, path, flags, mode) }
}

#[doc(hidden)]
#[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
pub unsafe fn call_macos_variadic_openat(
    real: *const c_void,
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mode: c_int,
) -> c_int {
    unsafe { __stackable_call_macos_variadic_openat(real, dirfd, path, flags, mode) }
}

#[doc(hidden)]
#[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
pub unsafe fn call_macos_variadic_fcntl(
    real: *const c_void,
    fd: c_int,
    cmd: c_int,
    arg: libc::c_ulong,
) -> c_int {
    unsafe { __stackable_call_macos_variadic_fcntl(real, fd, cmd, arg) }
}

unsafe fn same_image(a: *const c_void, b: *const c_void) -> bool {
    let mut info_a = MaybeUninit::<libc::Dl_info>::uninit();
    if libc::dladdr(a, info_a.as_mut_ptr()) == 0 {
        return false;
    }
    let info_a = info_a.assume_init();
    let mut info_b = MaybeUninit::<libc::Dl_info>::uninit();
    if libc::dladdr(b, info_b.as_mut_ptr()) == 0 {
        return false;
    }
    let info_b = info_b.assume_init();
    info_a.dli_fbase == info_b.dli_fbase
}

unsafe fn resolve_by_scanning(mach_symbol: &'static str, dispatch: *const c_void) -> *const c_void {
    let count = _dyld_image_count();
    for i in 0..count {
        let header = _dyld_get_image_header(i);
        if header.is_null() {
            continue;
        }
        let symbol = NSLookupSymbolInImage(
            header,
            mach_symbol.as_ptr() as *const c_char,
            NSLOOKUPSYMBOLINIMAGE_OPTION_BIND | NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR,
        );
        if symbol.is_null() {
            continue;
        }
        let ptr = NSAddressOfSymbol(symbol);
        if !ptr.is_null() && !same_image(ptr, dispatch) {
            return ptr as *const c_void;
        }
    }
    core::ptr::null()
}

/// # Safety
/// Caller must ensure `dispatch` points to a valid trampoline inside the current image and that
/// the returned symbol address is used with the correct signature for `symbol`.
pub unsafe fn resolve_original(
    symbol: &'static str,
    mach_symbol: &'static str,
    dispatch: *const c_void,
) -> *const c_void {
    // Always use resolve_by_scanning to avoid issues with multiple libraries
    // interposing the same function
    let ptr = resolve_by_scanning(mach_symbol, dispatch);
    if ptr.is_null() {
        panic!(
            "stackable-hooks: unable to resolve original symbol {}",
            symbol.trim_end_matches('\0')
        );
    }
    ptr
}

/// # Safety
/// Caller must guarantee that `local` is a valid pointer to a symbol with the same signature as
/// `symbol`. Returned pointer must be used following the original symbol’s contract.
pub unsafe fn canonical_symbol<T>(symbol: &'static str, local: *mut T) -> *mut T {
    let ptr = libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr() as *const c_char);
    if ptr.is_null() { local } else { ptr as *mut T }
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

pub fn hooks_allowed() -> bool {
    HOOK_DEPTH.with(|cell| cell.get() == 0)
}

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

#[macro_export]
macro_rules! call_next {
    ($($args:expr ),* $(,)?) => {
        $crate::dyld_insert_libraries::with_reentrancy(|| unsafe {
            __stackable_call_next_fn!()(__stackable_current_self!(), $($args),*)
        })
    };
}

#[macro_export]
macro_rules! call_real {
    ($real_fn:ident $(, $args:expr )* $(,)?) => {
        $crate::__stackable_paste! {
            $crate::dyld_insert_libraries::with_reentrancy(|| unsafe {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                [<__stackable_call_real_ $real_fn>](shared, $($args),*)
            })
        }
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __stackable_macos_variadic_entry_shim {
    (open) => {
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        ::core::arch::global_asm!(
            ".globl ___stackable_variadic_dispatch_open",
            ".p2align 2",
            "___stackable_variadic_dispatch_open:",
            "ldr w2, [sp]",
            "b ___stackable_dispatch_open",
        );

        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        unsafe extern "C" {
            fn __stackable_variadic_dispatch_open();
        }
    };
    (open64) => {
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        ::core::arch::global_asm!(
            ".globl ___stackable_variadic_dispatch_open64",
            ".p2align 2",
            "___stackable_variadic_dispatch_open64:",
            "ldr w2, [sp]",
            "b ___stackable_dispatch_open64",
        );

        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        unsafe extern "C" {
            fn __stackable_variadic_dispatch_open64();
        }
    };
    (openat) => {
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        ::core::arch::global_asm!(
            ".globl ___stackable_variadic_dispatch_openat",
            ".p2align 2",
            "___stackable_variadic_dispatch_openat:",
            "ldr w3, [sp]",
            "b ___stackable_dispatch_openat",
        );

        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        unsafe extern "C" {
            fn __stackable_variadic_dispatch_openat();
        }
    };
    (openat64) => {
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        ::core::arch::global_asm!(
            ".globl ___stackable_variadic_dispatch_openat64",
            ".p2align 2",
            "___stackable_variadic_dispatch_openat64:",
            "ldr w3, [sp]",
            "b ___stackable_dispatch_openat64",
        );

        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        unsafe extern "C" {
            fn __stackable_variadic_dispatch_openat64();
        }
    };
    (fcntl) => {
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        ::core::arch::global_asm!(
            ".globl ___stackable_variadic_dispatch_fcntl",
            ".p2align 2",
            "___stackable_variadic_dispatch_fcntl:",
            "ldr x2, [sp]",
            "b ___stackable_dispatch_fcntl",
        );

        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        unsafe extern "C" {
            fn __stackable_variadic_dispatch_fcntl();
        }
    };
    ($real_fn:ident) => {};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __stackable_macos_interpose_replacement {
    (open, $dispatch:ident) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            __stackable_variadic_dispatch_open as *const ()
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $dispatch as *const ()
        }
    }};
    (open64, $dispatch:ident) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            __stackable_variadic_dispatch_open64 as *const ()
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $dispatch as *const ()
        }
    }};
    (openat, $dispatch:ident) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            __stackable_variadic_dispatch_openat as *const ()
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $dispatch as *const ()
        }
    }};
    (openat64, $dispatch:ident) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            __stackable_variadic_dispatch_openat64 as *const ()
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $dispatch as *const ()
        }
    }};
    (fcntl, $dispatch:ident) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            __stackable_variadic_dispatch_fcntl as *const ()
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $dispatch as *const ()
        }
    }};
    ($real_fn:ident, $dispatch:ident) => {
        $dispatch as *const ()
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __stackable_call_real_with_abi {
    (open, $real_fn:expr, $path:expr, $flags:expr, $mode:expr) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            $crate::dyld_insert_libraries::call_macos_variadic_open(
                $real_fn as *const ::core::ffi::c_void,
                $path,
                $flags as _,
                $mode as _,
            )
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $real_fn($path, $flags, $mode)
        }
    }};
    (open64, $real_fn:expr, $path:expr, $flags:expr, $mode:expr) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            $crate::dyld_insert_libraries::call_macos_variadic_open(
                $real_fn as *const ::core::ffi::c_void,
                $path,
                $flags as _,
                $mode as _,
            )
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $real_fn($path, $flags, $mode)
        }
    }};
    (openat, $real_fn:expr, $dirfd:expr, $path:expr, $flags:expr, $mode:expr) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            $crate::dyld_insert_libraries::call_macos_variadic_openat(
                $real_fn as *const ::core::ffi::c_void,
                $dirfd as _,
                $path,
                $flags as _,
                $mode as _,
            )
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $real_fn($dirfd, $path, $flags, $mode)
        }
    }};
    (openat64, $real_fn:expr, $dirfd:expr, $path:expr, $flags:expr, $mode:expr) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            $crate::dyld_insert_libraries::call_macos_variadic_openat(
                $real_fn as *const ::core::ffi::c_void,
                $dirfd as _,
                $path,
                $flags as _,
                $mode as _,
            )
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $real_fn($dirfd, $path, $flags, $mode)
        }
    }};
    (fcntl, $real_fn:expr, $fd:expr, $cmd:expr, $arg:expr) => {{
        #[cfg(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios")))]
        {
            $crate::dyld_insert_libraries::call_macos_variadic_fcntl(
                $real_fn as *const ::core::ffi::c_void,
                $fd as _,
                $cmd as _,
                $arg as _,
            )
        }
        #[cfg(not(all(target_arch = "aarch64", any(target_os = "macos", target_os = "ios"))))]
        {
            $real_fn($fd, $cmd, $arg)
        }
    }};
    ($real_fn_ident:ident, $real_fn:expr $(, $arg:expr)* $(,)?) => {
        $real_fn($($arg),*)
    };
}

#[macro_export]
macro_rules! hook {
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
        $crate::hook! { priority: $priority, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        $crate::hook! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> $r => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) => $hook_fn:ident $body:block) => {
        $crate::hook! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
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
            struct [<__StackableNode_ $real_fn>] {
                next: *mut [<__StackableNode_ $real_fn>],
                hook: [<__StackableHookFn_ $real_fn>],
                priority: i32,
            }

            #[allow(non_camel_case_types)]
            #[repr(C)]
            struct [<__StackableShared_ $real_fn>] {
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

            extern "C" {
                fn $real_fn($($v : $t),*) -> $r;
            }

            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_get_shared_ $real_fn>]() -> *mut [<__StackableShared_ $real_fn>] {
                static mut CACHED: *mut [<__StackableShared_ $real_fn>] = ::core::ptr::null_mut();
                if !CACHED.is_null() {
                    return CACHED;
                }
                let ptr = $crate::dyld_insert_libraries::canonical_symbol(
                    concat!("__STACKABLE_SHARED_", stringify!($real_fn), "\0"),
                    &mut [<__STACKABLE_SHARED_ $real_fn>] as *mut _,
                );
                CACHED = ptr;
                ptr
            }

            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_call_real_ $real_fn>](
                shared: *mut [<__StackableShared_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                if (*shared).real.is_null() {
                    (*shared).real = $crate::dyld_insert_libraries::resolve_original(
                        concat!(stringify!($real_fn), "\0"),
                        concat!("_", stringify!($real_fn), "\0"),
                        [<__stackable_dispatch_ $real_fn>] as *const () as *const ::core::ffi::c_void,
                    );
                    #[cfg(debug_assertions)]
                    if $crate::dyld_insert_libraries::debug_logging_enabled() {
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
                            (*shared).real as usize,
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
                $crate::__stackable_call_real_with_abi!($real_fn, real_fn, $($v),*)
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

            #[no_mangle]
            #[allow(unreachable_code)] // Required for hooks on diverging functions (e.g., exit -> !)
            #[allow(clippy::diverging_sub_expression)] // Required for hooks on diverging functions
            pub unsafe extern "C" fn [<__stackable_dispatch_ $real_fn>]($($v : $t),*) -> $r {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                if !$crate::dyld_insert_libraries::hooks_enabled() {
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
            pub unsafe extern "C" fn [<__stackable_call_next_ $real_fn>](
                node: *mut [<__StackableNode_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                if !$crate::dyld_insert_libraries::hooks_enabled() {
                    return [<__stackable_call_real_ $real_fn>](shared, $($v),*);
                }
                let next = if node.is_null() {
                    (*shared).head
                } else {
                    (*node).next
                };
                [<__stackable_call_chain_ $real_fn>](shared, next, $($v),*)
            }

            unsafe fn [<__stackable_register_node_ $real_fn _ $hook_fn>]() {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                let node = &mut [<__STACKABLE_NODE_ $real_fn _ $hook_fn>] as *mut _;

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
                        let shared = [<__stackable_get_shared_ $real_fn>]();
                        [<__stackable_call_real_ $real_fn>](shared, $($v),*)
                    }
                }
            }

            $crate::__stackable_macos_variadic_entry_shim!($real_fn);

            #[allow(non_upper_case_globals)]
            #[link_section="__DATA,__interpose"]
            #[used]
            static [<__STACKABLE_INTERPOSE_ $real_fn>]: $crate::dyld_insert_libraries::Interpose =
                $crate::dyld_insert_libraries::Interpose {
                    replacement: $crate::__stackable_macos_interpose_replacement!(
                        $real_fn,
                        [<__stackable_dispatch_ $real_fn>]
                    ),
                    replacee: $real_fn as *const (),
                };
        }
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
