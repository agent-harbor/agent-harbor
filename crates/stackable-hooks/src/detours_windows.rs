// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};

static RUNTIME_READY: AtomicBool = AtomicBool::new(false);

thread_local! {
    static HOOK_DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub fn enable_hooks() {
    RUNTIME_READY.store(true, Ordering::Release);
}

pub fn disable_hooks() {
    RUNTIME_READY.store(false, Ordering::Release);
}

pub fn hooks_enabled() -> bool {
    RUNTIME_READY.load(Ordering::Acquire)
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

/// Diagnostic probe used by `ensure_attached` when a Cygwin/MSYS2
/// fork-child PID mismatch triggers a re-attach.  Writes a short
/// marker file to the directory in `STACKABLE_HOOKS_FORK_PROBE_DIR`
/// (env var); silently noops when the env var is unset.  Used to
/// validate that the fork-aware re-attach path actually fired in a
/// given child process.
///
/// Uses raw Win32 (no `std::fs`) so we can be called from inside a
/// `#[ctor::ctor]` running early in `DLL_PROCESS_ATTACH` where heap
/// allocations may be racing with Cygwin's fork-restore copy.
pub fn write_fork_attach_probe(real_fn_name: &str, owner_pid: u32, current_pid: u32) {
    let Ok(dir) = std::env::var("STACKABLE_HOOKS_FORK_PROBE_DIR") else {
        return;
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const core::ffi::c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: usize,
        ) -> usize;
        fn WriteFile(
            hFile: usize,
            lpBuffer: *const u8,
            nNumberOfBytesToWrite: u32,
            lpNumberOfBytesWritten: *mut u32,
            lpOverlapped: *const core::ffi::c_void,
        ) -> i32;
        fn CloseHandle(hObject: usize) -> i32;
    }
    const GENERIC_WRITE: u32 = 0x40000000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const INVALID_HANDLE: usize = usize::MAX;
    let path = format!("{}\\fork_attach_{}_{}.txt", dir, current_pid, real_fn_name);
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            std::ptr::null(),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            0,
        )
    };
    if h == INVALID_HANDLE || h == 0 {
        return;
    }
    let body = format!(
        "real_fn={real_fn_name} owner_pid={owner_pid} current_pid={current_pid}\n"
    );
    let mut written: u32 = 0;
    unsafe {
        let _ = WriteFile(
            h,
            body.as_ptr(),
            body.len() as u32,
            &mut written,
            std::ptr::null(),
        );
        let _ = CloseHandle(h);
    }
}

/// # Safety
///
/// Windows backend currently keeps symbols per-module.
pub unsafe fn canonical_symbol<T>(_symbol: &'static str, local: *mut T) -> *mut T {
    local
}

#[macro_export]
macro_rules! call_next {
    ($($args:expr ),* $(,)?) => {
        $crate::detours_windows::with_reentrancy(|| unsafe {
            __stackable_call_next_fn!()(__stackable_current_self!(), $($args),*)
        })
    };
}

#[macro_export]
macro_rules! call_real {
    ($real_fn:ident $(, $args:expr )* $(,)?) => {
        $crate::__stackable_paste! {
            $crate::detours_windows::with_reentrancy(|| unsafe {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                [<__stackable_call_real_ $real_fn>](shared, $($args),*)
            })
        }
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
        $crate::hook! { priority: $priority, unsafe fn $real_fn ( $( $v : $t ),* ) -> () => $hook_fn $body }
    };

    (unsafe fn $real_fn:ident ( $( $v:ident : $t:ty ),* ) -> $r:ty => $hook_fn:ident $body:block) => {
        $crate::hook! { priority: 0, unsafe fn $real_fn ( $( $v : $t ),* ) -> $r => $hook_fn $body }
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

#[doc(hidden)]
#[macro_export]
macro_rules! __stackable_hook_impl {
    ($real_fn:ident, $hook_fn:ident, [ $( ($v:ident : $t:ty) ),* ], $r:ty, $priority:expr, $body:block) => {
        $crate::__stackable_paste! {
            type [<__StackableHookFn_ $real_fn>] =
                unsafe extern "C" fn(*mut [<__StackableNode_ $real_fn>], $($t),*) -> $r;
            type [<__StackableDynHookFn_ $real_fn>] =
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
                lock: ::std::sync::atomic::AtomicBool,
                head: *mut [<__StackableNode_ $real_fn>],
                real: *const ::core::ffi::c_void,
                attached: ::std::sync::atomic::AtomicBool,
                // PID that holds the current Detours attachment.  Set
                // by the first thread that completes `DetourAttach`.
                // Cygwin/MSYS2 `fork()` copies this whole struct into
                // the child (writable VM page), so a child sees
                // `attached: true` + the parent's PID.  We use the
                // mismatch (current PID != owner_pid) to detect "I'm a
                // fork child whose trampolines are not actually
                // installed in my kernel32/ntdll" and force a fresh
                // attach.  See the MCR Windows-CtMcr-Port spec section
                // MW55-ADVISORY for the architectural rationale.
                owner_pid: ::std::sync::atomic::AtomicU32,
            }

            impl [<__StackableShared_ $real_fn>] {
                const fn new() -> Self {
                    Self {
                        lock: ::std::sync::atomic::AtomicBool::new(false),
                        head: ::core::ptr::null_mut(),
                        real: ::core::ptr::null(),
                        attached: ::std::sync::atomic::AtomicBool::new(false),
                        owner_pid: ::std::sync::atomic::AtomicU32::new(0),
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

            // ABI: ``extern "system"`` on Windows resolves to
            // ``__stdcall`` on x86 (matching the calling convention
            // every kernel32 / ntdll / user32 export uses) and to the
            // unified Microsoft x64 calling convention on x86_64.
            // The previous ``extern "C"`` worked on x64 only because
            // x64 has a single ABI; on i686 it generated ``_Func``
            // (cdecl-decorated) link references to functions exported
            // as ``_Func@N`` (stdcall-decorated), so every Win32 hook
            // failed to link.  ``extern "system"`` is the
            // platform-correct choice for both architectures.
            //
            // CRT (msvcrt) hooks are cdecl on x86; in this codebase
            // they go through the separate ``attach_msvcrt_hooks``
            // path that uses Detours directly, NOT through this
            // macro, so the macro's ABI choice does not conflict with
            // them.
            unsafe extern "system" {
                fn $real_fn($($v : $t),*) -> $r;
            }

            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_get_shared_ $real_fn>]() -> *mut [<__StackableShared_ $real_fn>] {
                static mut CACHED: *mut [<__StackableShared_ $real_fn>] = ::core::ptr::null_mut();
                if !CACHED.is_null() {
                    return CACHED;
                }
                let ptr = $crate::detours_windows::canonical_symbol(
                    concat!("__STACKABLE_SHARED_", stringify!($real_fn), "\0"),
                    &mut [<__STACKABLE_SHARED_ $real_fn>] as *mut _,
                );
                CACHED = ptr;
                ptr
            }

            #[inline]
            unsafe fn [<__stackable_lock_ $real_fn>](shared: *mut [<__StackableShared_ $real_fn>]) {
                while (*shared).lock.compare_exchange(
                    false,
                    true,
                    ::std::sync::atomic::Ordering::Acquire,
                    ::std::sync::atomic::Ordering::Relaxed,
                ).is_err() {
                    ::std::hint::spin_loop();
                }
            }

            #[inline]
            unsafe fn [<__stackable_unlock_ $real_fn>](shared: *mut [<__StackableShared_ $real_fn>]) {
                (*shared).lock.store(false, ::std::sync::atomic::Ordering::Release);
            }

            unsafe fn [<__stackable_ensure_attached_ $real_fn>](shared: *mut [<__StackableShared_ $real_fn>]) {
                // Fork-aware attach: on Windows, Cygwin/MSYS2 `fork()`
                // copies the parent's writable VM (including this
                // `__StackableShared` struct) into the child.  The
                // child therefore sees `attached: true` + the parent's
                // PID — but the parent's Detours trampolines were
                // installed in the parent's kernel32/ntdll text
                // pages, which are NOT copied into the child by
                // Cygwin's fork-restore (read-only image pages stay
                // backed by the original section).  So the child has
                // a stale "I'm attached" flag but no actual hooks.
                //
                // Compare current PID against `owner_pid`: on mismatch
                // we are in a fork-child and must re-attach from
                // scratch.  Resetting `attached` to false before the
                // swap below makes the standard "first thread wins"
                // path do the actual DetourAttach.
                let current_pid = unsafe {
                    extern "system" {
                        fn GetCurrentProcessId() -> u32;
                    }
                    GetCurrentProcessId()
                };
                let owner = (*shared).owner_pid.load(::std::sync::atomic::Ordering::Acquire);
                if owner != current_pid {
                    // Fork-child or first-ever attach.  Drop stale
                    // attachment flag so the swap below sees `false`
                    // and one thread proceeds with DetourAttach.
                    (*shared).attached.store(false, ::std::sync::atomic::Ordering::Release);
                    (*shared).owner_pid.store(current_pid, ::std::sync::atomic::Ordering::Release);
                }
                if (*shared).attached.load(::std::sync::atomic::Ordering::Acquire) {
                    return;
                }
                let already = (*shared).attached.swap(true, ::std::sync::atomic::Ordering::AcqRel);
                if already {
                    return;
                }

                let mut target = $real_fn as *const () as *mut ::core::ffi::c_void;
                let current_thread = ::core::mem::transmute::<isize, _>(-2isize); // pseudo-handle
                let begin_rc = ::detours_rs::DetourTransactionBegin();
                if begin_rc != 0 {
                    panic!("stackable-hooks(detours): DetourTransactionBegin failed: {}", begin_rc);
                }
                let update_rc = ::detours_rs::DetourUpdateThread(current_thread);
                if update_rc != 0 {
                    let _ = ::detours_rs::DetourTransactionAbort();
                    panic!("stackable-hooks(detours): DetourUpdateThread failed: {}", update_rc);
                }
                let attach_rc = ::detours_rs::DetourAttach(
                    &mut target as *mut _ as *mut *mut ::core::ffi::c_void,
                    [<__stackable_dispatch_ $real_fn>] as *const () as *mut ::core::ffi::c_void,
                );
                if attach_rc != 0 {
                    let _ = ::detours_rs::DetourTransactionAbort();
                    panic!("stackable-hooks(detours): DetourAttach failed: {}", attach_rc);
                }
                let commit_rc = ::detours_rs::DetourTransactionCommit();
                if commit_rc != 0 {
                    let _ = ::detours_rs::DetourTransactionAbort();
                    panic!("stackable-hooks(detours): DetourTransactionCommit failed: {}", commit_rc);
                }
                (*shared).real = target;
            }

            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_call_real_ $real_fn>](
                shared: *mut [<__StackableShared_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                [<__stackable_ensure_attached_ $real_fn>](shared);
                let real_ptr = if (*shared).real.is_null() {
                    $real_fn as *const () as *const ::core::ffi::c_void
                } else {
                    (*shared).real
                };
                let real_fn: unsafe extern "C" fn($($t),*) -> $r =
                    ::core::mem::transmute(real_ptr);
                real_fn($($v),*)
            }

            #[allow(clippy::too_many_arguments)]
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
            pub unsafe extern "C" fn [<__stackable_dispatch_ $real_fn>]($($v : $t),*) -> $r {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                if !$crate::detours_windows::hooks_enabled() {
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
            #[no_mangle]
            pub unsafe extern "C" fn [<__stackable_call_next_ $real_fn>](
                node: *mut [<__StackableNode_ $real_fn>],
                $($v : $t),*
            ) -> $r {
                let shared = [<__stackable_get_shared_ $real_fn>]();
                if !$crate::detours_windows::hooks_enabled() {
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
                [<__stackable_ensure_attached_ $real_fn>](shared);
                [<__stackable_lock_ $real_fn>](shared);

                if (*shared).head.is_null() {
                    (*shared).head = node;
                } else {
                    let node_priority = (*node).priority;
                    if node_priority <= (*(*shared).head).priority {
                        (*node).next = (*shared).head;
                        (*shared).head = node;
                    } else {
                        let mut current = (*shared).head;
                        while !(*current).next.is_null() && (*(*current).next).priority < node_priority {
                            current = (*current).next;
                        }
                        (*node).next = (*current).next;
                        (*current).next = node;
                    }
                }

                [<__stackable_unlock_ $real_fn>](shared);
            }

            #[ctor::ctor]
            fn [<__stackable_register_ $real_fn _ $hook_fn>]() {
                unsafe {
                    [<__stackable_register_node_ $real_fn _ $hook_fn>]();
                }
            }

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
                [<__stackable_ensure_attached_ $real_fn>](shared);
                [<__stackable_lock_ $real_fn>](shared);

                if (*shared).head.is_null() {
                    (*shared).head = node;
                } else {
                    let node_priority = (*node).priority;
                    if node_priority <= (*(*shared).head).priority {
                        (*node).next = (*shared).head;
                        (*shared).head = node;
                    } else {
                        let mut current = (*shared).head;
                        while !(*current).next.is_null() && (*(*current).next).priority < node_priority {
                            current = (*current).next;
                        }
                        (*node).next = (*current).next;
                        (*current).next = node;
                    }
                }
                [<__stackable_unlock_ $real_fn>](shared);
                node
            }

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
