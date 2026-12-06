// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(non_snake_case)] // Allow FFI/macOS symbol-style names for interposed functions
#![allow(clippy::too_many_arguments)] // Many interposed libc symbols exceed clippy's arg threshold
#![allow(clippy::unnecessary_cast)] // Cross-platform casts: mode_t is u16 on macOS, u32 on Linux
#![allow(unused_doc_comments)] // Macro-generated hooks don't retain doc comments

use libc::c_int;
#[cfg(target_os = "macos")]
use libc::c_void;
#[cfg(any(target_os = "macos", test))]
use once_cell::sync::Lazy;
use once_cell::sync::OnceCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, OsStr};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_os = "macos")]
use core_foundation::{base::TCFType, declare_TCFType, impl_TCFType};
#[cfg(target_os = "macos")]
use scopeguard::guard;

// SSZ imports
use agentharborfs_client::{AgentHarborFsClient, AllowlistConfig, ClientConfig, ProcessConfig};
use ssz::{Decode, Encode};

// AgentHarborFS proto imports
use agentharborfs_proto::messages::{
    AclDeleteDefFileRequest, AclGetFdRequest, AclGetFileRequest, AclSetFdRequest,
    AclSetFileRequest, DirEntry, FgetxattrRequest, FlistxattrRequest, FremovexattrRequest,
    FsetxattrRequest, GetxattrRequest, ListxattrRequest, RemovexattrRequest, Request, Response,
    SetxattrRequest, StatData, StatfsData, TimespecData,
};

#[cfg(target_os = "macos")]
use agentharborfs_proto::messages::{
    ChflagsRequest, FchflagsRequest, FsEventBroadcastRequest, GetattrlistRequest,
    GetattrlistbulkRequest, LchflagsRequest, SetattrlistRequest, SynthesizedKevent,
    WatchRegisterFSEventsRequest,
};

use agentharborfs_proto::messages::{FsRequest, FsResponse};

#[cfg(target_os = "linux")]
use agentharborfs_proto::messages::{
    LgetxattrRequest, LlistxattrRequest, LremovexattrRequest, LsetxattrRequest,
};

// Error codes for interpose forwarding failures
#[allow(dead_code)]
const FORWARDING_UNAVAILABLE: u32 = 1;

const ENV_DAEMON_TIMEOUT_MS: &str = "AGENTHARBORFS_INTERPOSE_DAEMON_TIMEOUT_MS";
/// The session's branch directory on the daemon's branch view (store-backed
/// sessions); see `branch_view_path`.
const ENV_INTERPOSE_BRANCH_VIEW: &str = "AGENTHARBORFS_INTERPOSE_BRANCH_VIEW";

/// Whether a namespace operation (rename, unlink, mkdir, rmdir, link,
/// symlink) the daemon applied is repeated on the caller's path.
///
/// It is repeated only where the caller's path *is* the session's
/// path-mirrored upper: a scratch session whose sandbox bound that upper
/// (`AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT`) over the workspace, so the
/// workspace root and the upper are one directory. Everywhere else the
/// caller's path is the baseline, which an interposed process never changes
/// (`AgentHarborFS.md` § Interpose Mode: Critical Requirements, items 2 and
/// 3; `AgentHarborFS-Persistence.md` § The interpose transport, item 2):
///
/// - a store-backed session (a branch view): the core holds the branch and
///   the operation is applied once, by the core;
/// - a session with no branch view and no bind (an unprivileged container,
///   a launcher without the sandbox, macOS): the core applies it in the
///   branch, and repeating it would delete, move or create entries in the
///   host workspace.
///
/// Fail-safe: when either root is not declared, or cannot be examined on the
/// host, the bind is not proven and nothing is repeated.
fn mirror_to_host() -> bool {
    if std::env::var_os(ENV_INTERPOSE_BRANCH_VIEW).is_some() {
        return false;
    }
    let (Some(workspace), Some(upper)) = (
        std::env::var_os("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT"),
        std::env::var_os("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT"),
    ) else {
        return false;
    };
    workspace_is_bound_upper(
        interpose::native_dir_identity(Path::new(&workspace)),
        interpose::native_dir_identity(Path::new(&upper)),
    )
}

/// A directory's identity on the host: its device and inode.
type DirIdentity = (u64, u64);

/// Whether the workspace root and the path-mirrored upper are one directory
/// on the host (the upper bound over the workspace). Unknown identities
/// prove nothing, so they never count as a bind ([`mirror_to_host`]).
fn workspace_is_bound_upper(workspace: Option<DirIdentity>, upper: Option<DirIdentity>) -> bool {
    matches!((workspace, upper), (Some(w), Some(u)) if w == u)
}
const DEFAULT_DAEMON_WRITE_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_DAEMON_RESPONSE_TIMEOUT_MS: u64 = 10_000;

use std::os::unix::net::UnixStream;

/// Error type for interpose operations.
///
/// Distinguishes between different failure modes that require different handling strategies.
///
/// CRITICAL REQUIREMENT (from AgentHarborFS.md "Interpose Mode: Critical Requirements"):
/// The interpose shim must NOT fall back to real syscalls for path-based operations.
/// All path operations must be mediated by the daemon. If the daemon returns an error
/// or is unreachable, the shim must fail the operation with an appropriate errno.
///
/// The only exception is FD-based operations on inherited file descriptors (stdin/stdout/stderr
/// or FDs opened before the shim was loaded). These are not security-relevant since they
/// were already open before the sandbox started.
#[derive(Debug, Clone)]
enum InterposeError {
    /// Connection to daemon failed - fail with EIO (do NOT fallback for path operations)
    ConnectionFailed(String),
    /// Daemon returned an error - propagate to application with appropriate errno
    DaemonError(String),
    /// FD refers to an inherited/pre-existing file descriptor not managed by daemon.
    /// For FD-based operations ONLY, fallback is acceptable since these FDs existed
    /// before the sandbox and are not security-relevant.
    InheritedFd(String),
    /// Shim was never connected to a daemon (socket not configured).
    /// This is the "graceful degradation" case - fallback to native syscalls is expected.
    /// Per README: "If handshake fails [...], the shim degrades gracefully and allows
    /// the process to continue without interception."
    NeverConnected(String),
}

impl std::fmt::Display for InterposeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InterposeError::ConnectionFailed(msg) => write!(f, "connection failed: {}", msg),
            InterposeError::DaemonError(msg) => write!(f, "daemon error: {}", msg),
            InterposeError::InheritedFd(msg) => write!(f, "inherited fd: {}", msg),
            InterposeError::NeverConnected(msg) => write!(f, "never connected: {}", msg),
        }
    }
}

impl From<InterposeError> for String {
    fn from(e: InterposeError) -> Self {
        e.to_string()
    }
}

/// Check if a daemon error indicates an inherited/pre-existing file descriptor.
///
/// Inherited FDs are those that existed before the sandbox started:
/// - stdin/stdout/stderr (FDs 0, 1, 2)
/// - FDs opened before the shim was loaded
/// - FDs inherited from parent process
///
/// For FD-based operations on inherited FDs, fallback to the real syscall is acceptable
/// because these FDs are not security-relevant (they existed before sandboxing).
///
/// IMPORTANT: This function should ONLY be used for FD-based operations (fstat, read, write, etc.)
/// NOT for path-based operations (stat, lstat, open, etc.) which must NEVER fall back.
fn is_inherited_fd_error(error_msg: &str) -> bool {
    // FD-based "inherited" indicators - the FD was opened before the shim loaded
    error_msg.contains("bad file descriptor")
        // Directory handle created before shim loaded
        || error_msg.contains("readdir failed: InvalidArgument")
}

/// Classify a daemon error message into an InterposeError variant for FD-based operations.
///
/// This is ONLY for FD-based operations (fstat, fchmod, etc.) where the FD might be
/// an inherited one that the daemon doesn't know about.
///
/// CRITICAL: Do NOT use this for path-based operations. Path operations must always
/// propagate errors, never fall back.
fn classify_fd_error(error_msg: String) -> InterposeError {
    if is_inherited_fd_error(&error_msg) {
        InterposeError::InheritedFd(error_msg)
    } else {
        InterposeError::DaemonError(error_msg)
    }
}

/// Parse a daemon error message and return the appropriate errno.
///
/// This maps common daemon error messages to libc errno values so that
/// applications receive the correct error codes.
fn daemon_error_to_errno(error_msg: &str) -> c_int {
    // Match FsError display strings from the daemon (e.g. "stat failed: not found").
    // The daemon emits both lowercase phrasings ("stat failed: not found") and the
    // Rust enum's Debug form ("NotFound"); programs care a great deal about the
    // distinction between ENOENT and EIO (git treats one as "object doesn't exist
    // yet, continue" and the other as "transient I/O failure, abort the fetch"),
    // so leaking the unmapped EIO default surfaces as confusing "Input/output
    // error" failures in `git fetch` / `index-pack` workflows.
    if error_msg.contains("not found")
        || error_msg.contains("No such file or directory")
        || error_msg.contains("NotFound")
    {
        libc::ENOENT
    } else if error_msg.contains("bad file descriptor") || error_msg.contains("Bad file descriptor")
    {
        libc::EBADF
    } else if error_msg.contains("read-only filesystem")
        || error_msg.contains("Write operations not yet supported")
    {
        libc::EROFS
    } else if error_msg.contains("access denied")
        || error_msg.contains("AccessDenied")
        || error_msg.contains("path outside workspace")
        || error_msg.contains("PathOutsideWorkspace")
        || error_msg.contains("Permission denied")
    {
        libc::EACCES
    } else if error_msg.contains("operation not permitted")
        || error_msg.contains("OperationNotPermitted")
    {
        libc::EPERM
    } else if error_msg.contains("already exists")
        || error_msg.contains("AlreadyExists")
        || error_msg.contains("File exists")
    {
        libc::EEXIST
    } else if error_msg.contains("not a directory")
        || error_msg.contains("Not a directory")
        || error_msg.contains("NotADirectory")
    {
        libc::ENOTDIR
    } else if error_msg.contains("is a directory")
        || error_msg.contains("Is a directory")
        || error_msg.contains("IsADirectory")
    {
        libc::EISDIR
    } else if error_msg.contains("directory not empty") || error_msg.contains("NotEmpty") {
        libc::ENOTEMPTY
    } else if error_msg.contains("no space left") || error_msg.contains("File too large") {
        libc::ENOSPC
    } else if error_msg.contains("unsupported") {
        libc::ENOTSUP
    } else if error_msg.contains("not implemented") {
        libc::ENOSYS
    } else if error_msg.contains("invalid argument")
        || error_msg.contains("Invalid argument")
        || error_msg.contains("name not allowed")
        || error_msg.contains("InvalidArgument")
    {
        libc::EINVAL
    } else if error_msg.contains("too many open files") {
        libc::EMFILE
    } else if error_msg.contains("busy") {
        libc::EBUSY
    } else if error_msg.contains("File name too long")
        || error_msg.contains("name too long")
        || error_msg.contains("NameTooLong")
    {
        libc::ENAMETOOLONG
    } else if error_msg.contains("cross-device") || error_msg.contains("CrossDeviceLink") {
        libc::EXDEV
    } else if error_msg.contains("too many levels of symbolic links")
        || error_msg.contains("Too many levels of symbolic links")
        || error_msg.contains("TooManySymlinks")
    {
        libc::ELOOP
    } else {
        // Default to EIO for unknown errors
        libc::EIO
    }
}

/// Get errno portably across Unix platforms.
#[cfg(target_os = "macos")]
unsafe fn get_errno() -> c_int {
    unsafe { *libc::__error() }
}

#[cfg(target_os = "linux")]
unsafe fn get_errno() -> c_int {
    unsafe { *libc::__errno_location() }
}

/// Set errno portably across Unix platforms.
#[cfg(target_os = "macos")]
unsafe fn set_errno(val: c_int) {
    unsafe { *libc::__error() = val };
}

#[cfg(target_os = "linux")]
unsafe fn set_errno(val: c_int) {
    unsafe { *libc::__errno_location() = val };
}

/// Clear errno after a daemon-synthesized success.
///
/// Native syscalls are allowed to leave errno unchanged on success, but the
/// shim can perform many failed daemon probes before a later successful virtual
/// lookup. Clearing here prevents that internal search state from leaking to
/// callers that observe errno after the interposed operation reports success.
unsafe fn clear_errno_after_interpose_success() {
    unsafe { set_errno(0) };
}

/// Return the errno for invalid path arguments that libc rejects before filesystem lookup.
///
/// POSIX path-based operations treat an empty pathname as no pathname, so the shim must
/// preserve that result locally instead of forwarding it to AgentHarborFS as the workspace root.
/// Reference: https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html
fn invalid_path_argument_errno(path: &CStr) -> Option<c_int> {
    if path.to_bytes().is_empty() {
        Some(libc::ENOENT)
    } else {
        None
    }
}

fn fstatat_allows_empty_path(flags: c_int) -> bool {
    #[cfg(target_os = "linux")]
    {
        flags & libc::AT_EMPTY_PATH != 0
    }

    #[cfg(not(target_os = "linux"))]
    {
        let _ = flags;
        false
    }
}

// ===========================================================================
// macOS-only: CoreFoundation, FSEvents, kqueue types, constants, and structs
// ===========================================================================
#[cfg(target_os = "macos")]
mod macos_cf {
    #![allow(non_snake_case)]
    #![allow(non_upper_case_globals)]
    #![allow(non_camel_case_types)]
    #![allow(dead_code)]

    // FSEvents type definitions (CoreFoundation types)
    pub type CFAllocatorRef = *mut libc::c_void;
    pub type CFArrayRef = *mut libc::c_void;
    pub type CFTimeInterval = f64;
    pub type FSEventStreamEventFlags = u32;
    pub type FSEventStreamRef = *mut libc::c_void;

    // FSEvents flag constants
    pub const kFSEventStreamEventFlagItemCreated: FSEventStreamEventFlags = 0x00000100;
    pub const kFSEventStreamEventFlagItemRemoved: FSEventStreamEventFlags = 0x00000200;
    pub const kFSEventStreamEventFlagItemModified: FSEventStreamEventFlags = 0x00001000;
    pub const kFSEventStreamEventFlagItemRenamed: FSEventStreamEventFlags = 0x00000800;
    pub const kFSEventStreamEventFlagItemIsFile: FSEventStreamEventFlags = 0x00010000;
    pub const kFSEventStreamEventFlagItemIsDir: FSEventStreamEventFlags = 0x00020000;

    pub type FSEventStreamCallback = extern "C" fn(
        stream_ref: FSEventStreamRef,
        client_callback_info: *mut libc::c_void,
        num_events: libc::size_t,
        event_paths: *mut libc::c_void, // CFArrayRef
        event_flags: *const FSEventStreamEventFlags,
        event_ids: *const u64,
    );
    #[repr(C)]
    pub struct FSEventStreamContext {
        pub version: CFIndex,
        pub info: *mut libc::c_void,
        pub retain: Option<extern "C" fn(info: *const libc::c_void) -> *const libc::c_void>,
        pub release: Option<extern "C" fn(info: *const libc::c_void)>,
        pub copy_description: Option<extern "C" fn(info: *const libc::c_void) -> CFStringRef>,
    }
    pub type CFStringRef = *mut libc::c_void;
    pub type CFMessagePortRef = *mut libc::c_void;
    pub type CFRunLoopRef = *mut libc::c_void;
    pub type CFRunLoopSourceRef = *mut libc::c_void;
    pub type CFDataRef = *mut libc::c_void;
    pub type CFIndex = isize;
    pub type SInt32 = i32;
    pub type Boolean = u8;
    pub type dev_t = u32; // macOS style typedef

    // kqueue/kevent types and constants
    pub type KeventStruct = libc::kevent;
    pub const EVFILT_VNODE: i16 = -4; // vnode events
    pub const EVFILT_USER: i16 = -5; // user events
    pub const EV_ADD: u16 = 0x0001; // add event to kq (implies enable)
    pub const EV_DELETE: u16 = 0x0002; // delete event from kq
    pub const EV_ENABLE: u16 = 0x0004; // enable event
    pub const EV_CLEAR: u16 = 0x0020; // disable event after reporting
    pub const NOTE_TRIGGER: u32 = 0x01000000; // trigger the event

    pub const KCFSTRINGENCODING_UTF8: u32 = 0x0800_0100;

    pub type CFMessagePortCallBack = extern "C" fn(
        local: CFMessagePortRef,
        msgid: SInt32,
        data: CFDataRef,
        info: *mut std::ffi::c_void,
    ) -> CFDataRef;

    #[repr(C)]
    pub struct CFMessagePortContext {
        pub version: CFIndex,
        pub info: *mut std::ffi::c_void,
        pub retain: Option<extern "C" fn(info: *const std::ffi::c_void) -> *const std::ffi::c_void>,
        pub release: Option<extern "C" fn(info: *const std::ffi::c_void)>,
        pub copy_description: Option<extern "C" fn(info: *const std::ffi::c_void) -> CFStringRef>,
    }
}

#[cfg(target_os = "macos")]
use macos_cf::*;

// Wrapper types for thread-safe CF objects — macOS only
#[cfg(target_os = "macos")]
#[allow(dead_code)]
struct CFMessagePortWrapper(CFMessagePortRef);
#[cfg(target_os = "macos")]
#[allow(dead_code)]
struct CFRunLoopSourceWrapper(CFRunLoopSourceRef);
#[cfg(target_os = "macos")]
#[derive(Hash, Eq, PartialEq)]
struct CFRunLoopSourceKey(CFRunLoopRef, CFStringRef);

// RAII wrapper for CFMessagePort with proper invalidation and release
#[cfg(target_os = "macos")]
#[inline]
fn cf_message_port_get_type_id() -> usize {
    unsafe { CFMessagePortGetTypeID() as usize }
}

#[cfg(target_os = "macos")]
declare_TCFType!(CFMessagePort, CFMessagePortRef);
#[cfg(target_os = "macos")]
impl_TCFType!(CFMessagePort, CFMessagePortRef, cf_message_port_get_type_id);

// RAII wrapper for CF objects with release capability (like auto_ptr.release())
#[cfg(target_os = "macos")]
struct OwnedCFRef {
    ptr: Option<*mut libc::c_void>,
}

#[cfg(target_os = "macos")]
impl OwnedCFRef {
    fn new(ptr: *mut libc::c_void) -> Self {
        Self { ptr: Some(ptr) }
    }

    // Transfer ownership out (like auto_ptr.release())
    #[allow(dead_code)]
    fn release(mut self) -> *mut libc::c_void {
        self.ptr.take().expect("CF object already released")
    }
}

#[cfg(target_os = "macos")]
impl Drop for OwnedCFRef {
    fn drop(&mut self) {
        if let Some(ptr) = self.ptr {
            unsafe { CFRelease(ptr) };
        }
    }
}

#[cfg(target_os = "macos")]
unsafe impl Send for OwnedCFRef {}
#[cfg(target_os = "macos")]
unsafe impl Sync for OwnedCFRef {}

// RAII wrapper for CFString
#[cfg(target_os = "macos")]
struct OwnedCFString(CFStringRef);

#[cfg(target_os = "macos")]
impl OwnedCFString {
    fn new(ptr: CFStringRef) -> Self {
        Self(ptr)
    }

    fn as_cf_string_ref(&self) -> CFStringRef {
        self.0
    }
}

#[cfg(target_os = "macos")]
impl Drop for OwnedCFString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

#[cfg(target_os = "macos")]
unsafe impl Send for OwnedCFString {}
#[cfg(target_os = "macos")]
unsafe impl Sync for OwnedCFString {}

// Outer wrapper that ensures invalidation happens before CFRelease
#[cfg(target_os = "macos")]
struct OwnedMessagePort {
    inner: CFMessagePort,
}

#[cfg(target_os = "macos")]
impl OwnedMessagePort {
    fn new(port: CFMessagePortRef) -> Self {
        Self {
            inner: unsafe { CFMessagePort::wrap_under_create_rule(port) },
        }
    }
}

// CF objects are thread-safe according to Apple's documentation
#[cfg(target_os = "macos")]
unsafe impl Send for OwnedMessagePort {}
#[cfg(target_os = "macos")]
unsafe impl Sync for OwnedMessagePort {}

#[cfg(target_os = "macos")]
impl Drop for OwnedMessagePort {
    fn drop(&mut self) {
        unsafe { CFMessagePortInvalidate(self.inner.as_concrete_TypeRef()) };
        // inner drops automatically and calls CFRelease
    }
}

// CF objects are thread-safe according to Apple's documentation
#[cfg(target_os = "macos")]
unsafe impl Send for CFMessagePortWrapper {}
#[cfg(target_os = "macos")]
unsafe impl Sync for CFMessagePortWrapper {}
#[cfg(target_os = "macos")]
unsafe impl Send for CFRunLoopSourceWrapper {}
#[cfg(target_os = "macos")]
unsafe impl Sync for CFRunLoopSourceWrapper {}
#[cfg(target_os = "macos")]
unsafe impl Send for CFRunLoopSourceKey {}
#[cfg(target_os = "macos")]
unsafe impl Sync for CFRunLoopSourceKey {}

// CoreFoundation extern declarations for CFMessagePort
#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;

    fn CFMessagePortCreateRunLoopSource(
        allocator: CFAllocatorRef,
        port: CFMessagePortRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;

    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFMessagePortInvalidate(port: CFMessagePortRef);
    fn CFMessagePortGetTypeID() -> u64;
    fn CFRelease(cf: *mut std::ffi::c_void);
    fn CFRetain(cf: *const std::ffi::c_void) -> *mut std::ffi::c_void;
    fn CFStringCreateWithCString(
        alloc: CFAllocatorRef,
        c_str: *const std::ffi::c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFArrayCreate(
        allocator: CFAllocatorRef,
        values: *const *const libc::c_void,
        num_values: CFIndex,
        callbacks: *const libc::c_void,
    ) -> CFArrayRef;

    fn CFMessagePortCreateLocal(
        allocator: CFAllocatorRef,
        name: CFStringRef,
        callout: CFMessagePortCallBack,
        context: *const CFMessagePortContext,
        should_free_info: *mut Boolean,
    ) -> CFMessagePortRef;

    // CFArray functions for extracting paths
    fn CFArrayGetCount(array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, idx: CFIndex) -> *const std::ffi::c_void;

    // Property list functions
    fn CFPropertyListCreateWithData(
        allocator: CFAllocatorRef,
        data: CFDataRef,
        options: u64,
        format: *mut u32,
        error: *mut *mut std::ffi::c_void,
    ) -> *mut std::ffi::c_void;

    // CFDictionary functions
    fn CFDictionaryGetValue(
        dict: *const std::ffi::c_void,
        key: *const std::ffi::c_void,
    ) -> *const std::ffi::c_void;

    // CFNumber functions
    fn CFNumberGetValue(
        number: *const std::ffi::c_void,
        the_type: u64,
        value_ptr: *mut std::ffi::c_void,
    ) -> Boolean;

    // CFType functions for type checking
    fn CFGetTypeID(cf: *const std::ffi::c_void) -> u64;
    fn CFDictionaryGetTypeID() -> u64;
    fn CFArrayGetTypeID() -> u64;
    fn CFStringGetTypeID() -> u64;
    fn CFNumberGetTypeID() -> u64;

    // CFString functions for converting to C string
    fn CFStringGetCStringPtr(cf_str: CFStringRef, encoding: u32) -> *const std::ffi::c_char;
    fn CFStringGetLength(cf_str: CFStringRef) -> CFIndex;
    fn CFStringGetCString(
        cf_str: CFStringRef,
        buffer: *mut std::ffi::c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> bool;
}

/// Wrapper for storing original FSEvents callback information
#[cfg(target_os = "macos")]
struct FSEventsCallbackInfo {
    original_callback: FSEventStreamCallback,
    original_context: usize, // Store context as usize to avoid Send/Sync issues
    stream_id: u64,
}

/// Global storage for FSEvents callback information, keyed by stream reference
#[cfg(target_os = "macos")]
static FSEVENTS_CALLBACKS: Lazy<Mutex<HashMap<usize, FSEventsCallbackInfo>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Counter for generating unique FSEvents stream IDs
#[cfg(target_os = "macos")]
static FSEVENTS_STREAM_ID_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Flag to track whether the shim was ever successfully connected to a daemon.
/// This distinguishes between "never connected" (should fall back to native syscalls)
/// and "was connected but connection lost" (should fail with EIO for security).
/// Default is `false` - set to `true` only after successful handshake.
static EVER_CONNECTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// PID that owns the current `STREAM` connection.
///
/// After `fork(2)`, the child process inherits the parent's open file
/// descriptors — including the daemon socket — but multiple processes
/// sharing a single unix-stream socket interleave their request/response
/// frames and corrupt the protocol (the symptom is `EPIPE`/`Broken pipe`
/// once the daemon detects an unparseable frame and closes the
/// connection).  We store the PID alongside the stream and force a
/// reconnect when the current process discovers it no longer matches —
/// this gives each forked child its own private socket.
static LAST_STREAM_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CONTROL_STREAM_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
const ERR_RECONNECT_IN_PROGRESS: &str = "agentharborfs reconnect in progress";

thread_local! {
    static RECONNECT_IN_PROGRESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn set_control_stream_fd_for_test(fd: c_int) {
    CONTROL_STREAM_FD.store(fd, std::sync::atomic::Ordering::SeqCst);
}

const LOG_PREFIX: &str = "[agentharborfs-interpose]";
const ENV_ENABLED: &str = "AGENTHARBORFS_INTERPOSE_ENABLED";
const ENV_SOCKET: &str = "AGENTHARBORFS_INTERPOSE_SOCKET";
const ENV_ALLOWLIST: &str = "AGENTHARBORFS_INTERPOSE_ALLOWLIST";
const ENV_FAIL_FAST: &str = "AGENTHARBORFS_INTERPOSE_FAIL_FAST";
const ENV_BRANCH_ID: &str = "AGENTHARBORFS_BRANCH_ID";
/// FD-less *remote* interpose mode (SSH-Remote-Sessions M2).  When set to
/// `1`, the shim never asks the daemon for an OS file descriptor over
/// SCM_RIGHTS (which cannot cross an SSH stream-forward).  Instead every
/// file open requests an opaque handle id via `FsRequest::{Open,Create}`
/// and all subsequent `read/pread/write/pwrite/lseek/close` on that handle
/// are forwarded as `FsRequest::{Read,Write,Close}`.  Metadata ops
/// (stat/lstat/readlink/dir enumeration/xattrs) keep their existing FD-less
/// path-based round-trips.
const ENV_REMOTE: &str = "AGENTHARBORFS_INTERPOSE_REMOTE";
const DEFAULT_BANNER: &str = "AgentHarborFS interpose shim loaded";

/// Check if the socket environment variable is configured.
/// Returns true if AGENTHARBORFS_INTERPOSE_SOCKET is set (even if connection failed).
/// When socket is configured, we should NOT fall back to native syscalls on errors.
/// Graceful fallback is only allowed when socket is NOT configured at all.
fn is_socket_configured() -> bool {
    std::env::var_os(ENV_SOCKET).is_some()
}

/// Returns true when the shim is running in FD-less *remote* mode
/// (`AGENTHARBORFS_INTERPOSE_REMOTE=1`, SSH-Remote-Sessions M2).  In this mode
/// there is no local AgentHarborFS mount to fall back to, so the shim routes
/// file I/O to the daemon's handle-based `FsRequest` verbs and never uses
/// SCM_RIGHTS fd-passing.  Cached on first read since the env var is fixed
/// for the process lifetime.
fn remote_mode_enabled() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static CACHE: AtomicU8 = AtomicU8::new(0); // 0 = unknown, 1 = off, 2 = on
    match CACHE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var_os(ENV_REMOTE).map(|v| v == "1").unwrap_or(false);
            CACHE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

/// A daemon-side filesystem handle that the shim tracks behind a local
/// placeholder fd in remote mode.  `handle` is the opaque `FsCore` handle
/// id returned by `FsRequest::{Open,Create}`; `offset` is the shim-side
/// file position used to translate the seekable `read`/`write`/`lseek`
/// POSIX API onto the daemon's positional `FsRequest::{Read,Write}` verbs.
#[derive(Clone, Debug)]
struct RemoteHandle {
    handle: u64,
    offset: u64,
    /// Daemon path this handle was opened against, used to resolve
    /// `lseek(SEEK_END)` via a `FsRequest::GetAttr` length query.
    path: String,
}

/// Map of local placeholder fd → remote daemon handle (SSH-Remote-Sessions
/// M2).  In remote mode every successful open allocates an anonymous
/// `memfd` purely to mint a unique, kernel-valid fd number to hand back to
/// the caller; the real file lives in the remote `FsCore` behind
/// `RemoteHandle::handle`.  read/pread/write/pwrite/lseek/close consult
/// this map to decide whether to forward to the daemon or pass through.
static REMOTE_HANDLE_MAP: std::sync::LazyLock<Mutex<HashMap<c_int, RemoteHandle>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// The kernel's working directory of this process, by the raw `getcwd`
/// syscall (the libc function is hooked).
#[cfg(target_os = "linux")]
fn kernel_cwd() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0u8; 4096];
    // SAFETY: the kernel writes at most `buf.len()` bytes, NUL-terminated.
    let n = unsafe { libc::syscall(libc::SYS_getcwd, buf.as_mut_ptr(), buf.len()) };
    if n <= 0 {
        return None;
    }
    let text = CStr::from_bytes_until_nul(&buf).ok()?;
    let path = PathBuf::from(std::ffi::OsStr::from_bytes(text.to_bytes()));
    path.is_absolute().then_some(path)
}

#[cfg(not(target_os = "linux"))]
fn kernel_cwd() -> Option<PathBuf> {
    None
}

/// Per-process directory file descriptor mapping
#[derive(Clone, Debug)]
struct DirfdMapping {
    /// Current working directory for AT_FDCWD resolution
    cwd: PathBuf,
    /// File descriptor to path mappings
    fd_paths: HashMap<RawFd, PathBuf>,
}

impl DirfdMapping {
    fn new() -> Self {
        // Do not call `std::env::current_dir()` here. On macOS it can call
        // back into `lstat` while the dirfd mapping mutex is held, re-entering
        // this shim and deadlocking during ordinary cleanup paths such as
        // `close(2)` at process exit. The launcher sets PWD to the sandbox
        // working directory; fall back to "/" if a caller supplied a relative
        // or missing value.
        //
        // The mapping can be created before this process's environment is
        // readable (a hook reached from the loader's own initialization), so
        // a missing PWD falls back to the kernel's cwd, read with the raw
        // syscall on Linux (no libc wrapper, so no hook re-entry). Without
        // it every relative path of a process started in the workspace
        // resolved against "/" (`open("f")` became `/f`, outside the
        // workspace).
        let cwd = std::env::var_os("PWD")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(kernel_cwd)
            .unwrap_or_else(|| PathBuf::from("/"));
        Self {
            cwd,
            fd_paths: HashMap::new(),
        }
    }

    /// Get the path for a directory file descriptor
    fn get_path(&self, dirfd: RawFd) -> Option<&PathBuf> {
        self.fd_paths.get(&dirfd)
    }

    /// Set the path for a directory file descriptor
    fn set_path(&mut self, dirfd: RawFd, path: PathBuf) {
        self.fd_paths.insert(dirfd, path);
    }

    /// Remove a directory file descriptor mapping
    fn remove_path(&mut self, dirfd: RawFd) {
        self.fd_paths.remove(&dirfd);
    }

    /// Update current working directory
    fn set_cwd(&mut self, cwd: PathBuf) {
        self.cwd = cwd;
    }

    /// Duplicate file descriptor mapping
    fn dup_fd(&mut self, old_fd: RawFd, new_fd: RawFd) {
        if let Some(path) = self.fd_paths.get(&old_fd).cloned() {
            self.fd_paths.insert(new_fd, path);
        } else {
            self.fd_paths.remove(&new_fd);
        }
    }
}

/// Generate a random doorbell ident for kqueue
#[cfg(target_os = "macos")]
fn generate_doorbell_ident() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    // Use current time as randomness source (good enough for this use case)
    // Reserve high bits to avoid collision with app's ident space
    let timestamp =
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u32;
    0xAFFE00000000u64 | (timestamp as u64)
}

/// Translate FSEvents paths from overlay to backstore paths
#[cfg(target_os = "macos")]
#[allow(dead_code)]
fn translate_fsevent_paths(_paths_to_watch: CFArrayRef) -> Result<Vec<Vec<u8>>, String> {
    // TODO: Implement CoreFoundation array manipulation to extract paths from CFArray
    // For now, we can't extract the paths from the CFArray, but we can at least
    // attempt to send a translation request with empty paths to test the protocol
    // and log that translation would be needed.

    // In a full implementation, we would:
    // 1. Extract CFString objects from the CFArray
    // 2. Convert them to Rust strings
    // 3. Check if they are overlay paths (start with the mount point)
    // 4. Send FSEventsTranslatePaths request to AgentHarborFS
    // 5. Get back translated paths
    // 6. Return them for creating a new CFArray

    // For now, just return empty vec to indicate "no translation needed"
    // but log that we would translate if we could extract the paths
    log_message("FSEvents path translation: CoreFoundation array extraction not implemented yet");
    Ok(Vec::new())
}

/// Replacement FSEvents callback that intercepts and modifies events
#[cfg(target_os = "macos")]
extern "C" fn fsevents_replacement_callback(
    stream_ref: FSEventStreamRef,
    _client_callback_info: *mut libc::c_void,
    num_events: libc::size_t,
    event_paths: CFArrayRef,
    event_flags: *const FSEventStreamEventFlags,
    event_ids: *const u64,
) {
    // Get the original callback information
    let stream_key = stream_ref as usize;
    let callbacks = FSEVENTS_CALLBACKS.lock().unwrap();

    if let Some(callback_info) = callbacks.get(&stream_key) {
        log_message(&format!(
            "FSEvents replacement callback: intercepting {} events for stream {:p} (id={})",
            num_events, stream_ref, callback_info.stream_id
        ));

        // Get any queued AgentHarborFS events for this stream
        let queued_broadcasts = drain_fsevents_broadcasts(callback_info.stream_id);

        if !queued_broadcasts.is_empty() {
            log_message(&format!(
                "FSEvents: injecting {} queued AgentHarborFS events for stream {}",
                queued_broadcasts.len(),
                callback_info.stream_id
            ));

            // Create synthetic FSEvents data from queued broadcasts
            let mut synthetic_paths: Vec<OwnedCFString> = Vec::new();
            let mut synthetic_flags = Vec::new();
            let mut synthetic_event_ids = Vec::new();

            for broadcast in &queued_broadcasts {
                // Convert path to CFString
                let path_str = String::from_utf8_lossy(&broadcast.path);
                let cf_path = unsafe {
                    CFStringCreateWithCString(
                        kCFAllocatorDefault,
                        path_str.as_ptr() as *const libc::c_char,
                        0x08000100,
                    )
                };
                synthetic_paths.push(OwnedCFString::new(cf_path));

                // Convert event kind to FSEvents flags
                let flags = match broadcast.event_kind {
                    0 => kFSEventStreamEventFlagItemCreated,  // Created
                    1 => kFSEventStreamEventFlagItemRemoved,  // Removed
                    2 => kFSEventStreamEventFlagItemModified, // Modified
                    3 => kFSEventStreamEventFlagItemRenamed,  // Renamed
                    _ => kFSEventStreamEventFlagItemModified, // Default to modified
                };

                // For renames, we might need to handle both paths
                if broadcast.event_kind == 3 {
                    // Renamed
                    if let Some(aux_path) = &broadcast.aux_path {
                        let aux_path_str = String::from_utf8_lossy(aux_path);
                        let cf_aux_path = unsafe {
                            CFStringCreateWithCString(
                                kCFAllocatorDefault,
                                aux_path_str.as_ptr() as *const libc::c_char,
                                0x08000100,
                            )
                        };
                        synthetic_paths.push(OwnedCFString::new(cf_aux_path));
                        synthetic_flags.push(flags);
                        synthetic_event_ids.push(broadcast.seqno);
                    }
                }

                synthetic_flags.push(flags);
                synthetic_event_ids.push(broadcast.seqno);
            }

            // Create CFArray from synthetic paths
            let cf_paths_array_wrapper = if !synthetic_paths.is_empty() {
                // Extract raw pointers for CFArray creation
                let path_ptrs: Vec<CFStringRef> =
                    synthetic_paths.iter().map(|owned| owned.as_cf_string_ref()).collect();

                let array = unsafe {
                    CFArrayCreate(
                        kCFAllocatorDefault,
                        path_ptrs.as_ptr() as *const *const libc::c_void,
                        path_ptrs.len() as CFIndex,
                        std::ptr::null(),
                    )
                };
                Some(OwnedCFRef::new(array))
            } else {
                None
            };

            // Call original callback with synthetic events
            if !synthetic_paths.is_empty() && cf_paths_array_wrapper.is_some() {
                if let Some(wrapper) = cf_paths_array_wrapper.as_ref() {
                    let cf_paths_array = wrapper.ptr.unwrap() as CFArrayRef;
                    (callback_info.original_callback)(
                        stream_ref,
                        callback_info.original_context as *mut libc::c_void,
                        synthetic_paths.len(),
                        cf_paths_array,
                        synthetic_flags.as_ptr(),
                        synthetic_event_ids.as_ptr(),
                    );
                }
            }

            // CFString objects and CFArray will be cleaned up automatically by RAII
        }

        // TODO: Implement event filtering based on AgentHarborFS overlay state
        // - Check paths against whiteouts
        // - Translate backstore paths to overlay paths

        // Forward the original events to the real callback
        (callback_info.original_callback)(
            stream_ref,
            callback_info.original_context as *mut libc::c_void,
            num_events,
            event_paths,
            event_flags,
            event_ids,
        );
    } else {
        log_message(&format!(
            "FSEvents replacement callback: no callback info found for stream {:p}",
            stream_ref
        ));
    }
}

/// Queue an FSEvents broadcast for injection into the callback
#[cfg(target_os = "macos")]
#[allow(dead_code)]
fn queue_fsevents_broadcast(stream_id: u64, broadcast: FsEventBroadcastRequest) {
    let mut queue = FSEVENTS_QUEUE.lock().unwrap();
    queue.entry(stream_id).or_default().push(broadcast);
}

/// Get and clear queued FSEvents broadcasts for a stream
#[cfg(target_os = "macos")]
fn drain_fsevents_broadcasts(stream_id: u64) -> Vec<FsEventBroadcastRequest> {
    let mut queue = FSEVENTS_QUEUE.lock().unwrap();
    queue.remove(&stream_id).unwrap_or_default()
}

/// CFMessagePort callback for receiving FSEvents batches from daemon
#[cfg(target_os = "macos")]
extern "C" fn fsevents_message_port_callback(
    _local: CFMessagePortRef,
    msgid: SInt32,
    data: CFDataRef,
    _info: *mut c_void,
) -> CFDataRef {
    // Catch panics to prevent unwinds crossing FFI boundaries
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fsevents_message_port_callback_impl(_local, msgid, data, _info)
    })) {
        Ok(result) => result,
        Err(_) => {
            log_message("FSEvents port callback panicked, returning null");
            std::ptr::null_mut()
        }
    }
}

/// Implementation of the message port callback with RAII cleanup
#[cfg(target_os = "macos")]
fn fsevents_message_port_callback_impl(
    _local: CFMessagePortRef,
    msgid: SInt32,
    data: CFDataRef,
    _info: *mut c_void,
) -> CFDataRef {
    // We only handle our specific message ID
    const AGENTHARBORFS_MSG_FSEVENTS_BATCH: SInt32 = 0x1001;
    if msgid != AGENTHARBORFS_MSG_FSEVENTS_BATCH {
        log_message(&format!("FSEvents port received unknown msgid: {}", msgid));
        return std::ptr::null_mut();
    }

    if data.is_null() {
        log_message("FSEvents port received null data");
        return std::ptr::null_mut();
    }

    // Deserialize binary property list
    unsafe {
        let mut format_out: u32 = 0;
        let mut error: *mut std::ffi::c_void = std::ptr::null_mut();

        let plist_raw = CFPropertyListCreateWithData(
            kCFAllocatorDefault,
            data,
            0, // options
            &mut format_out,
            &mut error,
        );

        if !error.is_null() {
            // error will be cleaned up by RAII
            let _error = OwnedCFRef::new(error);
            log_message("FSEvents port: failed to deserialize property list");
            return std::ptr::null_mut();
        }

        if plist_raw.is_null() {
            log_message("FSEvents port: property list deserialization returned null");
            return std::ptr::null_mut();
        }

        // Wrap plist in RAII wrapper
        let _plist = OwnedCFRef::new(plist_raw);

        // Validate it's a dictionary
        let dict_type_id = CFDictionaryGetTypeID();
        let plist_type_id = CFGetTypeID(plist_raw);
        if plist_type_id != dict_type_id {
            log_message("FSEvents port: property list is not a dictionary");
            return std::ptr::null_mut();
        }

        // Extract dictionary values - create CFString keys with RAII
        let type_key = core_foundation::string::CFString::new("type");
        let version_key = core_foundation::string::CFString::new("version");
        let stream_id_key = core_foundation::string::CFString::new("stream_id");
        let num_events_key = core_foundation::string::CFString::new("num_events");
        let paths_key = core_foundation::string::CFString::new("paths");
        let flags_key = core_foundation::string::CFString::new("flags");
        let event_ids_key = core_foundation::string::CFString::new("event_ids");

        // Validate type
        let type_value = CFDictionaryGetValue(
            plist_raw,
            type_key.as_concrete_TypeRef() as *const std::ffi::c_void,
        );
        if type_value.is_null() {
            log_message("FSEvents port: missing 'type' field");
            return std::ptr::null_mut();
        }

        // Get version
        let version_value = CFDictionaryGetValue(
            plist_raw,
            version_key.as_concrete_TypeRef() as *const std::ffi::c_void,
        );
        if version_value.is_null() {
            log_message("FSEvents port: missing 'version' field");
            return std::ptr::null_mut();
        }

        let mut version: i32 = 0;
        if CFNumberGetValue(
            version_value,
            9, /* kCFNumberIntType */
            &mut version as *mut i32 as *mut std::ffi::c_void,
        ) == 0
        {
            log_message("FSEvents port: 'version' is not a number");
            return std::ptr::null_mut();
        }

        if version != 1 {
            log_message(&format!("FSEvents port: unsupported version: {}", version));
            return std::ptr::null_mut();
        }

        // Get stream_id
        let stream_id_value = CFDictionaryGetValue(
            plist_raw,
            stream_id_key.as_concrete_TypeRef() as *const std::ffi::c_void,
        );
        if stream_id_value.is_null() {
            log_message("FSEvents port: missing 'stream_id' field");
            return std::ptr::null_mut();
        }

        let mut stream_id: u64 = 0;
        if CFNumberGetValue(
            stream_id_value,
            4, /* kCFNumberSInt64Type */
            &mut stream_id as *mut u64 as *mut std::ffi::c_void,
        ) == 0
        {
            log_message("FSEvents port: 'stream_id' is not a number");
            return std::ptr::null_mut();
        }

        // Get num_events
        let num_events_value = CFDictionaryGetValue(
            plist_raw,
            num_events_key.as_concrete_TypeRef() as *const std::ffi::c_void,
        );
        if num_events_value.is_null() {
            log_message("FSEvents port: missing 'num_events' field");
            return std::ptr::null_mut();
        }

        let mut num_events: i64 = 0;
        if CFNumberGetValue(
            num_events_value,
            10, /* kCFNumberLongType */
            &mut num_events as *mut i64 as *mut std::ffi::c_void,
        ) == 0
        {
            log_message("FSEvents port: 'num_events' is not a number");
            return std::ptr::null_mut();
        }

        // Get paths array
        let paths_value = CFDictionaryGetValue(
            plist_raw,
            paths_key.as_concrete_TypeRef() as *const std::ffi::c_void,
        );
        if paths_value.is_null() {
            log_message("FSEvents port: missing 'paths' field");
            return std::ptr::null_mut();
        }

        let array_type_id = CFArrayGetTypeID();
        let paths_type_id = CFGetTypeID(paths_value);
        if paths_type_id != array_type_id {
            log_message("FSEvents port: 'paths' is not an array");
            return std::ptr::null_mut();
        }

        let paths_array = paths_value as CFArrayRef;
        let paths_count = CFArrayGetCount(paths_array) as usize;
        if paths_count != num_events as usize {
            log_message(&format!(
                "FSEvents port: paths count ({}) != num_events ({})",
                paths_count, num_events
            ));
            return std::ptr::null_mut();
        }

        // Extract paths as retained CFStringRefs (RAII managed)
        let mut paths: Vec<OwnedCFRef> = Vec::new();
        let string_type_id = CFStringGetTypeID();
        for i in 0..paths_count {
            let item = CFArrayGetValueAtIndex(paths_array, i as CFIndex);
            if CFGetTypeID(item) == string_type_id {
                let cf_string = item as CFStringRef;
                // Retain the string since we'll release it after the callback
                CFRetain(cf_string);
                paths.push(OwnedCFRef::new(cf_string));
            } else {
                log_message(&format!("FSEvents port: paths[{}] is not a string", i));
                return std::ptr::null_mut();
            }
        }

        // Get flags array
        let flags_value = CFDictionaryGetValue(
            plist_raw,
            flags_key.as_concrete_TypeRef() as *const std::ffi::c_void,
        );
        if flags_value.is_null() {
            log_message("FSEvents port: missing 'flags' field");
            return std::ptr::null_mut();
        }

        let flags_type_id = CFGetTypeID(flags_value);
        if flags_type_id != array_type_id {
            log_message("FSEvents port: 'flags' is not an array");
            return std::ptr::null_mut();
        }

        let flags_array = flags_value as CFArrayRef;
        let flags_count = CFArrayGetCount(flags_array) as usize;
        if flags_count != num_events as usize {
            log_message(&format!(
                "FSEvents port: flags count ({}) != num_events ({})",
                flags_count, num_events
            ));
            return std::ptr::null_mut();
        }

        // Extract flags
        let mut flags: Vec<u32> = Vec::new();
        let number_type_id = CFNumberGetTypeID();
        for i in 0..flags_count {
            let item = CFArrayGetValueAtIndex(flags_array, i as CFIndex);
            if CFGetTypeID(item) == number_type_id {
                let mut flag: u32 = 0;
                if CFNumberGetValue(
                    item,
                    3, /* kCFNumberSInt32Type */
                    &mut flag as *mut u32 as *mut std::ffi::c_void,
                ) != 0
                {
                    flags.push(flag);
                } else {
                    log_message(&format!(
                        "FSEvents port: flags[{}] is not a valid number",
                        i
                    ));
                    return std::ptr::null_mut();
                }
            } else {
                log_message(&format!("FSEvents port: flags[{}] is not a number", i));
                return std::ptr::null_mut();
            }
        }

        // Get event_ids array
        let event_ids_value = CFDictionaryGetValue(
            plist_raw,
            event_ids_key.as_concrete_TypeRef() as *const std::ffi::c_void,
        );
        if event_ids_value.is_null() {
            log_message("FSEvents port: missing 'event_ids' field");
            return std::ptr::null_mut();
        }

        let event_ids_type_id = CFGetTypeID(event_ids_value);
        if event_ids_type_id != array_type_id {
            log_message("FSEvents port: 'event_ids' is not an array");
            return std::ptr::null_mut();
        }

        let event_ids_array = event_ids_value as CFArrayRef;
        let event_ids_count = CFArrayGetCount(event_ids_array) as usize;
        if event_ids_count != num_events as usize {
            log_message(&format!(
                "FSEvents port: event_ids count ({}) != num_events ({})",
                event_ids_count, num_events
            ));
            return std::ptr::null_mut();
        }

        // Extract event_ids
        let mut event_ids: Vec<u64> = Vec::new();
        for i in 0..event_ids_count {
            let item = CFArrayGetValueAtIndex(event_ids_array, i as CFIndex);
            if CFGetTypeID(item) == number_type_id {
                let mut event_id: u64 = 0;
                if CFNumberGetValue(
                    item,
                    4, /* kCFNumberSInt64Type */
                    &mut event_id as *mut u64 as *mut std::ffi::c_void,
                ) != 0
                {
                    event_ids.push(event_id);
                } else {
                    log_message(&format!(
                        "FSEvents port: event_ids[{}] is not a valid number",
                        i
                    ));
                    return std::ptr::null_mut();
                }
            } else {
                log_message(&format!("FSEvents port: event_ids[{}] is not a number", i));
                return std::ptr::null_mut();
            }
        }

        // plist will be cleaned up automatically by OwnedCFRef
        // CFString keys are now RAII and clean up automatically

        // Create CFArray from paths for the callback
        let cf_paths_array_wrapper = if !paths.is_empty() {
            // Extract raw pointers for CFArray creation
            let path_ptrs: Vec<CFStringRef> =
                paths.iter().map(|owned| owned.ptr.unwrap() as CFStringRef).collect();

            let array = CFArrayCreate(
                kCFAllocatorDefault,
                path_ptrs.as_ptr() as *const *const libc::c_void,
                path_ptrs.len() as CFIndex,
                std::ptr::null(),
            );
            if array.is_null() {
                log_message("Failed to create CFArray for paths");
                return std::ptr::null_mut();
            }
            Some(OwnedCFRef::new(array))
        } else {
            None
        };

        // Find the callback for this stream and deliver events
        let callbacks = FSEVENTS_CALLBACKS.lock().unwrap();
        if let Some(callback_info) = callbacks.values().find(|info| info.stream_id == stream_id) {
            if !paths.is_empty() {
                if let Some(wrapper) = cf_paths_array_wrapper.as_ref() {
                    log_message(&format!(
                        "Delivering {} events to stream {}",
                        paths.len(),
                        stream_id
                    ));

                    // Call the original FSEvents callback
                    if let Some(cf_paths_array) = wrapper.ptr {
                        (callback_info.original_callback)(
                            callback_info.stream_id as FSEventStreamRef,
                            callback_info.original_context as *mut libc::c_void,
                            paths.len(),
                            cf_paths_array,
                            flags.as_ptr(),
                            event_ids.as_ptr(),
                        );
                    } else {
                        log_message(&format!(
                            "Paths array wrapper missing CFArray ptr for stream {}",
                            stream_id
                        ));
                    }
                } else {
                    log_message(&format!(
                        "No CF paths array to deliver {} events for stream {}",
                        paths.len(),
                        stream_id
                    ));
                }
            } else {
                log_message(&format!(
                    "No valid events to deliver for stream {}",
                    stream_id
                ));
            }
        } else {
            log_message(&format!("No callback found for stream {}", stream_id));
        }

        // paths and cf_paths_array_wrapper will clean up automatically
        std::ptr::null_mut()
    }
}

/// Create the per-process CFMessagePort for FSEvents delivery
#[cfg(target_os = "macos")]
fn create_fsevents_message_port() -> Result<(), String> {
    let mut port_guard = FSEVENTS_MESSAGE_PORT.lock().unwrap();
    if port_guard.is_some() {
        return Ok(()); // Already created
    }

    let port_name = &*FSEVENTS_PORT_NAME;

    // Create CFString from Rust string with RAII
    let cf_string = core_foundation::string::CFString::new(port_name);

    // Create message port context
    let context = CFMessagePortContext {
        version: 0,
        info: std::ptr::null_mut(),
        retain: None,
        release: None,
        copy_description: None,
    };

    let mut should_free_info = 0u8;

    // Create the local message port
    let port = unsafe {
        CFMessagePortCreateLocal(
            kCFAllocatorDefault,
            cf_string.as_concrete_TypeRef() as CFStringRef,
            fsevents_message_port_callback,
            &context,
            &mut should_free_info,
        )
    };

    if port.is_null() {
        return Err("Failed to create CFMessagePort".to_string());
    }

    // Send port name to daemon via control socket
    send_port_name_to_daemon(port_name)?;

    *port_guard = Some(OwnedMessagePort::new(port));

    log_message(&format!("Created FSEvents message port: {}", port_name));
    Ok(())
}

/// Send the message port name to the daemon
#[cfg(target_os = "macos")]
fn send_port_name_to_daemon(port_name: &str) -> Result<(), String> {
    use agentharborfs_proto::messages::{Response, WatchRegisterFSEventsPortRequest};

    let request = Request::WatchRegisterFSEventsPort((
        vec![], // version
        WatchRegisterFSEventsPortRequest {
            pid: std::process::id(),
            port_name: port_name.as_bytes().to_vec(),
        },
    ));

    // Send via the existing control socket
    send_request(request, |response| match response {
        Response::WatchRegisterFSEventsPort(_) => Some(()),
        _ => None,
    })
    .map_err(|e| format!("Failed to send port registration: {}", e))
}

/// Add message port source to a run loop
#[cfg(target_os = "macos")]
fn add_port_to_run_loop(run_loop: CFRunLoopRef, mode: CFStringRef) -> Result<(), String> {
    let port_guard = FSEVENTS_MESSAGE_PORT.lock().unwrap();
    let port = match port_guard.as_ref() {
        Some(p) => p.inner.as_concrete_TypeRef(),
        None => return Err("Message port not created".to_string()),
    };

    let mut sources_guard = FSEVENTS_RUN_LOOP_SOURCES.lock().unwrap();

    // Check if we already have a source for this run loop/mode
    let key = CFRunLoopSourceKey(run_loop, mode);
    if sources_guard.contains_key(&key) {
        return Ok(()); // Already added
    }

    // Create run loop source for the port
    let source = unsafe { CFMessagePortCreateRunLoopSource(kCFAllocatorDefault, port, 0) };

    if source.is_null() {
        return Err("Failed to create CFRunLoopSource for message port".to_string());
    }

    // Ensure we remove the source from run loop if we fail later
    let _cleanup = guard((run_loop, source, mode), |(rl, src, md)| unsafe {
        CFRunLoopRemoveSource(rl, src, md);
        CFRelease(src);
    });

    // Add source to run loop
    unsafe {
        CFRunLoopAddSource(run_loop, source, mode);
    }

    sources_guard.insert(key, CFRunLoopSourceWrapper(source));

    // Source is now owned by the sources_guard, disable cleanup
    std::mem::forget(_cleanup);

    log_message("Added FSEvents message port to run loop");
    Ok(())
}

/// Execute a closure with access to the current process's dirfd mapping
fn with_dirfd_mapping<F, R>(f: F) -> R
where
    F: FnOnce(&mut DirfdMapping) -> R,
{
    let pid = std::process::id();
    let mut global_map = DIRFD_MAPPING.lock().unwrap();

    // Initialize mapping for this process if it doesn't exist
    global_map.entry(pid).or_insert_with(DirfdMapping::new);

    // Get mutable reference to the mapping and execute the closure
    let mapping = global_map.get_mut(&pid).unwrap();
    f(mapping)
}

/// Resolve a directory file descriptor to its path
fn resolve_dirfd(dirfd: RawFd) -> Option<PathBuf> {
    with_dirfd_mapping(|mapping| match dirfd {
        libc::AT_FDCWD => Some(mapping.cwd.clone()),
        fd if fd >= 0 => mapping.get_path(fd).cloned(),
        _ => None,
    })
}

fn is_untracked_positive_dirfd(dirfd: RawFd) -> bool {
    dirfd >= 0 && resolve_dirfd(dirfd).is_none()
}

#[cfg(target_os = "macos")]
fn native_dirfd_path(dirfd: RawFd) -> Option<PathBuf> {
    let mut buf = [0 as libc::c_char; libc::PATH_MAX as usize];
    let rc = unsafe { libc::fcntl(dirfd, libc::F_GETPATH, buf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let path = unsafe { CStr::from_ptr(buf.as_ptr()) };
    Some(PathBuf::from(path.to_string_lossy().into_owned()))
}

#[cfg(target_os = "linux")]
fn native_dirfd_path(dirfd: RawFd) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/self/fd/{dirfd}")).ok()
}

fn resolve_native_dirfd_at_path(dirfd: RawFd, path: &CStr) -> Option<PathBuf> {
    let path_text = path.to_str().ok()?;
    let requested = Path::new(path_text);
    if requested.is_absolute() {
        return Some(normalize_lexical_path(requested));
    }

    Some(normalize_lexical_path(
        &native_dirfd_path(dirfd)?.join(requested),
    ))
}

fn resolve_dirfd_or_native(dirfd: RawFd) -> Option<PathBuf> {
    resolve_dirfd(dirfd).or_else(|| {
        if dirfd >= 0 {
            native_dirfd_path(dirfd).map(|path| translate_backstore_path_to_workspace(&path))
        } else {
            None
        }
    })
}

fn translate_backstore_path_to_workspace(path: &Path) -> PathBuf {
    let normalized_path = normalize_lexical_path(path);
    let (Ok(backstore_root), Ok(workspace_root)) = (
        std::env::var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT"),
        std::env::var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT"),
    ) else {
        return normalized_path;
    };

    let workspace_root = normalize_lexical_path(Path::new(&workspace_root));
    let backstore_root = normalize_lexical_path(Path::new(&backstore_root));
    if let Ok(rel) = normalized_path.strip_prefix(&backstore_root) {
        return workspace_root.join(rel);
    }

    if let Ok(canonical_backstore_root) = std::fs::canonicalize(&backstore_root) {
        let canonical_backstore_root = normalize_lexical_path(&canonical_backstore_root);
        if let Ok(rel) = normalized_path.strip_prefix(&canonical_backstore_root) {
            return workspace_root.join(rel);
        }
    }

    normalized_path
}

fn translate_workspace_path_to_backstore(path: &Path) -> PathBuf {
    let normalized_path = normalize_lexical_path(path);
    let (Ok(workspace_root), Ok(backstore_root)) = (
        std::env::var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT"),
        std::env::var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT"),
    ) else {
        return normalized_path;
    };

    let workspace_root = normalize_lexical_path(Path::new(&workspace_root));
    let backstore_root = normalize_lexical_path(Path::new(&backstore_root));
    if let Ok(rel) = normalized_path.strip_prefix(&workspace_root) {
        return backstore_root.join(rel);
    }

    normalized_path
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            std::path::Component::RootDir => normalized.push(Path::new("/")),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                let _ = normalized.pop();
            }
            std::path::Component::Normal(part) => normalized.push(part),
        }
    }

    if normalized.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        normalized
    }
}

/// Resolve a path by combining dirfd + relative path with symlink and .. handling
fn resolve_path_with_dirfd(dirfd: RawFd, path: &CStr) -> Option<PathBuf> {
    let relative_path = Path::new(path.to_str().ok()?);
    let resolved_path = if relative_path.is_absolute() {
        relative_path.to_path_buf()
    } else {
        let base_path = resolve_dirfd_or_native(dirfd)?;
        base_path.join(relative_path)
    };

    // Canonicalize the path to resolve . and .. components
    // Note: This follows symlinks, which is the expected behavior for most *at functions
    match resolved_path.canonicalize() {
        Ok(canonical) => Some(canonical),
        Err(_) => {
            // If canonicalization fails (e.g., path doesn't exist), still
            // collapse lexical `.` / `..` components. Native syscalls
            // resolve these before checking later components; preserving
            // them in host mirror calls can make paths like
            // `missing/../existing` fail even though `existing` is real.
            Some(translate_backstore_path_to_workspace(&resolved_path))
        }
    }
    .map(|path| translate_backstore_path_to_workspace(&path))
}

/// Resolve a `*at` path while preserving the leaf component — that is,
/// canonicalize the *parent directory* but never follow a symlink at the
/// leaf.  Used by `utimensat`/`fstatat`/etc. when `AT_SYMLINK_NOFOLLOW`
/// is set: the daemon needs to see the symlink-as-leaf path, not its
/// target, so it can apply the operation to the symlink inode itself.
fn resolve_path_with_dirfd_nofollow_leaf(dirfd: RawFd, path: &CStr) -> Option<PathBuf> {
    let relative_path = Path::new(path.to_str().ok()?);
    let resolved_path = if relative_path.is_absolute() {
        relative_path.to_path_buf()
    } else {
        let base_path = resolve_dirfd_or_native(dirfd)?;
        base_path.join(relative_path)
    };

    // Canonicalize the *parent* to handle `.` / `..` / intermediate
    // symlinks, then rejoin the original leaf.  If canonicalization
    // of the parent fails (e.g. parent doesn't exist), fall back to
    // the non-canonical full path — the daemon will surface ENOENT
    // itself rather than us pretending the path is invalid here.
    match (resolved_path.parent(), resolved_path.file_name()) {
        (Some(parent), Some(leaf)) => match parent.canonicalize() {
            Ok(canonical_parent) => Some(canonical_parent.join(leaf)),
            Err(_) => Some(translate_backstore_path_to_workspace(&resolved_path)),
        },
        _ => Some(translate_backstore_path_to_workspace(&resolved_path)),
    }
    .map(|path| translate_backstore_path_to_workspace(&path))
}

/// Helper function to resolve path for *at operations
fn resolve_at_path(dirfd: RawFd, path: &CStr) -> PathBuf {
    resolve_path_with_dirfd(dirfd, path).unwrap_or_else(|| {
        // Fallback: construct path manually if resolution fails
        let fallback = resolve_dirfd(dirfd)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(path.to_str().unwrap_or(""));
        normalize_lexical_path(&fallback)
    })
}

/// Like [`resolve_at_path`] but never follows a symlink at the leaf.
/// Call this from `*at` hooks when `AT_SYMLINK_NOFOLLOW` is requested
/// so the daemon receives the symlink path and can apply the operation
/// to the symlink itself.
fn resolve_at_path_nofollow_leaf(dirfd: RawFd, path: &CStr) -> PathBuf {
    resolve_path_with_dirfd_nofollow_leaf(dirfd, path).unwrap_or_else(|| {
        let fallback = resolve_dirfd(dirfd)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(path.to_str().unwrap_or(""));
        normalize_lexical_path(&fallback)
    })
}

/// Resolve a path into the absolute form expected by daemon fd_open requests.
fn resolve_fd_open_path(
    dirfd: RawFd,
    path: &CStr,
    operation: &str,
) -> Result<(PathBuf, CString), c_int> {
    resolve_fd_open_path_with_flags(dirfd, path, operation, 0)
}

/// Same as [`resolve_fd_open_path`] but honours `O_NOFOLLOW` in `flags`:
/// when set, the leaf component is preserved as-is so the daemon sees the
/// symlink path itself and can return `ELOOP`. Without this, the shim's
/// canonicalisation step would silently follow the leaf symlink and the
/// daemon would receive (and successfully open) the target — making
/// `open(O_RDONLY|O_NOFOLLOW)` on a symlink succeed when POSIX requires
/// `ELOOP`.
fn resolve_fd_open_path_with_flags(
    dirfd: RawFd,
    path: &CStr,
    operation: &str,
    flags: c_int,
) -> Result<(PathBuf, CString), c_int> {
    let resolved_path = if (flags & libc::O_NOFOLLOW) != 0 {
        resolve_at_path_nofollow_leaf(dirfd, path)
    } else {
        resolve_at_path(dirfd, path)
    };
    let resolved_cpath =
        CString::new(resolved_path.to_string_lossy().into_owned()).map_err(|_| {
            log_message(&format!(
                "{}: failed to create CString for resolved path",
                operation
            ));
            libc::EINVAL
        })?;

    Ok((resolved_path, resolved_cpath))
}

#[cfg(target_os = "linux")]
fn translate_namespace_id_from_map_contents(id: u32, contents: &str) -> Option<u32> {
    let id = u64::from(id);

    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let ns_start = parts.next()?.parse::<u64>().ok()?;
        let host_start = parts.next()?.parse::<u64>().ok()?;
        let length = parts.next()?.parse::<u64>().ok()?;
        if length == 0 {
            continue;
        }

        let ns_end = ns_start.checked_add(length)?;
        if id >= ns_start && id < ns_end {
            let host_id = host_start.checked_add(id - ns_start)?;
            return u32::try_from(host_id).ok();
        }
    }

    None
}

#[cfg(target_os = "linux")]
fn translate_namespace_id_from_map(id: u32, map_path: &Path) -> u32 {
    std::fs::read_to_string(map_path)
        .ok()
        .and_then(|contents| translate_namespace_id_from_map_contents(id, &contents))
        .unwrap_or(id)
}

#[cfg(target_os = "linux")]
fn handshake_host_identity(namespace_uid: u32, namespace_gid: u32) -> (u32, u32) {
    (
        translate_namespace_id_from_map(namespace_uid, Path::new("/proc/self/uid_map")),
        translate_namespace_id_from_map(namespace_gid, Path::new("/proc/self/gid_map")),
    )
}

#[cfg(not(target_os = "linux"))]
fn handshake_host_identity(namespace_uid: u32, namespace_gid: u32) -> (u32, u32) {
    (namespace_uid, namespace_gid)
}

fn dup_fd_handle(oldfd: c_int, newfd: c_int) {
    let mut fd_handle_map = FD_HANDLE_MAP.lock().unwrap();
    if let Some(handle_token) = fd_handle_map.get(&oldfd).copied() {
        fd_handle_map.insert(newfd, handle_token);
    } else {
        fd_handle_map.remove(&newfd);
    }
}

fn untrack_fd_after_native_open(fd: c_int, context: &str) -> c_int {
    if fd < 0 {
        return fd;
    }

    with_dirfd_mapping(|mapping| {
        mapping.remove_path(fd);
    });

    if let Some(handle_token) = FD_HANDLE_MAP.lock().unwrap().remove(&fd) {
        log_message(&format!(
            "{}: removed stale daemon handle {} for native fd {}",
            context, handle_token, fd
        ));
    }

    fd
}

static INIT_GUARD: OnceCell<()> = OnceCell::new();
static STREAM: Mutex<Option<Arc<Mutex<UnixStream>>>> = Mutex::new(None);

// Global directory file descriptor mapping keyed by process ID
static DIRFD_MAPPING: std::sync::LazyLock<Mutex<HashMap<u32, DirfdMapping>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Watcher table for EVFILT_VNODE registrations: (kq_fd, fd) -> requested_fflags
static WATCHER_TABLE: std::sync::LazyLock<Mutex<HashMap<(c_int, u32), u32>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

// Track which file descriptors are kqueues (fd -> true)
static KQUEUE_FDS: std::sync::LazyLock<Mutex<HashSet<c_int>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));

// Track doorbell ident per kqueue (kq_fd -> doorbell_ident)
static DOORBELL_IDENTS: std::sync::LazyLock<Mutex<HashMap<c_int, u64>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Map local file descriptors (received via SCM_RIGHTS) to daemon handle tokens.
/// The daemon assigns a monotonic token on fd_open and sends it in fd_response.fd.
/// fd-based operations send this token instead of the local fd, allowing the daemon
/// to resolve the file path for VFS operations.
static FD_HANDLE_MAP: std::sync::LazyLock<Mutex<HashMap<c_int, u32>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Queue for FSEvents broadcasts received from daemon: stream_id -> Vec<FsEventBroadcastRequest>
#[cfg(target_os = "macos")]
static FSEVENTS_QUEUE: std::sync::LazyLock<Mutex<HashMap<u64, Vec<FsEventBroadcastRequest>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per-process CFMessagePort for FSEvents delivery
#[cfg(target_os = "macos")]
static FSEVENTS_MESSAGE_PORT: Mutex<Option<OwnedMessagePort>> = Mutex::new(None);

/// Run-loop sources for the message port: (run_loop, mode) -> source
#[cfg(target_os = "macos")]
static FSEVENTS_RUN_LOOP_SOURCES: std::sync::LazyLock<
    Mutex<HashMap<CFRunLoopSourceKey, CFRunLoopSourceWrapper>>,
> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Message port name for this process
#[cfg(target_os = "macos")]
static FSEVENTS_PORT_NAME: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use std::time::{SystemTime, UNIX_EPOCH};
    let timestamp =
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    let pid = std::process::id();
    format!("com.agentharbor.ipc.fsevents.{}.{:x}", pid, timestamp)
});

// Directory handles are now managed by FsCore directly

#[cfg(test)]
static ENV_GUARD: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

#[cfg(test)]
fn set_env_var(key: &str, value: &str) {
    unsafe { std::env::set_var(key, value) };
}

#[cfg(test)]
fn remove_env_var(key: &str) {
    unsafe { std::env::remove_var(key) };
}

#[ctor::ctor]
fn initialize() {
    if INIT_GUARD.set(()).is_err() {
        return;
    }

    if !is_enabled() {
        return;
    }

    // Capture the starting umask now, while the process is normally still
    // single-threaded, so mode computations never need to change it later.
    interpose::prime_umask_cache_at_load();

    log_message(DEFAULT_BANNER);

    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            log_message(&format!("failed to resolve current executable: {err}"));
            PathBuf::from("<unknown>")
        }
    };

    let allow = AllowDecision::from_env(&exe);
    if !allow.allowed {
        let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
        if fail_fast {
            log_message(&format!(
                "process '{}' not present in allowlist but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program",
                exe.display()
            ));
            std::process::exit(1);
        } else {
            log_message(&format!(
                "process '{}' not present in allowlist; skipping handshake",
                exe.display()
            ));
            return;
        }
    }

    let socket_env = std::env::var_os(ENV_SOCKET);
    log_message(&format!("{ENV_SOCKET} = {:?}", socket_env));
    let Some(socket_path) = socket_env.map(PathBuf::from) else {
        let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
        if fail_fast {
            log_message(&format!(
                "{ENV_SOCKET} not set but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program"
            ));
            std::process::exit(1);
        } else {
            log_message(&format!("{ENV_SOCKET} not set; skipping handshake"));
            return;
        }
    };

    match attempt_handshake(&socket_path, &exe, &allow) {
        Ok(stream) => {
            CONTROL_STREAM_FD.store(stream.as_raw_fd(), std::sync::atomic::Ordering::SeqCst);
            let stream_arc = Arc::new(Mutex::new(stream));
            let mut stream_guard = STREAM.lock().unwrap();
            if stream_guard.is_none() {
                *stream_guard = Some(Arc::clone(&stream_arc));
                log_message("STREAM set successfully in ctor");
            } else {
                log_message("STREAM already set in ctor");
            }
            LAST_STREAM_PID.store(std::process::id(), std::sync::atomic::Ordering::SeqCst);

            // Mark that we successfully connected - this affects fallback behavior.
            // If EVER_CONNECTED is false and STREAM is None, syscalls fall back to native.
            // If EVER_CONNECTED is true and STREAM becomes None, syscalls fail with EIO.
            EVER_CONNECTED.store(true, std::sync::atomic::Ordering::SeqCst);
            log_message("EVER_CONNECTED set to true - shim is now fully active");

            // The shim is an isolation boundary, so it must keep flowing into
            // exec'd descendants. stackable-hooks strips registered preload
            // libraries unless they explicitly opt in to propagation.
            stackable_hooks::enable_auto_propagation();
            stackable_hooks::enable_hooks();
        }
        Err(err) => {
            log_message(&format!("handshake failed: {err}"));
            // Check if we should fail fast
            let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
            if fail_fast {
                log_message(
                    "AGENTHARBORFS_INTERPOSE_FAIL_FAST=1 set, terminating program due to handshake failure",
                );
                std::process::exit(1);
            }
            if bound_launch_requested() {
                fail_closed_unbound(&err);
            }
        }
    }
}

/// Whether the launcher asked for this process to be bound to a branch
/// (`AGENTHARBORFS_BRANCH_ID`): `ah branch exec` and `ah sandbox` start a
/// bound process that way.
fn bound_launch_requested() -> bool {
    std::env::var_os(ENV_BRANCH_ID).is_some_and(|value| !value.is_empty())
}

/// A process its launcher asked to bind could not be bound (the daemon could
/// not be reached, does not hold the branch, or refused the bind). It is
/// never served from the source or another branch instead: the hooks are
/// enabled with no daemon connection, so every mediated filesystem call
/// fails (`EIO`) rather than falling through to the host
/// (`specs/CLI/snapshot.md` § `ah branch exec`, "Binding fails closed";
/// `specs/AgentHarborFS/AgentHarborFS.md` § Interpose). Read-only opens of
/// system-immutable paths (the Nix store, the loader's libraries) still pass
/// through, so the process can report the failure.
fn fail_closed_unbound(err: &str) {
    let line = format!(
        "agentharborfs-interpose-shim: {err}; this process is not bound to its branch, so its \
         filesystem calls fail instead of reaching the source\n"
    );
    // SAFETY: a plain write(2) of a byte buffer we own to stderr, before the
    // hooks are enabled.
    let _ = unsafe { libc::write(libc::STDERR_FILENO, line.as_ptr().cast(), line.len()) };
    // Never fall back to native calls for this process: `send_request` sees
    // no stream and fails each request.
    EVER_CONNECTED.store(true, std::sync::atomic::Ordering::SeqCst);
    stackable_hooks::enable_auto_propagation();
    stackable_hooks::enable_hooks();
}

fn is_enabled() -> bool {
    match std::env::var(ENV_ENABLED) {
        Ok(value) => matches!(value.as_str(), "1" | "true" | "TRUE" | "True"),
        Err(std::env::VarError::NotPresent) => true,
        Err(err) => {
            log_message(&format!("unable to read {ENV_ENABLED}: {err}"));
            true
        }
    }
}

fn log_enabled() -> bool {
    use core::sync::atomic::{AtomicU8, Ordering};
    // 0 = unchecked, 1 = disabled, 2 = enabled
    static STATE: AtomicU8 = AtomicU8::new(0);
    match STATE.load(Ordering::Relaxed) {
        2 => true,
        1 => false,
        _ => {
            // Use raw libc::getenv to avoid reentrancy through hooked std::env functions.
            let key = c"AGENTHARBORFS_INTERPOSE_LOG";
            let enabled = unsafe {
                let val = libc::getenv(key.as_ptr());
                !val.is_null() && *val == b'1' as libc::c_char
            };
            STATE.store(if enabled { 2 } else { 1 }, Ordering::Relaxed);
            enabled
        }
    }
}

fn log_message(message: &str) {
    if !log_enabled() {
        return;
    }
    let pid = std::process::id();
    // Avoid clippy::disallowed_methods (eprintln). Write directly to stderr.
    {
        use std::io::Write;
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "{LOG_PREFIX} [pid={pid}] {message}");
    }
}

#[no_mangle]
pub extern "C" fn agentharborfs_interpose_force_reconnect() {
    if let Err(err) = try_reconnect_to_daemon() {
        log_message(&format!(
            "agentharborfs_interpose_force_reconnect failed: {}",
            err
        ));
    }
}

#[derive(Debug)]
struct AllowDecision {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    allowed: bool,
    matched_entry: Option<String>,
    raw_entries: Option<Vec<String>>,
}

impl AllowDecision {
    fn from_env(exe_path: &Path) -> Self {
        let Some(raw) = std::env::var(ENV_ALLOWLIST).ok().filter(|s| !s.trim().is_empty()) else {
            return Self {
                allowed: true,
                matched_entry: None,
                raw_entries: None,
            };
        };

        let entries: Vec<String> =
            raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();

        if entries.is_empty() {
            return Self {
                allowed: true,
                matched_entry: None,
                raw_entries: Some(entries),
            };
        }

        let exe_basename =
            exe_path.file_name().and_then(OsStr::to_str).unwrap_or("").to_ascii_lowercase();

        let exe_display = exe_path.display().to_string().to_ascii_lowercase();

        for entry in &entries {
            if entry == "*" {
                return Self {
                    allowed: true,
                    matched_entry: Some(entry.clone()),
                    raw_entries: Some(entries),
                };
            }
            let entry_lower = entry.to_ascii_lowercase();
            if exe_basename == entry_lower || exe_display.contains(&entry_lower) {
                return Self {
                    allowed: true,
                    matched_entry: Some(entry.clone()),
                    raw_entries: Some(entries),
                };
            }
        }

        Self {
            allowed: false,
            matched_entry: None,
            raw_entries: Some(entries),
        }
    }
}

// SSZ encoding/decoding functions for interpose communication
fn encode_ssz(data: &impl Encode) -> Vec<u8> {
    data.as_ssz_bytes()
}

fn decode_ssz<T: Decode>(data: &[u8]) -> Result<T, String> {
    T::from_ssz_bytes(data).map_err(|e| format!("SSZ decode error: {:?}", e))
}

fn read_exact_with_timeout(
    stream: &mut UnixStream,
    buf: &mut [u8],
    timeout: Duration,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsRawFd;
    use std::time::Instant;

    let fd = stream.as_raw_fd();
    let mut offset = 0;
    let deadline = Instant::now() + timeout;

    while offset < buf.len() {
        let now = Instant::now();
        if now >= deadline {
            return Err(Error::new(ErrorKind::TimedOut, "read timeout"));
        }

        let remaining_ms = (deadline - now).as_millis() as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };

        let poll_result = unsafe { libc::poll(&mut pfd, 1, remaining_ms) };
        if poll_result < 0 {
            return Err(Error::last_os_error());
        }
        if poll_result == 0 {
            return Err(Error::new(ErrorKind::TimedOut, "read timeout"));
        }

        let bytes_read = stream.read(&mut buf[offset..])?;
        if bytes_read == 0 {
            return Err(Error::new(ErrorKind::UnexpectedEof, "connection closed"));
        }
        offset += bytes_read;
    }

    Ok(())
}

fn daemon_timeout_from_env(default_ms: u64) -> Duration {
    Duration::from_millis(parse_daemon_timeout_ms(
        std::env::var_os(ENV_DAEMON_TIMEOUT_MS),
        default_ms,
    ))
}

fn daemon_write_timeout() -> Duration {
    daemon_timeout_from_env(DEFAULT_DAEMON_WRITE_TIMEOUT_MS)
}

fn daemon_response_timeout() -> Duration {
    daemon_timeout_from_env(DEFAULT_DAEMON_RESPONSE_TIMEOUT_MS)
}

fn parse_daemon_timeout_ms(raw: Option<std::ffi::OsString>, default_ms: u64) -> u64 {
    const MIN_TIMEOUT_MS: u64 = 100;
    const MAX_TIMEOUT_MS: u64 = 300_000;

    raw.and_then(|value| value.to_string_lossy().parse::<u64>().ok())
        .filter(|value| *value >= MIN_TIMEOUT_MS)
        .map(|value| value.min(MAX_TIMEOUT_MS))
        .unwrap_or(default_ms)
}

fn write_all_with_timeout(
    stream: &mut UnixStream,
    buf: &[u8],
    timeout: Duration,
) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsRawFd;
    use std::time::Instant;

    let fd = stream.as_raw_fd();
    let mut offset = 0;
    let deadline = Instant::now() + timeout;

    while offset < buf.len() {
        let now = Instant::now();
        if now >= deadline {
            return Err(Error::new(ErrorKind::TimedOut, "write timeout"));
        }

        let remaining_ms = (deadline - now).as_millis() as libc::c_int;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };

        let poll_result = unsafe { libc::poll(&mut pfd, 1, remaining_ms) };
        if poll_result < 0 {
            return Err(Error::last_os_error());
        }
        if poll_result == 0 {
            return Err(Error::new(ErrorKind::TimedOut, "write timeout"));
        }

        let bytes_written = stream.write(&buf[offset..])?;
        if bytes_written == 0 {
            return Err(Error::new(
                ErrorKind::WriteZero,
                "failed to write to socket",
            ));
        }
        offset += bytes_written;
    }

    Ok(())
}

/// Send a request to the daemon and extract the response.
///
/// Returns `Err` for both connection failures and daemon errors. Use the error message
/// prefix to distinguish: "daemon error: " indicates the daemon responded with an error.
fn send_request<F, T>(request: Request, extract_response: F) -> Result<T, String>
where
    F: Fn(Response) -> Option<T>,
{
    if RECONNECT_IN_PROGRESS.with(|cell| cell.get()) {
        log_message("daemon request attempted while reconnect is in progress");
        return Err(ERR_RECONNECT_IN_PROGRESS.to_string());
    }

    // Detect post-fork: the inherited socket FD is now shared between
    // parent and child; if both processes hit the daemon concurrently
    // their frames interleave and the connection is unusable.  Force a
    // private reconnect for the new PID before continuing.
    let current_pid = std::process::id();
    let last_pid = LAST_STREAM_PID.load(std::sync::atomic::Ordering::SeqCst);
    if last_pid != 0 && last_pid != current_pid {
        log_message(&format!(
            "pid changed ({} -> {}) - reconnecting AgentHarborFS socket for forked child",
            last_pid, current_pid
        ));
        // Best-effort reconnect; on failure, fall through to the normal
        // "STREAM not set" handling.
        let _ = try_reconnect_to_daemon();
        LAST_STREAM_PID.store(current_pid, std::sync::atomic::Ordering::SeqCst);
    }

    let stream_arc = match STREAM.lock().unwrap().as_ref().map(Arc::clone) {
        Some(arc) => arc,
        None => {
            let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
            if fail_fast {
                log_message(
                    "STREAM not set but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program",
                );
                std::process::exit(1);
            } else {
                log_message("STREAM not set - returning error (not connected to AgentHarborFS)");
                return Err("not connected to AgentHarborFS control socket".to_string());
            }
        }
    };

    let ssz_bytes = encode_ssz(&request);
    let ssz_len = ssz_bytes.len() as u32;

    // Hold the stream lock for the entire request-response cycle to prevent
    // interleaving with concurrent send_request / send_request_with_fd calls.
    // Without this, two concurrent requests can write their requests, then each
    // reads the other's response, causing "unexpected response type" errors and
    // potential crashes during process shutdown.
    //
    // Timeouts are intentionally generous enough to accommodate daemon latency
    // under full-suite load while still catching genuine communication failures.
    let mut len_buf = [0u8; 4];
    let mut msg_buf: Vec<u8>;
    let write_timeout = daemon_write_timeout();
    let response_timeout = daemon_response_timeout();
    {
        let mut stream_guard = stream_arc.lock().unwrap();
        write_all_with_timeout(&mut stream_guard, &ssz_len.to_le_bytes(), write_timeout)
            .map_err(|e| format!("send request failed: {}", e))?;
        write_all_with_timeout(&mut stream_guard, &ssz_bytes, write_timeout)
            .map_err(|e| format!("send request failed: {}", e))?;

        read_exact_with_timeout(&mut stream_guard, &mut len_buf, response_timeout)
            .map_err(|e| format!("read response length failed: {}", e))?;

        let msg_len = u32::from_le_bytes(len_buf) as usize;
        msg_buf = vec![0u8; msg_len];

        read_exact_with_timeout(&mut stream_guard, &mut msg_buf, response_timeout)
            .map_err(|e| format!("read response failed: {}", e))?;
    }

    // Decode the response
    match decode_ssz::<Response>(&msg_buf) {
        Ok(response) => match extract_response(response) {
            Some(result) => Ok(result),
            None => Err("unexpected response type".to_string()),
        },
        Err(e) => Err(format!("decode response failed: {}", e)),
    }
}

/// Try to reconnect to the daemon and re-register all watches
fn try_reconnect_to_daemon() -> Result<(), String> {
    log_message("Attempting to reconnect to AgentHarborFS daemon");

    let was_reconnecting = RECONNECT_IN_PROGRESS.with(|cell| {
        let previous = cell.get();
        cell.set(true);
        previous
    });
    let result = try_reconnect_to_daemon_inner();
    RECONNECT_IN_PROGRESS.with(|cell| cell.set(was_reconnecting));
    result
}

fn try_reconnect_to_daemon_inner() -> Result<(), String> {
    // Clear existing stream
    {
        let mut stream_guard = STREAM.lock().unwrap();
        CONTROL_STREAM_FD.store(-1, std::sync::atomic::Ordering::SeqCst);
        *stream_guard = None;
    }

    // Try to connect using environment variables
    let socket_path_env = std::env::var_os("AGENTHARBORFS_INTERPOSE_SOCKET");
    // The executable the handshake names: the launcher's declaration, else
    // this process's own image, as the constructor's handshake uses. A
    // forked child (a shell's `$(...)`, a subshell) runs the same image and
    // reconnects as it; without the fallback it could not reconnect at all
    // where the launcher declared no executable, and every file operation
    // after the fork failed.
    let exe_env = std::env::var_os("AGENTHARBORFS_INTERPOSE_EXE")
        .or_else(|| std::env::current_exe().ok().map(PathBuf::into_os_string));

    match (socket_path_env, exe_env) {
        (Some(socket_path_str), Some(exe_str)) => {
            let socket_path = PathBuf::from(socket_path_str);
            let exe = PathBuf::from(exe_str);

            // Attempt handshake
            let allow = AllowDecision::from_env(&exe); // Assume we were previously allowed
            match attempt_handshake(&socket_path, &exe, &allow) {
                Ok(stream) => {
                    CONTROL_STREAM_FD
                        .store(stream.as_raw_fd(), std::sync::atomic::Ordering::SeqCst);
                    let stream_arc = Arc::new(Mutex::new(stream));
                    {
                        let mut stream_guard = STREAM.lock().unwrap();
                        *stream_guard = Some(Arc::clone(&stream_arc));
                    }
                    LAST_STREAM_PID.store(std::process::id(), std::sync::atomic::Ordering::SeqCst);

                    log_message("Successfully reconnected to daemon");

                    // Re-register all active watches
                    re_register_all_watches()?;

                    Ok(())
                }
                Err(e) => Err(format!("handshake failed: {}", e)),
            }
        }
        _ => Err(
            "missing AGENTHARBORFS_INTERPOSE_SOCKET or AGENTHARBORFS_INTERPOSE_EXE environment variables"
                .to_string(),
        ),
    }
}

/// Re-register all active watches with the daemon
fn re_register_all_watches() -> Result<(), String> {
    log_message("Re-registering all active watches");

    let pid = std::process::id();

    // Re-register kqueue watches
    {
        let watcher_table = WATCHER_TABLE.lock().unwrap();
        for ((kq_fd, fd), fflags) in watcher_table.iter() {
            let request = Request::watch_register_kqueue(
                pid,
                *kq_fd as u32,
                0, // watch_id - daemon will assign
                *fd,
                *fflags,
            );

            send_request(request, |response| match response {
                Response::WatchRegisterKqueue(_) => Some(()),
                _ => None,
            })?;
            log_message(&format!(
                "Re-registered watch for fd {} on kqueue {}",
                fd, kq_fd
            ));
        }
    }

    // Re-register doorbell for active kqueues
    {
        let doorbell_idents = DOORBELL_IDENTS.lock().unwrap();
        for (kq_fd, doorbell_ident) in doorbell_idents.iter() {
            let request = Request::watch_doorbell(pid, *kq_fd as u32, *doorbell_ident);
            send_request(request, |response| match response {
                Response::WatchDoorbell(_) => Some(()),
                _ => None,
            })?;
            log_message(&format!("Re-registered doorbell for kqueue {}", kq_fd));
        }
    }

    // Re-register FSEvents streams - this is more complex as we need callback info
    // For now, we'll skip this as it's less critical for basic functionality

    log_message("Finished re-registering watches");
    Ok(())
}

fn attempt_handshake(
    socket_path: &Path,
    exe: &Path,
    allow: &AllowDecision,
) -> Result<UnixStream, String> {
    let socket_display = socket_path.display();
    let pid = std::process::id();
    let ppid = unsafe { libc::getppid() as u32 };
    let namespace_uid = unsafe { libc::geteuid() as u32 };
    let namespace_gid = unsafe { libc::getegid() as u32 };
    let (uid, gid) = handshake_host_identity(namespace_uid, namespace_gid);
    let exe_name = exe.file_name().and_then(OsStr::to_str).unwrap_or("<unknown>");
    let exe_path_owned = exe.to_string_lossy().into_owned();
    let exe_name_owned = exe_name.to_string();
    log_message(&format!(
        "handshake identity pid={} ppid={} namespace_uid={} namespace_gid={} host_uid={} host_gid={}",
        pid, ppid, namespace_uid, namespace_gid, uid, gid
    ));

    let process_config = ProcessConfig::new(
        pid,
        ppid,
        uid,
        gid,
        exe_path_owned.clone(),
        exe_name_owned.clone(),
    );

    let mut builder =
        ClientConfig::builder("agentharborfs-interpose-shim", env!("CARGO_PKG_VERSION"))
            .feature("handshake")
            .feature("allowlist")
            .process(process_config)
            .read_timeout(Duration::from_secs(2))
            .write_timeout(Duration::from_secs(2));

    // In FD-less remote mode (AGENTHARBORFS_INTERPOSE_REMOTE=1) the shim must
    // advertise the `remote` capability so a remote-session daemon — which
    // serves only FD-less clients and refuses any handshake that does not
    // advertise it — accepts the connection (SSH-Remote-Sessions §5.1). Without
    // this, the agent's forwarded FS handshake is rejected with
    // `remote-capability-required`.
    if remote_mode_enabled() {
        builder = builder.feature("remote");
    }

    if allow.matched_entry.is_some() || allow.raw_entries.is_some() {
        builder = builder.allowlist(AllowlistConfig::new(
            allow.matched_entry.clone(),
            allow.raw_entries.clone(),
        ));
    }

    let config = builder
        .build()
        .map_err(|err| format!("failed to build AgentHarborFS client configuration: {err}"))?;

    let mut client = AgentHarborFsClient::connect(socket_path, &config).map_err(|err| {
        format!(
            "failed to connect to AgentHarborFS control socket '{}': {}",
            socket_display, err
        )
    })?;

    let acknowledgement = String::from_utf8_lossy(client.handshake_ack()).into_owned();
    log_message(&format!(
        "handshake acknowledged by {socket_display}: {acknowledgement}"
    ));

    // Bind the current process to the branch specified in the environment
    if let Some(branch_id_str) = std::env::var_os(ENV_BRANCH_ID) {
        if let Some(branch_id_str) = branch_id_str.to_str() {
            match client.branch_bind(branch_id_str, None) {
                Ok(()) => {
                    log_message(&format!(
                        "bound current process to branch {} via AgentHarborFS control socket: {}",
                        branch_id_str, socket_display
                    ));
                }
                Err(err) => {
                    log_message(&format!(
                        "failed to bind current process to branch {}: {}",
                        branch_id_str, err
                    ));
                    // Binding fails closed: a process whose branch the daemon
                    // does not hold, or refuses to bind it to, must not be
                    // served from the default branch or the host
                    // (`specs/AgentHarborFS/AgentHarborFS.md` § Interpose).
                    return Err(format!(
                        "the AgentHarborFS daemon at '{}' did not bind this process to branch {}: {}",
                        socket_display, branch_id_str, err
                    ));
                }
            }
        } else {
            return Err(format!(
                "{ENV_BRANCH_ID} is not valid UTF-8, so no branch can be bound"
            ));
        }
    }

    log_message(&format!(
        "handshake completed with AgentHarborFS control socket: {}",
        socket_display
    ));

    Ok(client.into_stream())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    #[test]
    fn normalize_lexical_path_collapses_parent_components_without_fs_lookup() {
        assert_eq!(
            normalize_lexical_path(Path::new("/workspace/.bench-cp-test/test_import/../xml")),
            PathBuf::from("/workspace/.bench-cp-test/xml"),
            "`..` must be resolved lexically even when the popped component does not exist"
        );
    }

    #[test]
    fn normalize_lexical_path_preserves_root_when_parent_components_escape() {
        assert_eq!(
            normalize_lexical_path(Path::new("/../workspace/./project")),
            PathBuf::from("/workspace/project"),
            "normalization must not turn absolute paths into relative paths"
        );
    }

    #[test]
    fn resolve_at_path_uses_native_path_for_untracked_dirfd_duplicates() {
        let tmp = tempfile::Builder::new()
            .prefix("agentharborfs-interpose-shim-dirfd-")
            .tempdir()
            .expect("tempdir");
        let dir = std::fs::File::open(tmp.path()).expect("open tempdir");
        let native_base = native_dirfd_path(dir.as_raw_fd()).expect("native dirfd path");

        let resolved = resolve_at_path(dir.as_raw_fd(), c"missing/../created.txt");

        assert_eq!(
            resolved,
            normalize_lexical_path(&native_base.join("created.txt")),
            "untracked positive dirfds must still anchor relative *at paths to the fd"
        );
    }

    #[test]
    fn translate_backstore_path_to_workspace_handles_canonical_backstore_paths() {
        let _lock = ENV_GUARD.lock().unwrap();
        let tmp = tempfile::tempdir().expect("tempdir");
        let backstore = tmp.path().join("backstore");
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir_all(&backstore).expect("create backstore");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        set_env_var(
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
            &backstore.to_string_lossy(),
        );
        set_env_var(
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            &workspace.to_string_lossy(),
        );

        assert_eq!(
            translate_backstore_path_to_workspace(&backstore.join("dir/file")),
            workspace.join("dir/file")
        );

        let canonical_backstore = std::fs::canonicalize(&backstore).expect("canonical backstore");
        assert_eq!(
            translate_backstore_path_to_workspace(&canonical_backstore.join("dir/file")),
            workspace.join("dir/file")
        );

        remove_env_var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT");
        remove_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT");
    }

    #[test]
    fn xdg_cache_home_under_backstore_is_native_passthrough() {
        let _lock = ENV_GUARD.lock().unwrap();
        let tmp = tempfile::tempdir().expect("tempdir");
        let backstore = tmp.path().join("backstore");
        let workspace = tmp.path().join("workspace");
        let cache = backstore.join(".bench-cache");
        std::fs::create_dir_all(&cache).expect("create cache");
        std::fs::create_dir_all(&workspace).expect("create workspace");

        set_env_var(
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
            &backstore.to_string_lossy(),
        );
        set_env_var(
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            &workspace.to_string_lossy(),
        );
        set_env_var("XDG_CACHE_HOME", &cache.to_string_lossy());

        assert!(interpose::is_sandbox_tmp_passthrough_path(
            &cache.join("nim/koch_d/generated.c")
        ));
        assert!(interpose::is_sandbox_tmp_passthrough_path(
            cache.parent().expect("cache parent")
        ));
        assert!(interpose::should_passthrough_native_rename_paths(
            &cache.join("nimcache/object.o.tmp"),
            &cache.join("nimcache/object.o")
        ));
        assert!(!interpose::is_sandbox_tmp_passthrough_path(Path::new("/")));
        assert!(!interpose::is_sandbox_tmp_passthrough_path(
            &workspace.join(".bench-cache/nim/koch_d/generated.c")
        ));

        remove_env_var("XDG_CACHE_HOME");
        remove_env_var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT");
        remove_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT");
    }

    #[test]
    fn workspace_under_conventional_tmp_still_routes_through_agentharborfs() {
        let _lock = ENV_GUARD.lock().unwrap();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let workspace = PathBuf::from(format!(
            "/dev/shm/agentharborfs-interpose-workspace-{}-{unique}",
            std::process::id()
        ));
        let native_tmp_sibling = workspace
            .parent()
            .expect("workspace has parent")
            .join("unrelated-native-temp/file.txt");

        set_env_var(
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            &workspace.to_string_lossy(),
        );
        set_env_var("TMPDIR", "/dev/shm");

        let workspace_file_is_native =
            interpose::is_sandbox_tmp_passthrough_path(&workspace.join("dir/file.txt"));
        let launcher_tmp_is_native =
            interpose::is_sandbox_tmp_passthrough_path(&workspace.join(".ah-tmp/socket"));
        let sibling_is_native = interpose::is_sandbox_tmp_passthrough_path(&native_tmp_sibling);
        let ancestor_is_native = interpose::is_sandbox_tmp_passthrough_path(Path::new("/dev/shm"));

        remove_env_var("TMPDIR");
        remove_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT");

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/agentharborfs-interpose-shim");
        std::fs::create_dir_all(&log_dir).expect("create regression log directory");
        let log_path = log_dir.join(format!(
            "workspace-under-conventional-tmp-{}-{unique}.log",
            std::process::id()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create regression log");
        writeln!(
            log,
            "workspace={} workspace_file_is_native={workspace_file_is_native} launcher_tmp_is_native={launcher_tmp_is_native} sibling_is_native={sibling_is_native} ancestor_is_native={ancestor_is_native}",
            workspace.display()
        )
        .expect("write regression log");

        assert!(
            !workspace_file_is_native,
            "an AgentHarborFS workspace below /dev/shm must route through the daemon; log: {}",
            log_path.display()
        );
        assert!(
            launcher_tmp_is_native,
            "the explicit workspace .ah-tmp carveout must remain native; log: {}",
            log_path.display()
        );
        assert!(
            sibling_is_native && ancestor_is_native,
            "unrelated conventional temp paths and workspace ancestors must remain native; log: {}",
            log_path.display()
        );
    }

    #[test]
    fn realpath_normalization_translates_backstore_workspace_sources() {
        let _lock = ENV_GUARD.lock().unwrap();
        let tmp = tempfile::tempdir().expect("tempdir");
        let backstore = tmp.path().join("backstore");
        let workspace = tmp.path().join("workspace");
        std::fs::create_dir_all(backstore.join("lib/system")).expect("create backstore lib");
        std::fs::create_dir_all(&workspace).expect("create workspace");

        set_env_var(
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
            &backstore.to_string_lossy(),
        );
        set_env_var(
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            &workspace.to_string_lossy(),
        );

        let translated =
            interpose::normalize_interpose_realpath(&backstore.join("lib/system/basic_types.nim"));
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/agentharborfs-interpose-shim");
        std::fs::create_dir_all(&log_dir).expect("create regression log directory");
        let log_path = log_dir.join(format!(
            "realpath-backstore-identity-{}-{unique}.log",
            std::process::id()
        ));
        let mut log = std::fs::File::create(&log_path).expect("create regression log");
        writeln!(
            log,
            "backstore={} workspace={} translated={}",
            backstore.display(),
            workspace.display(),
            translated.display()
        )
        .expect("write regression log");

        assert_eq!(
            translated,
            workspace.join("lib/system/basic_types.nim"),
            "successful libc realpath results inside the HostFs upper must be reported as logical workspace paths; log: {}",
            log_path.display()
        );

        remove_env_var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT");
        remove_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT");
    }

    #[test]
    fn realpath_normalization_preserves_backstore_tmp_passthrough() {
        let _lock = ENV_GUARD.lock().unwrap();
        let tmp = tempfile::tempdir().expect("tempdir");
        let backstore = tmp.path().join("backstore");
        let workspace = tmp.path().join("workspace");
        let tmpdir = backstore.join(".ah-tmp");
        std::fs::create_dir_all(&tmpdir).expect("create backstore tmp");
        std::fs::create_dir_all(&workspace).expect("create workspace");

        set_env_var(
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
            &backstore.to_string_lossy(),
        );
        set_env_var(
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            &workspace.to_string_lossy(),
        );
        set_env_var("TMPDIR", &tmpdir.to_string_lossy());

        assert_eq!(
            interpose::normalize_interpose_realpath(&tmpdir.join("compiler-output.o")),
            tmpdir.join("compiler-output.o"),
            "real native temp/cache carveouts must keep their HostFs paths"
        );

        remove_env_var("TMPDIR");
        remove_env_var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT");
        remove_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT");
    }

    #[test]
    fn workspace_ancestors_are_native_metadata_paths() {
        let _lock = ENV_GUARD.lock().unwrap();
        let tmp = tempfile::tempdir().expect("tempdir");
        let workspace = tmp.path().join("workspace");
        let backstore = tmp.path().join("backstore");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        std::fs::create_dir_all(&backstore).expect("create backstore");

        set_env_var(
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            &workspace.to_string_lossy(),
        );
        set_env_var(
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
            &backstore.to_string_lossy(),
        );

        let tmp_parent = tmp.path().parent().expect("tempdir parent");
        assert!(interpose::is_agentharborfs_workspace_ancestor_path(
            Path::new("/")
        ));
        assert!(interpose::is_agentharborfs_workspace_ancestor_path(
            tmp_parent
        ));
        assert!(interpose::is_agentharborfs_workspace_ancestor_path(
            tmp.path()
        ));
        assert!(interpose::is_agentharborfs_workspace_ancestor_path(
            workspace.parent().expect("workspace parent")
        ));
        assert!(!interpose::is_agentharborfs_workspace_ancestor_path(
            &workspace
        ));
        assert!(!interpose::is_agentharborfs_workspace_ancestor_path(
            &workspace.join("src/lib.rs")
        ));
        assert!(!interpose::is_agentharborfs_workspace_ancestor_path(
            &backstore.join("upper/file")
        ));

        remove_env_var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT");
        remove_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT");
    }

    #[test]
    fn close_cleanup_preserves_agentharborfs_control_socket_fd() {
        let _lock = ENV_GUARD.lock().unwrap();
        let mut file = tempfile::tempfile().expect("tempfile");
        let fd = file.as_raw_fd();

        set_control_stream_fd_for_test(fd);
        let cleanup_result = unsafe { interpose::cleanup_before_close_for_test(fd) };
        set_control_stream_fd_for_test(-1);

        assert_eq!(cleanup_result, Some(0));
        file.write_all(b"still-open").expect("control fd guard must not close fd");
    }

    /// Verifies that all executables are allowed when the allowlist environment variable is not set.
    #[test]
    fn allowlist_allows_when_not_set() {
        let _lock = ENV_GUARD.lock().unwrap();
        remove_env_var(ENV_ALLOWLIST);
        let exe = Path::new("/Applications/MyApp.app/Contents/MacOS/MyApp");
        let decision = AllowDecision::from_env(exe);
        assert!(decision.allowed);
        assert!(decision.matched_entry.is_none());
    }

    /// Verifies that an executable is allowed when its basename matches an entry in the allowlist.
    #[test]
    fn allowlist_matches_basename() {
        let _lock = ENV_GUARD.lock().unwrap();
        set_env_var(ENV_ALLOWLIST, "MyApp,OtherApp");
        let exe = Path::new("/Applications/MyApp.app/Contents/MacOS/MyApp");
        let decision = AllowDecision::from_env(exe);
        assert!(decision.allowed);
        assert_eq!(decision.matched_entry.as_deref(), Some("MyApp"));
    }

    /// Verifies that an executable is rejected when its basename does not match any allowlist entry.
    #[test]
    fn allowlist_rejects_non_match() {
        let _lock = ENV_GUARD.lock().unwrap();
        set_env_var(ENV_ALLOWLIST, "OtherApp");
        let exe = Path::new("/Applications/MyApp.app/Contents/MacOS/MyApp");
        let decision = AllowDecision::from_env(exe);
        assert!(!decision.allowed);
        assert!(decision.matched_entry.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn namespace_id_translation_maps_single_id_range() {
        assert_eq!(
            translate_namespace_id_from_map_contents(0, "         0       1000          1\n"),
            Some(1000)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn namespace_id_translation_maps_offset_inside_range() {
        assert_eq!(
            translate_namespace_id_from_map_contents(1002, "      1000      50000       1000\n"),
            Some(50002)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn namespace_id_translation_rejects_unmapped_or_invalid_ids() {
        assert_eq!(
            translate_namespace_id_from_map_contents(2, "         0       1000          1\n"),
            None
        );
        assert_eq!(
            translate_namespace_id_from_map_contents(0, "not a map\n"),
            None
        );
    }

    /// Verifies that the FSEvents path translation stub returns an empty vector for null input.
    #[cfg(target_os = "macos")]
    #[test]
    fn fsevents_translate_paths_stub_implementation() {
        // Test that the translate_fsevent_paths function returns an empty vec
        // indicating that CoreFoundation array manipulation is not yet implemented
        let dummy_cfarray = std::ptr::null_mut();
        let result = translate_fsevent_paths(dummy_cfarray);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    /// Verifies that FSEvents hook functions are properly defined and compile successfully.
    #[cfg(target_os = "macos")]
    #[test]
    fn fsevents_hooks_are_defined() {
        // Test that the FSEvents hooks are compiled and available
        // This is a compile-time test - if the hooks don't exist, this won't compile

        // Note: We can't easily test the actual hook behavior without mocking
        // the CoreFoundation APIs, but we can verify the hook functions are defined
        // by checking that the module compiles successfully with the hooks present.
        // Placeholder removed (clippy::assertions_on_constants). The compile-time presence of hooks is validated by successful compilation of this test.
    }

    /// Set the interpose roots for one `mirror_to_host` case; `None` unsets.
    fn set_interpose_roots(workspace: Option<&Path>, upper: Option<&Path>, view: Option<&Path>) {
        for (key, value) in [
            ("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT", workspace),
            ("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT", upper),
            (ENV_INTERPOSE_BRANCH_VIEW, view),
        ] {
            match value {
                Some(path) => set_env_var(key, &path.to_string_lossy()),
                None => remove_env_var(key),
            }
        }
    }

    /// With no branch view, a namespace operation the daemon applied is
    /// repeated on the caller's path only when that path is the bound
    /// upper: never when the workspace is the baseline, and never when the
    /// bind cannot be proven (`AgentHarborFS-Persistence.md` § The
    /// interpose transport, item 2).
    #[test]
    fn namespace_operations_are_not_mirrored_onto_the_baseline() {
        let _lock = ENV_GUARD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let tmp = tempfile::tempdir().expect("tempdir");
        let workspace = tmp.path().join("workspace");
        let upper = tmp.path().join("upper");
        std::fs::create_dir_all(&workspace).expect("create workspace");
        std::fs::create_dir_all(&upper).expect("create upper");
        let bound = tmp.path().join("bound");
        std::os::unix::fs::symlink(&upper, &bound).expect("name the upper twice");

        // No sandbox bind: the workspace is the baseline.
        set_interpose_roots(Some(&workspace), Some(&upper), None);
        assert!(!mirror_to_host(), "mirrored onto a baseline workspace");
        // Nothing declares an upper, or the upper is missing.
        set_interpose_roots(Some(&workspace), None, None);
        assert!(!mirror_to_host(), "mirrored with no upper declared");
        set_interpose_roots(Some(&workspace), Some(&tmp.path().join("missing")), None);
        assert!(
            !mirror_to_host(),
            "mirrored onto an upper that is not there"
        );
        set_interpose_roots(None, None, None);
        assert!(!mirror_to_host(), "mirrored with no workspace declared");
        // A store-backed session: the core applies it once.
        set_interpose_roots(Some(&upper), Some(&upper), Some(&upper));
        assert!(!mirror_to_host(), "mirrored through a branch view");
        // The workspace path is the upper (the sandbox bound it there).
        set_interpose_roots(Some(&bound), Some(&upper), None);
        assert!(
            mirror_to_host(),
            "the bound upper is no longer kept in step"
        );

        set_interpose_roots(None, None, None);
    }

    #[test]
    fn unknown_directory_identities_never_prove_a_bind() {
        assert!(workspace_is_bound_upper(Some((1, 2)), Some((1, 2))));
        assert!(!workspace_is_bound_upper(Some((1, 2)), Some((1, 3))));
        assert!(!workspace_is_bound_upper(Some((1, 2)), Some((2, 2))));
        assert!(!workspace_is_bound_upper(None, Some((1, 2))));
        assert!(!workspace_is_bound_upper(Some((1, 2)), None));
        assert!(!workspace_is_bound_upper(None, None));
    }

    /// Env var marking the re-executed copy of this test binary that runs
    /// `namespace_hooks_without_a_branch_view_never_change_the_baseline`
    /// alone.
    #[cfg(target_os = "linux")]
    const NAMESPACE_CHILD_ENV: &str = "AGENTHARBORFS_SHIM_NAMESPACE_TEST_CHILD";

    /// The success response the daemon gives for a namespace request, and
    /// the request's name; any other request is answered with an error.
    #[cfg(target_os = "linux")]
    fn namespace_success(request: &Request) -> (&'static str, Response) {
        match request {
            Request::Rename(_) => ("rename", Response::rename()),
            Request::Renameat(_) => ("renameat", Response::renameat()),
            Request::Link(_) => ("link", Response::link()),
            Request::Linkat(_) => ("linkat", Response::linkat()),
            Request::Symlink(_) => ("symlink", Response::symlink()),
            Request::Symlinkat(_) => ("symlinkat", Response::symlinkat()),
            Request::Unlink(_) => ("unlink", Response::unlink()),
            Request::Unlinkat(_) => ("unlinkat", Response::unlinkat()),
            Request::Remove(_) => ("remove", Response::remove()),
            Request::Mkdir(_) => ("mkdir", Response::mkdir()),
            Request::Mkdirat(_) => ("mkdirat", Response::mkdirat()),
            Request::Rmdir(_) => ("rmdir", Response::rmdir()),
            _ => (
                "other",
                Response::error(
                    "not a namespace request".to_string(),
                    Some(libc::EIO as u32),
                ),
            ),
        }
    }

    /// Every namespace hook, with no branch view and the workspace the
    /// baseline (no sandbox bind), sends the operation to the daemon and
    /// does not repeat it on the caller's path: the baseline keeps every
    /// entry it had, and gains none (`AgentHarborFS.md` § Interpose Mode:
    /// Critical Requirements, items 2 and 3).
    ///
    /// The daemon end here is a stub that answers each namespace request
    /// with the daemon's success response and applies nothing. That is the
    /// point of the test: the shim's own behaviour after a daemon success
    /// (whether it also calls the real syscall) is what is under test, and
    /// any change on the host can only have come from the shim. The real
    /// daemon serving the same operations from a real shell is covered by
    /// `agentharborfs-e2e-tests`
    /// (`interpose_without_a_branch_view_leaves_the_baseline_unchanged`).
    ///
    /// The hooks of this crate are live in its own test binary, so the body
    /// runs alone in a re-executed copy of it, where no other test's file
    /// operations reach the stub.
    #[cfg(target_os = "linux")]
    #[test]
    fn namespace_hooks_without_a_branch_view_never_change_the_baseline() {
        use ah_process_output::ReliableOutput;
        use std::io::ErrorKind;
        use std::os::unix::net::UnixStream;

        if std::env::var_os(NAMESPACE_CHILD_ENV).is_none() {
            let exe = std::env::current_exe().expect("test binary path");
            let _env = ENV_GUARD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let output = std::process::Command::new(exe)
                .args([
                    "unix::tests::namespace_hooks_without_a_branch_view_never_change_the_baseline",
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(NAMESPACE_CHILD_ENV, "1")
                .env_remove("AGENTHARBORFS_INTERPOSE_SOCKET")
                .env_remove(ENV_INTERPOSE_BRANCH_VIEW)
                .reliable_output()
                .expect("re-run the test binary");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "the namespace hooks changed the baseline: {}\nstdout:\n{stdout}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        // The baseline, made while the shim is not connected (native).
        let tmp = tempfile::tempdir().expect("tempdir");
        let ws = std::fs::canonicalize(tmp.path()).unwrap().join("workspace");
        let upper = std::fs::canonicalize(tmp.path()).unwrap().join("upper");
        std::fs::create_dir_all(&upper).unwrap();
        for dir in ["sub", "empty", "empty2"] {
            std::fs::create_dir_all(ws.join(dir)).unwrap();
        }
        for file in [
            "base.txt",
            "del.txt",
            "del2.txt",
            "gone.txt",
            "sub/keep.txt",
            "sub/keep2.txt",
            "sub/keep3.txt",
            "sub/keep4.txt",
        ] {
            std::fs::write(ws.join(file), file).unwrap();
        }
        let p =
            |rel: &str| CString::new(ws.join(rel).into_os_string().into_encoded_bytes()).unwrap();
        let dir = std::fs::File::open(&ws).unwrap();
        let dirfd = dir.as_raw_fd();

        let (shim_end, mut daemon_end) = UnixStream::pair().expect("socket pair");
        let daemon = std::thread::spawn(move || {
            let mut seen = Vec::new();
            loop {
                let mut len = [0u8; 4];
                match daemon_end.read_exact(&mut len) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::UnexpectedEof => return seen,
                    Err(e) => panic!("stub daemon read: {e}"),
                }
                let mut msg = vec![0u8; u32::from_le_bytes(len) as usize];
                daemon_end.read_exact(&mut msg).expect("stub daemon read");
                let request = decode_ssz::<Request>(&msg).expect("decode request");
                let (name, response) = namespace_success(&request);
                seen.push(name);
                let bytes = encode_ssz(&response);
                daemon_end.write_all(&(bytes.len() as u32).to_le_bytes()).unwrap();
                daemon_end.write_all(&bytes).unwrap();
            }
        });

        set_interpose_roots(Some(&ws), Some(&upper), None);
        set_env_var("AGENTHARBORFS_INTERPOSE_SOCKET", "/nonexistent/stub.sock");
        *STREAM.lock().unwrap() = Some(Arc::new(Mutex::new(shim_end)));

        // SAFETY: libc calls on NUL-terminated paths; each enters this
        // crate's hook for it.
        let results = unsafe {
            [
                (
                    "rename",
                    libc::rename(p("sub/keep.txt").as_ptr(), p("sub/moved.txt").as_ptr()),
                ),
                (
                    "renameat",
                    libc::renameat(
                        dirfd,
                        c"sub/keep2.txt".as_ptr(),
                        dirfd,
                        c"moved2.txt".as_ptr(),
                    ),
                ),
                (
                    "renameat2",
                    libc::renameat2(
                        dirfd,
                        c"sub/keep3.txt".as_ptr(),
                        dirfd,
                        c"moved3.txt".as_ptr(),
                        0,
                    ),
                ),
                ("unlink", libc::unlink(p("del.txt").as_ptr())),
                ("unlinkat", libc::unlinkat(dirfd, c"del2.txt".as_ptr(), 0)),
                (
                    "unlinkat-dir",
                    libc::unlinkat(dirfd, c"empty2".as_ptr(), libc::AT_REMOVEDIR),
                ),
                ("remove", libc::remove(p("gone.txt").as_ptr())),
                ("mkdir", libc::mkdir(p("newdir").as_ptr(), 0o755)),
                ("mkdirat", libc::mkdirat(dirfd, c"newdir2".as_ptr(), 0o755)),
                ("rmdir", libc::rmdir(p("empty").as_ptr())),
                (
                    "link",
                    libc::link(p("base.txt").as_ptr(), p("hard.txt").as_ptr()),
                ),
                (
                    "linkat",
                    libc::linkat(dirfd, c"base.txt".as_ptr(), dirfd, c"hard2.txt".as_ptr(), 0),
                ),
                (
                    "symlink",
                    libc::symlink(c"base.txt".as_ptr(), p("soft.txt").as_ptr()),
                ),
                (
                    "symlinkat",
                    libc::symlinkat(c"base.txt".as_ptr(), dirfd, c"soft2.txt".as_ptr()),
                ),
            ]
        };

        // A rename flag the daemon cannot carry is refused, not applied.
        // SAFETY: as above.
        let (flagged_rc, flagged_errno) = unsafe {
            let rc = libc::renameat2(
                dirfd,
                c"sub/keep4.txt".as_ptr(),
                dirfd,
                c"moved4.txt".as_ptr(),
                libc::RENAME_NOREPLACE,
            );
            (rc, get_errno())
        };

        // Back to native before looking at the host.
        *STREAM.lock().unwrap() = None;
        remove_env_var("AGENTHARBORFS_INTERPOSE_SOCKET");
        let seen = daemon.join().expect("stub daemon");

        for (name, rc) in results {
            assert_eq!(rc, 0, "{name} failed under the shim");
        }
        assert_eq!(
            (flagged_rc, flagged_errno),
            (-1, libc::EINVAL),
            "a flagged renameat2 was not refused with EINVAL"
        );
        for name in [
            "rename",
            "renameat",
            "unlink",
            "unlinkat",
            "remove",
            "mkdir",
            "mkdirat",
            "rmdir",
            "link",
            "linkat",
            "symlink",
            "symlinkat",
        ] {
            assert!(
                seen.contains(&name),
                "{name} was not sent to the daemon: {seen:?}"
            );
        }
        for kept in [
            "base.txt",
            "del.txt",
            "del2.txt",
            "gone.txt",
            "sub/keep.txt",
            "sub/keep2.txt",
            "sub/keep3.txt",
            "sub/keep4.txt",
            "empty",
            "empty2",
        ] {
            assert!(
                ws.join(kept).exists(),
                "{kept} was removed from the baseline"
            );
        }
        for absent in [
            "sub/moved.txt",
            "moved2.txt",
            "moved3.txt",
            "moved4.txt",
            "newdir",
            "newdir2",
            "hard.txt",
            "hard2.txt",
            "soft.txt",
            "soft2.txt",
        ] {
            assert!(
                std::fs::symlink_metadata(ws.join(absent)).is_err(),
                "{absent} was created in the baseline"
            );
        }
        for name in [
            "sub",
            "moved2.txt",
            "moved3.txt",
            "newdir",
            "hard.txt",
            "soft.txt",
        ] {
            assert!(
                std::fs::symlink_metadata(upper.join(name)).is_err(),
                "{name}: the shim wrote the upper"
            );
        }
        set_interpose_roots(None, None, None);
    }
}

// Interposition implementation for file operations
mod interpose {
    use super::*;
    #[cfg(target_os = "macos")]
    use libc::c_uint;
    use libc::{
        CMSG_DATA, CMSG_FIRSTHDR, CMSG_LEN, CMSG_SPACE, SCM_RIGHTS, SOL_SOCKET, c_char, c_int,
        c_void, gid_t, iovec, mode_t, msghdr, off_t, size_t, ssize_t, timespec, uid_t,
    };
    // Re-export kqueue types from parent scope for use in this module
    #[cfg(target_os = "macos")]
    use super::EVFILT_VNODE;

    // ACL types - these may need to be defined manually for macOS
    #[allow(non_camel_case_types)]
    type acl_type_t = u32;
    #[allow(non_camel_case_types)]
    type acl_t = *mut c_void;

    // attrlist types for getattrlist operations (macOS only)
    #[cfg(target_os = "macos")]
    #[repr(C)]
    #[allow(non_camel_case_types)] // Preserve C struct name required for FFI correctness
    struct attrlist {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    // copyfile types for copyfile operations (macOS only)
    #[cfg(target_os = "macos")]
    #[allow(non_camel_case_types)]
    type copyfile_state_t = *mut c_void;
    #[cfg(target_os = "macos")]
    #[allow(non_camel_case_types)]
    type copyfile_flags_t = u32;

    // Additional type aliases for macOS
    #[cfg(target_os = "macos")]
    #[allow(non_camel_case_types)]
    type u_long = usize;
    #[cfg(target_os = "macos")]
    #[allow(non_camel_case_types)]
    type u_int64_t = u64;
    use std::io::Read;
    use std::mem;

    /// Convert StatData to libc::stat in a platform-aware way.
    ///
    /// macOS and Linux have different stat struct layouts (field types and extra fields).
    fn stat_data_to_libc_stat(stat_data: &StatData, size_override: Option<u64>) -> libc::stat {
        let st_size = size_override.unwrap_or(stat_data.st_size);

        #[cfg(target_os = "macos")]
        {
            libc::stat {
                st_dev: stat_data.st_dev as i32,
                st_ino: stat_data.st_ino,
                st_mode: stat_data.st_mode as u16,
                st_nlink: stat_data.st_nlink as u16,
                st_uid: stat_data.st_uid,
                st_gid: stat_data.st_gid,
                st_rdev: stat_data.st_rdev as i32,
                st_size: st_size as i64,
                st_blksize: stat_data.st_blksize as i32,
                st_blocks: stat_data.st_blocks as i64,
                st_atime: stat_data.st_atime as i64,
                st_atime_nsec: stat_data.st_atime_nsec as i64,
                st_mtime: stat_data.st_mtime as i64,
                st_mtime_nsec: stat_data.st_mtime_nsec as i64,
                st_ctime: stat_data.st_ctime as i64,
                st_ctime_nsec: stat_data.st_ctime_nsec as i64,
                st_birthtime: 0,
                st_birthtime_nsec: 0,
                st_flags: 0,
                st_gen: 0,
                st_lspare: 0,
                st_qspare: [0; 2],
            }
        }

        #[cfg(target_os = "linux")]
        {
            let mut s: libc::stat = unsafe { std::mem::zeroed() };
            s.st_dev = stat_data.st_dev;
            s.st_ino = stat_data.st_ino;
            s.st_mode = stat_data.st_mode;
            s.st_nlink = stat_data.st_nlink as _;
            s.st_uid = stat_data.st_uid;
            s.st_gid = stat_data.st_gid;
            s.st_rdev = stat_data.st_rdev;
            s.st_size = st_size as i64;
            s.st_blksize = stat_data.st_blksize as _;
            s.st_blocks = stat_data.st_blocks as i64;
            s.st_atime = stat_data.st_atime as i64;
            s.st_atime_nsec = stat_data.st_atime_nsec as i64;
            s.st_mtime = stat_data.st_mtime as i64;
            s.st_mtime_nsec = stat_data.st_mtime_nsec as i64;
            s.st_ctime = stat_data.st_ctime as i64;
            s.st_ctime_nsec = stat_data.st_ctime_nsec as i64;
            s
        }
    }

    #[cfg(target_os = "linux")]
    fn stat_data_to_libc_statx(stat_data: &StatData, mask: libc::c_uint) -> libc::statx {
        fn timestamp(sec: u64, nsec: u32) -> libc::statx_timestamp {
            let mut ts: libc::statx_timestamp = unsafe { std::mem::zeroed() };
            ts.tv_sec = sec as i64;
            ts.tv_nsec = nsec;
            ts
        }

        let mut s: libc::statx = unsafe { std::mem::zeroed() };
        s.stx_mask = mask | libc::STATX_BASIC_STATS;
        s.stx_blksize = stat_data.st_blksize;
        s.stx_nlink = stat_data.st_nlink;
        s.stx_uid = stat_data.st_uid;
        s.stx_gid = stat_data.st_gid;
        s.stx_mode = stat_data.st_mode as u16;
        s.stx_ino = stat_data.st_ino;
        s.stx_size = stat_data.st_size;
        s.stx_blocks = stat_data.st_blocks;
        s.stx_attributes_mask = 0;
        s.stx_atime = timestamp(stat_data.st_atime, stat_data.st_atime_nsec);
        s.stx_ctime = timestamp(stat_data.st_ctime, stat_data.st_ctime_nsec);
        s.stx_mtime = timestamp(stat_data.st_mtime, stat_data.st_mtime_nsec);
        s
    }

    #[cfg(target_os = "linux")]
    fn statx_flags_for_fstatat(flags: c_int) -> c_int {
        flags & libc::AT_SYMLINK_NOFOLLOW
    }

    /// Convert StatfsData to libc::statfs in a platform-aware way.
    fn statfs_data_to_libc_statfs(statfs_data: &StatfsData) -> libc::statfs {
        #[cfg(target_os = "macos")]
        {
            libc::statfs {
                f_bsize: statfs_data.f_bsize,
                f_iosize: 0,
                f_blocks: statfs_data.f_blocks,
                f_bfree: statfs_data.f_bfree,
                f_bavail: statfs_data.f_bavail,
                f_files: statfs_data.f_files,
                f_ffree: statfs_data.f_ffree,
                f_fsid: unsafe { std::mem::zeroed() },
                f_owner: 0,
                f_type: 0,
                f_flags: statfs_data.f_flag as u32,
                f_fssubtype: 0,
                f_fstypename: [0; 16],
                f_mntonname: [0; 1024],
                f_mntfromname: [0; 1024],
                f_flags_ext: 0,
                f_reserved: [0; 7],
            }
        }

        #[cfg(target_os = "linux")]
        {
            let mut s: libc::statfs = unsafe { std::mem::zeroed() };
            s.f_bsize = statfs_data.f_bsize as i64;
            s.f_blocks = statfs_data.f_blocks;
            s.f_bfree = statfs_data.f_bfree;
            s.f_bavail = statfs_data.f_bavail;
            s.f_files = statfs_data.f_files;
            s.f_ffree = statfs_data.f_ffree;
            s.f_type = 0;
            s.f_namelen = 255;
            s
        }
    }

    /// Generic function to send a request and receive a response
    /// Send dir_open request and receive directory handle
    fn send_dir_open_request(path: &CStr) -> Result<u64, String> {
        let stream_arc = {
            let stream_guard = STREAM.lock().unwrap();
            log_message(&format!(
                "STREAM.lock() returned: {:?}",
                stream_guard.as_ref().map(|_| "Some(arc)")
            ));
            match stream_guard.as_ref() {
                Some(arc) => {
                    log_message("STREAM found, sending dir_open request");
                    Arc::clone(arc)
                }
                None => {
                    let fail_fast =
                        std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                    if fail_fast {
                        log_message(
                            "STREAM not set but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message(
                            "STREAM not set - returning error for opendir (not connected to AgentHarborFS)",
                        );
                        return Err("not connected to AgentHarborFS control socket".to_string());
                    }
                }
            }
        };

        let path_str = absolutize_path_for_daemon(path);
        let request = Request::dir_open(path_str);

        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .write_all(&ssz_len.to_le_bytes())
                .and_then(|_| stream_guard.write_all(&ssz_bytes))
                .map_err(|e| format!("send dir_open request: {e}"))?;
        }

        // Read response
        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .read_exact(&mut len_buf)
                .map_err(|e| format!("read response length: {e}"))?;
            let msg_len = u32::from_le_bytes(len_buf) as usize;
            msg_buf = vec![0u8; msg_len];
            stream_guard
                .read_exact(&mut msg_buf)
                .map_err(|e| format!("read response: {e}"))?;
        }

        // Decode the response
        let dir_handle = match decode_ssz::<Response>(&msg_buf) {
            Ok(response) => match response {
                Response::DirOpen(dir_response) => {
                    let handle = dir_response.handle;
                    log_message(&format!("received dir handle {}", handle));
                    handle
                }
                Response::Error(err) => {
                    return Err(format!(
                        "daemon error: {}",
                        String::from_utf8_lossy(&err.error)
                    ));
                }
                _ => {
                    return Err("unexpected response type".to_string());
                }
            },
            Err(e) => {
                return Err(format!("decode response failed: {:?}", e));
            }
        };

        Ok(dir_handle)
    }

    /// Send dir_read request and receive directory entries
    fn send_dir_read_request(handle: u64) -> Result<Vec<DirEntry>, String> {
        let stream_arc = {
            let stream_guard = STREAM.lock().unwrap();
            match stream_guard.as_ref() {
                Some(arc) => Arc::clone(arc),
                None => {
                    let fail_fast =
                        std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                    if fail_fast {
                        log_message(
                            "STREAM not set but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message(
                            "STREAM not set - returning error for readdir (not connected to AgentHarborFS)",
                        );
                        return Err("not connected to AgentHarborFS control socket".to_string());
                    }
                }
            }
        };

        let request = Request::dir_read(handle);
        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .write_all(&ssz_len.to_le_bytes())
                .and_then(|_| stream_guard.write_all(&ssz_bytes))
                .map_err(|e| format!("send dir_read request: {e}"))?;
        }

        // Read response
        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .read_exact(&mut len_buf)
                .map_err(|e| format!("read dir_read response length: {e}"))?;
            let msg_len = u32::from_le_bytes(len_buf) as usize;
            msg_buf = vec![0u8; msg_len];
            stream_guard
                .read_exact(&mut msg_buf)
                .map_err(|e| format!("read dir_read response: {e}"))?;
        }

        // Decode the response
        let entries = match decode_ssz::<Response>(&msg_buf) {
            Ok(response) => match response {
                Response::DirRead(dir_read_response) => {
                    log_message(&format!(
                        "received {} directory entries",
                        dir_read_response.entries.len()
                    ));
                    dir_read_response.entries
                }
                Response::Error(err) => {
                    return Err(format!(
                        "daemon error: {}",
                        String::from_utf8_lossy(&err.error)
                    ));
                }
                _ => {
                    return Err("unexpected response type".to_string());
                }
            },
            Err(e) => {
                return Err(format!("decode response failed: {:?}", e));
            }
        };

        Ok(entries)
    }

    /// Send dir_close request
    fn send_dir_close_request(handle: u64) -> Result<(), String> {
        let stream_arc = {
            let stream_guard = STREAM.lock().unwrap();
            match stream_guard.as_ref() {
                Some(arc) => Arc::clone(arc),
                None => {
                    let fail_fast =
                        std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                    if fail_fast {
                        log_message(
                            "STREAM not set but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message(
                            "STREAM not set - returning error for closedir (not connected to AgentHarborFS)",
                        );
                        return Err("not connected to AgentHarborFS control socket".to_string());
                    }
                }
            }
        };

        let request = Request::dir_close(handle);
        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .write_all(&ssz_len.to_le_bytes())
                .and_then(|_| stream_guard.write_all(&ssz_bytes))
                .map_err(|e| format!("send dir_close request: {e}"))?;
        }

        // Read response
        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .read_exact(&mut len_buf)
                .map_err(|e| format!("read dir_close response length: {e}"))?;
            let msg_len = u32::from_le_bytes(len_buf) as usize;
            msg_buf = vec![0u8; msg_len];
            stream_guard
                .read_exact(&mut msg_buf)
                .map_err(|e| format!("read dir_close response: {e}"))?;
        }

        // Decode the response
        match decode_ssz::<Response>(&msg_buf) {
            Ok(response) => match response {
                Response::DirClose(_) => {
                    log_message("received dir_close response");
                    Ok(())
                }
                Response::Error(err) => Err(format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                )),
                _ => Err("unexpected response type".to_string()),
            },
            Err(e) => Err(format!("decode response failed: {:?}", e)),
        }
    }

    /// Send readlink request and receive link target
    fn send_readlink_request(path: &CStr) -> Result<String, String> {
        let stream_arc = {
            let stream_guard = STREAM.lock().unwrap();
            log_message(&format!(
                "STREAM.lock() returned: {:?}",
                stream_guard.as_ref().map(|_| "Some(arc)")
            ));
            match stream_guard.as_ref() {
                Some(arc) => {
                    log_message("STREAM found, sending readlink request");
                    Arc::clone(arc)
                }
                None => {
                    let fail_fast =
                        std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                    if fail_fast {
                        log_message(
                            "STREAM not set but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message(
                            "STREAM not set - returning error for readlink (not connected to AgentHarborFS)",
                        );
                        return Err("not connected to AgentHarborFS control socket".to_string());
                    }
                }
            }
        };

        let path_str = absolutize_path_for_daemon(path);
        let request = Request::readlink(path_str);

        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .write_all(&ssz_len.to_le_bytes())
                .and_then(|_| stream_guard.write_all(&ssz_bytes))
                .map_err(|e| format!("send readlink request: {e}"))?;
        }

        // Read response
        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        {
            let mut stream_guard = stream_arc.lock().unwrap();
            stream_guard
                .read_exact(&mut len_buf)
                .map_err(|e| format!("read response length: {e}"))?;
            let msg_len = u32::from_le_bytes(len_buf) as usize;
            msg_buf = vec![0u8; msg_len];
            stream_guard
                .read_exact(&mut msg_buf)
                .map_err(|e| format!("read response: {e}"))?;
        }

        // Decode the response
        let link_target = match decode_ssz::<Response>(&msg_buf) {
            Ok(response) => match response {
                Response::Readlink(readlink_response) => {
                    let target = String::from_utf8_lossy(&readlink_response.target).into_owned();
                    log_message(&format!("received link target '{}'", target));
                    target
                }
                Response::Error(err) => {
                    return Err(format!(
                        "daemon error: {}",
                        String::from_utf8_lossy(&err.error)
                    ));
                }
                _ => {
                    return Err("unexpected response type".to_string());
                }
            },
            Err(e) => {
                return Err(format!("decode response failed: {:?}", e));
            }
        };

        Ok(link_target)
    }

    /// Receive a response message along with a file descriptor via SCM_RIGHTS.
    /// Returns the message buffer and the received fd (-1 if no fd was passed).
    fn receive_fd_response(
        stream: &UnixStream,
        timeout: Duration,
    ) -> Result<(Vec<u8>, RawFd), String> {
        use std::os::unix::io::AsRawFd;
        use std::time::Instant;

        // First, read the message length (4 bytes) and then the message
        // We use recvmsg to get both the data and the ancillary fd

        // Buffer for the length prefix + a reasonable max message size
        // The daemon sends: 4-byte length prefix + encoded message
        let mut data_buf = vec![0u8; 4096];

        let mut iov = iovec {
            iov_base: data_buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: data_buf.len(),
        };

        // Allocate control message buffer for receiving fd
        let cmsg_space =
            unsafe { CMSG_SPACE(std::mem::size_of::<RawFd>() as libc::c_uint) } as usize;
        let mut cmsg_buf = vec![0u8; cmsg_space];

        let mut msg: msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = cmsg_buf.len() as _;

        let fd = stream.as_raw_fd();
        let deadline = Instant::now() + timeout;
        let bytes_received = loop {
            let now = Instant::now();
            if now >= deadline {
                return Err("recvmsg timed out waiting for fd response".to_string());
            }

            let remaining_ms = (deadline - now).as_millis() as libc::c_int;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_result = unsafe { libc::poll(&mut pfd, 1, remaining_ms) };
            if poll_result < 0 {
                return Err(format!(
                    "poll before recvmsg failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if poll_result == 0 {
                return Err("recvmsg timed out waiting for fd response".to_string());
            }

            let received = unsafe { libc::recvmsg(fd, &mut msg, 0) };
            if received >= 0 {
                break received;
            }

            let error = std::io::Error::last_os_error();
            match error.raw_os_error() {
                Some(errno)
                    if errno == libc::EINTR
                        || errno == libc::EAGAIN
                        || errno == libc::EWOULDBLOCK =>
                {
                    continue;
                }
                _ => return Err(format!("recvmsg failed: {error}")),
            }
        };

        if bytes_received < 4 {
            return Err(format!(
                "received too few bytes: {} (expected at least 4 for length prefix)",
                bytes_received
            ));
        }

        // Parse the length prefix
        let len_bytes: [u8; 4] = data_buf[0..4].try_into().unwrap();
        let msg_len = u32::from_le_bytes(len_bytes) as usize;

        if bytes_received < 4 + msg_len as isize {
            return Err(format!(
                "received incomplete message: got {} bytes, expected {} (4 + {})",
                bytes_received,
                4 + msg_len,
                msg_len
            ));
        }

        // Extract the message (skip length prefix)
        let msg_buf = data_buf[4..4 + msg_len].to_vec();

        // Extract the fd from the control message
        let mut received_fd: RawFd = -1;
        let cmsg = unsafe { CMSG_FIRSTHDR(&msg) };
        if !cmsg.is_null() {
            unsafe {
                if (*cmsg).cmsg_level == SOL_SOCKET && (*cmsg).cmsg_type == SCM_RIGHTS {
                    received_fd = *(CMSG_DATA(cmsg) as *const RawFd);
                    log_message(&format!("received fd {} via SCM_RIGHTS", received_fd));
                }
            }
        }

        Ok((msg_buf, received_fd))
    }

    /// Send fd_open request and receive file descriptor via SCM_RIGHTS
    /// Where the session's branch view serves `path`, a workspace path:
    /// `AGENTHARBORFS_INTERPOSE_BRANCH_VIEW` is the branch's directory on
    /// the view the daemon mounts for a store-backed session
    /// (`specs/AgentHarborFS/AgentHarborFS-Persistence.md` § The interpose
    /// transport, item 2). `None` without a branch view or outside the
    /// workspace.
    fn branch_view_path(path: &Path) -> Option<PathBuf> {
        let view = PathBuf::from(std::env::var_os(ENV_INTERPOSE_BRANCH_VIEW)?);
        let workspace_root =
            PathBuf::from(std::env::var_os("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT")?);
        let rel = normalize_lexical_path(path)
            .strip_prefix(normalize_lexical_path(&workspace_root))
            .ok()?
            .to_path_buf();
        Some(view.join(rel))
    }

    /// Whether the branch has a directory at `path`, by the daemon's `stat`.
    fn branch_has_directory(path: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // Straight to the daemon: inside a hook, libc calls do not re-enter
        // the shim.
        send_stat_request_typed(&cpath)
            .map(|st| (st.st_mode & libc::S_IFMT as u32) == libc::S_IFDIR as u32)
            .unwrap_or(false)
    }

    /// Where [`open_placeholder_directory`] keeps the placeholder.
    fn placeholder_directory_path() -> PathBuf {
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir().join(format!(".agentharborfs-empty-{uid}"))
    }

    /// An empty, read-only directory owned by this user, opened for a
    /// directory the daemon serves itself (see `send_fd_open_request`). It
    /// is `<tmp>/.agentharborfs-empty-<uid>`, made mode 0500 on first use
    /// and refused unless it is a directory this user owns that no one can
    /// write, so an unhooked call through the descriptor lists nothing and
    /// creates nothing.
    fn open_placeholder_directory(flags: c_int) -> Result<RawFd, String> {
        use std::os::unix::ffi::OsStrExt;
        let uid = unsafe { libc::geteuid() };
        let dir = placeholder_directory_path();
        let cdir = CString::new(dir.as_os_str().as_bytes())
            .map_err(|e| format!("invalid placeholder directory path: {e}"))?;
        let _ = stackable_hooks::call_real!(mkdir, cdir.as_ptr(), 0o500);
        let cloexec = flags & libc::O_CLOEXEC;
        let fd = stackable_hooks::call_real!(
            open,
            cdir.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | cloexec,
            0
        );
        if fd < 0 {
            return Err(format!(
                "cannot open the placeholder directory {}: {}",
                dir.display(),
                std::io::Error::last_os_error()
            ));
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let ok = stackable_hooks::call_real!(fstat, fd, &mut st) == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
            && st.st_uid == uid
            && (st.st_mode & 0o222) == 0;
        if !ok {
            let _ = stackable_hooks::call_real!(close, fd);
            return Err(format!(
                "the placeholder directory {} is not an unwritable directory of uid {uid}",
                dir.display()
            ));
        }
        Ok(fd)
    }

    /// Open `path` for the process, through the daemon. When the daemon
    /// declines to forward the open (a directory of a store-backed session,
    /// which has no content of its own), the object is opened on the
    /// mounted branch view instead, for this open only
    /// (`AgentHarborFS.md` § Overlay Mode, "falls back to the mounted
    /// volume"); that still reaches AgentHarborFS.
    fn send_fd_open_request(path: &CStr, flags: c_int, mode: mode_t) -> Result<RawFd, String> {
        use std::os::unix::ffi::OsStrExt;
        match send_fd_open_request_to_daemon(path, flags, mode) {
            Err(err) if err.contains("ForwardingUnavailable") => {
                let absolute = absolutize_path_for_daemon(path);
                let Some(view_path) = branch_view_path(Path::new(&absolute)) else {
                    // No branch view: a directory of a store-backed session
                    // is served by the daemon (`DirOpen` / `DirRead`) through
                    // the shim's `fdopendir`, `*at` and `fchdir` hooks, which
                    // resolve the descriptor by its logical path. The
                    // descriptor itself is an empty, read-only placeholder
                    // directory, so nothing unhooked reaches the baseline
                    // through it (`AgentHarborFS-Persistence.md` § The
                    // interpose transport, item 2).
                    if (flags & (libc::O_WRONLY | libc::O_RDWR)) != 0 {
                        return Err(err);
                    }
                    let fd = open_placeholder_directory(flags)?;
                    with_dirfd_mapping(|mapping| {
                        mapping.set_path(fd, normalize_lexical_path(Path::new(&absolute)));
                    });
                    log_message(&format!(
                        "fd_open declined with no branch view; {} is served by the daemon through placeholder fd {}",
                        absolute, fd
                    ));
                    return Ok(fd);
                };
                let view_cpath = CString::new(view_path.as_os_str().as_bytes())
                    .map_err(|e| format!("invalid branch view path: {e}"))?;
                let fd =
                    stackable_hooks::call_real!(open, view_cpath.as_ptr(), flags, mode as c_int);
                if fd < 0 {
                    return Err(format!(
                        "open on the branch view failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
                log_message(&format!(
                    "fd_open declined; opened {} on the branch view as fd {}",
                    absolute, fd
                ));
                Ok(fd)
            }
            other => other,
        }
    }

    fn send_fd_open_request_to_daemon(
        path: &CStr,
        flags: c_int,
        mode: mode_t,
    ) -> Result<RawFd, String> {
        if let Some(errno) = invalid_path_argument_errno(path) {
            return Err(format!(
                "invalid empty path argument: {}",
                std::io::Error::from_raw_os_error(errno)
            ));
        }

        let stream_arc = {
            let stream_guard = STREAM.lock().unwrap();
            log_message(&format!(
                "STREAM.lock() returned: {:?}",
                stream_guard.as_ref().map(|_| "Some(arc)")
            ));
            match stream_guard.as_ref() {
                Some(arc) => {
                    log_message("STREAM found, sending fd_open request");
                    Arc::clone(arc)
                }
                None => {
                    let fail_fast =
                        std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                    if fail_fast {
                        log_message(
                            "STREAM not set but AGENTHARBORFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message(
                            "STREAM not set - returning error for fd_open (not connected to AgentHarborFS)",
                        );
                        return Err("not connected to AgentHarborFS control socket".to_string());
                    }
                }
            }
        };

        let path_str = absolutize_path_for_daemon(path);
        // A created file gets `mode & ~umask`, as `open(2)` gives it
        // (<https://man7.org/linux/man-pages/man2/open.2.html>); the daemon
        // creates it with the mode it is sent, like `mkdir` and `mkfifo`.
        let mode = if (flags & libc::O_CREAT) != 0 {
            mode & !get_umask()
        } else {
            mode
        };
        let request = Request::fd_open(path_str, flags as u32, mode as u32);

        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        // Hold the stream lock for the entire request-response cycle. Releasing
        // it between the fd_open write and SCM_RIGHTS recvmsg lets another hook
        // request interleave on the same socket and consume the wrong response.
        //
        // Send request with explicit flush to ensure data reaches daemon.
        let write_timeout = daemon_write_timeout();
        let response_timeout = daemon_response_timeout();
        let (msg_buf, received_fd) = {
            let mut stream_guard = stream_arc.lock().unwrap();
            write_all_with_timeout(&mut stream_guard, &ssz_len.to_le_bytes(), write_timeout)
                .and_then(|_| write_all_with_timeout(&mut stream_guard, &ssz_bytes, write_timeout))
                .and_then(|_| stream_guard.flush())
                .map_err(|e| format!("send fd_open request: {e}"))?;

            receive_fd_response(&stream_guard, response_timeout)?
        };

        // Decode the response
        match decode_ssz::<Response>(&msg_buf) {
            Ok(response) => match response {
                Response::FdOpen(fd_response) => {
                    log_message(&format!(
                        "received fd_open response (path={}, handle_token={}, received_fd={})",
                        path.to_string_lossy(),
                        fd_response.fd,
                        received_fd
                    ));
                    // Use the fd received via SCM_RIGHTS, not the one in the message
                    if received_fd < 0 {
                        return Err("no file descriptor received via SCM_RIGHTS".to_string());
                    }
                    // Store mapping: local fd → daemon handle token
                    // The token is used for fd-based operations (fstat, fchmod, fchown, ftruncate)
                    if fd_response.fd != 0 {
                        let previous =
                            FD_HANDLE_MAP.lock().unwrap().insert(received_fd, fd_response.fd);
                        if let Some(old_token) = previous {
                            log_message(&format!(
                                "fd_open replaced stale daemon handle {} for fd {}",
                                old_token, received_fd
                            ));
                        }
                    }
                    Ok(received_fd)
                }
                Response::Error(err) => Err(format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                )),
                _ => Err("unexpected response type".to_string()),
            },
            Err(e) => Err(format!("decode response failed: {:?}", e)),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ah_process_output::ReliableOutput;

        /// A filled `dirent` names the entry by its NUL-terminated
        /// `d_name` and, on macOS, by `d_namlen` too, whatever the buffer
        /// held before (a caller's `readdir_r` buffer is not zeroed).
        #[test]
        fn a_filled_dirent_carries_the_name_length() {
            // SAFETY: an all-ones `dirent` is a valid (garbage) buffer.
            let mut dirent: libc::dirent = unsafe { std::mem::zeroed() };
            unsafe {
                std::ptr::write_bytes(
                    &mut dirent as *mut libc::dirent as *mut u8,
                    0xff,
                    std::mem::size_of::<libc::dirent>(),
                )
            };
            let entry = DirEntry {
                name: b"tools".to_vec(),
                kind: 1,
                len: 0,
                link_kind: 0,
                file_index: 0,
                attributes: 0,
                windows: None,
            };
            fill_dirent_from_daemon_entry(&mut dirent, &entry, 0).unwrap();
            let name = unsafe { std::ffi::CStr::from_ptr(dirent.d_name.as_ptr()) };
            assert_eq!(name.to_bytes(), b"tools");
            assert_eq!(dirent.d_type, libc::DT_DIR);
            #[cfg(target_os = "macos")]
            assert_eq!(dirent.d_namlen, 5);
        }

        #[test]
        fn passthrough_to_libc_accepts_system_paths() {
            assert!(should_passthrough_path_to_libc("/proc/self/exe"));
            assert!(should_passthrough_path_to_libc("/nix/store/example"));
            assert!(!should_passthrough_path_to_libc("/workspace/project/file"));
        }

        #[test]
        fn passthrough_to_libc_accepts_launcher_tmp_paths() {
            let _lock = super::super::ENV_GUARD.lock().unwrap();
            super::super::set_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT", "/workspace");
            super::super::remove_env_var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT");
            super::super::set_env_var("TMPDIR", "/workspace/.ah-tmp");
            super::super::remove_env_var("TEMP");
            super::super::remove_env_var("TMP");

            assert!(should_passthrough_path_to_libc(
                "/workspace/.ah-tmp/recorder.sock"
            ));
            assert!(!should_passthrough_path_to_libc("/workspace/project/file"));

            super::super::remove_env_var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT");
            super::super::remove_env_var("TMPDIR");
        }

        /// Verifies that an empty pathname is rejected locally before any daemon lookup.
        #[test]
        fn fd_open_rejects_empty_path_before_socket_lookup() {
            let err = send_fd_open_request(c"", libc::O_RDONLY, 0)
                .expect_err("empty path must be rejected before daemon forwarding");

            assert!(
                err.contains("invalid empty path argument"),
                "unexpected error: {err}"
            );
            assert!(
                err.contains("No such file or directory"),
                "unexpected errno mapping: {err}"
            );
        }

        /// Verifies that non-empty pathnames still pass local validation.
        #[test]
        fn non_empty_path_arguments_are_forwardable() {
            assert_eq!(invalid_path_argument_errno(c"/"), None);
            assert_eq!(invalid_path_argument_errno(c"file.txt"), None);
        }

        #[test]
        fn daemon_timeout_env_parser_uses_safe_bounds() {
            let parse = |value: Option<&str>| {
                parse_daemon_timeout_ms(value.map(std::ffi::OsString::from), 10_000)
            };

            assert_eq!(parse(None), 10_000);
            assert_eq!(parse(Some("not-a-number")), 10_000);
            assert_eq!(parse(Some("99")), 10_000);
            assert_eq!(parse(Some("2500")), 2_500);
            assert_eq!(parse(Some("999999")), 300_000);
        }

        /// Env var marking the re-executed copy of this test binary that runs
        /// a umask test body under a known umask (see `run_under_umask`).
        const UMASK_CHILD_ENV: &str = "AGENTHARBORFS_SHIM_UMASK_TEST_CHILD";
        const CHILD_UMASK: u32 = 0o027;

        /// Run `test_name` again in a fresh copy of this test binary whose
        /// umask is `CHILD_UMASK`, alone, and require it to pass. Returns
        /// `true` in that child, where the caller runs the real body. The
        /// umask is set by `sh` before exec so this (multi-threaded) harness
        /// never changes its own.
        fn run_under_umask(test_name: &str) -> bool {
            if std::env::var_os(UMASK_CHILD_ENV).is_some() {
                return true;
            }
            let exe = std::env::current_exe().expect("test binary path");
            let full_name = format!(
                "{}::{test_name}",
                module_path!().split_once("::").map(|(_, rest)| rest).unwrap_or(module_path!())
            );
            // The child inherits this process's environment, which other tests
            // here change temporarily (`TMPDIR` among it) under `ENV_GUARD`.
            let _env =
                super::super::ENV_GUARD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let output = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("umask {CHILD_UMASK:03o} && exec \"$0\" \"$@\""))
                .arg(exe)
                .args([
                    full_name.as_str(),
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(UMASK_CHILD_ENV, "1")
                .reliable_output()
                .expect("re-run the test binary under a known umask");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{full_name} failed under umask {CHILD_UMASK:03o}: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                output.status
            );
            false
        }

        /// Create `path` with mode 0666 and return the mode it was given,
        /// bypassing this crate's own `open` hooks on Linux.
        fn create_probe_file(path: &CStr) -> u32 {
            #[cfg(target_os = "linux")]
            // SAFETY: raw syscalls on a NUL-terminated path and a local stat.
            let mode = unsafe {
                let fd = libc::syscall(
                    libc::SYS_openat,
                    libc::AT_FDCWD,
                    path.as_ptr(),
                    libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_CLOEXEC,
                    0o666,
                ) as c_int;
                assert!(
                    fd >= 0,
                    "create probe file: {}",
                    std::io::Error::last_os_error()
                );
                let mut st: libc::stat = std::mem::zeroed();
                assert_eq!(libc::syscall(libc::SYS_fstat, fd, &mut st), 0);
                libc::syscall(libc::SYS_close, fd);
                assert_eq!(
                    libc::syscall(libc::SYS_unlinkat, libc::AT_FDCWD, path.as_ptr(), 0),
                    0
                );
                st.st_mode
            };
            #[cfg(target_os = "macos")]
            // SAFETY: libc calls on a NUL-terminated path and a local stat.
            let mode = unsafe {
                let fd = libc::open(
                    path.as_ptr(),
                    libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_CLOEXEC,
                    0o666 as c_int,
                );
                assert!(
                    fd >= 0,
                    "create probe file: {}",
                    std::io::Error::last_os_error()
                );
                let mut st: libc::stat = std::mem::zeroed();
                assert_eq!(libc::fstat(fd, &mut st), 0);
                libc::close(fd);
                assert_eq!(libc::unlink(path.as_ptr()), 0);
                st.st_mode
            };
            mode as u32 & 0o777
        }

        fn octal_list(modes: &[u32]) -> String {
            let shown: Vec<String> =
                modes.iter().take(8).map(|mode| format!("{mode:03o}")).collect();
            shown.join(", ")
        }

        #[test]
        fn status_umask_line_is_parsed() {
            let status = b"Name:\tcat\nUmask:\t0027\nState:\tR (running)\n";
            assert_eq!(parse_status_umask(status), Some(0o027));
            assert_eq!(parse_status_umask(b"Umask:\t0000\n"), Some(0));
            assert_eq!(parse_status_umask(b"Umask:\t0777"), Some(0o777));
            // Kernels before 4.7 have no Umask line.
            assert_eq!(parse_status_umask(b"Name:\tcat\nState:\tR\n"), None);
            assert_eq!(parse_status_umask(b"Umask:\tzz\n"), None);
            assert_eq!(parse_status_umask(b"Umask:\t1777\n"), None);
        }

        /// Security regression: reading the umask used to set it to 0 for a
        /// moment, so a file another thread created in that window was
        /// world-writable. Hammer `get_umask` from one thread while this one
        /// creates files, and require every file to get exactly the mode the
        /// real umask allows.
        #[test]
        fn reading_the_umask_never_widens_files_created_concurrently() {
            if !run_under_umask("reading_the_umask_never_widens_files_created_concurrently") {
                return;
            }
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

            let dir = tempfile::tempdir().expect("tempdir");
            let path = CString::new(dir.path().join("probe").to_string_lossy().as_bytes())
                .expect("probe path");
            let expected = 0o666 & !CHILD_UMASK;
            let stop = Arc::new(AtomicBool::new(false));
            let reads = Arc::new(AtomicUsize::new(0));
            let reader = {
                let stop = Arc::clone(&stop);
                let reads = Arc::clone(&reads);
                std::thread::spawn(move || {
                    let mut wrong = Vec::new();
                    while !stop.load(Ordering::Relaxed) {
                        let mask = get_umask() as u32;
                        if mask != CHILD_UMASK && wrong.len() < 8 {
                            wrong.push(mask);
                        }
                        reads.fetch_add(1, Ordering::Relaxed);
                    }
                    wrong
                })
            };
            // Wait for the reader to be running before creating files.
            let start = std::time::Instant::now();
            while reads.load(Ordering::Relaxed) == 0 {
                assert!(
                    start.elapsed() < Duration::from_secs(60),
                    "reader thread never ran"
                );
                std::thread::yield_now();
            }

            let mut widened = Vec::new();
            let mut created = 0usize;
            let start = std::time::Instant::now();
            while created < 20_000 && start.elapsed() < Duration::from_secs(3) {
                let mode = create_probe_file(&path);
                if mode != expected {
                    widened.push(mode);
                }
                created += 1;
            }
            stop.store(true, Ordering::Relaxed);
            let wrong_reads = reader.join().expect("reader thread");

            assert!(
                widened.is_empty(),
                "{} of {created} files created while another thread read the umask got a \
                 mode other than {expected:03o}: {}",
                widened.len(),
                octal_list(&widened)
            );
            assert!(
                wrong_reads.is_empty(),
                "get_umask returned {}, expected {CHILD_UMASK:03o}",
                octal_list(&wrong_reads)
            );
        }

        /// `umask()` calls made through the interposed symbol are reflected
        /// by `get_umask` (on macOS that tracking is the only source).
        #[test]
        fn interposed_umask_calls_are_reflected_by_get_umask() {
            if !run_under_umask("interposed_umask_calls_are_reflected_by_get_umask") {
                return;
            }
            assert_eq!(get_umask() as u32, CHILD_UMASK);
            // SAFETY: the exported dispatcher for the `umask` hook chain.
            let previous = unsafe { __stackable_dispatch_umask(0o077) };
            assert_eq!(previous as u32, CHILD_UMASK);
            assert_eq!(get_umask() as u32, 0o077);
            assert_eq!(
                probe_umask_in_child(),
                Some(0o077),
                "the kernel umask changed too"
            );
            // SAFETY: as above.
            let previous = unsafe { __stackable_dispatch_umask(CHILD_UMASK as mode_t) };
            assert_eq!(previous as u32, 0o077);
            assert_eq!(get_umask() as u32, CHILD_UMASK);
        }

        /// The forked probe used when the process is already multi-threaded
        /// reports the inherited umask and leaves this process's alone.
        #[test]
        fn forked_probe_reads_the_umask_without_changing_it() {
            if !run_under_umask("forked_probe_reads_the_umask_without_changing_it") {
                return;
            }
            let threads: Vec<_> = (0..2)
                .map(|_| std::thread::spawn(|| std::thread::sleep(Duration::from_millis(200))))
                .collect();
            assert!(!process_is_single_threaded());
            for _ in 0..50 {
                assert_eq!(probe_umask_in_child(), Some(CHILD_UMASK));
            }
            assert_eq!(get_umask() as u32, CHILD_UMASK);
            for thread in threads {
                thread.join().expect("idle thread");
            }
        }

        #[test]
        fn reconnect_reentrant_requests_are_graceful_fallbacks() {
            let err = connection_error(ERR_RECONNECT_IN_PROGRESS.to_string());

            assert!(matches!(err, InterposeError::NeverConnected(_)));
        }

        #[test]
        fn device_paths_bypass_daemon_even_when_writable() {
            assert!(
                should_fastpath_open("/dev/null", libc::O_WRONLY | libc::O_CREAT),
                "/dev/null redirection must not be routed through AgentHarborFS overlay policy"
            );
            assert!(
                should_fastpath_open("/dev/tty", libc::O_RDWR),
                "/dev/tty should remain a real device open"
            );
            assert!(
                should_fastpath_open("/dev/fd/1", libc::O_WRONLY),
                "/dev/fd streams should remain real descriptor aliases"
            );
            assert!(
                !should_fastpath_open("/dev/not-a-standard-device", libc::O_WRONLY),
                "do not turn arbitrary /dev paths into writable passthroughs"
            );
        }

        #[test]
        fn nix_metadata_roots_are_system_passthrough_paths() {
            assert!(is_system_passthrough_path("/nix"));
            assert!(is_system_passthrough_path("/nix/store"));
            assert!(is_system_passthrough_path("/nix/store/abcd-clang"));
            assert!(is_system_passthrough_path(
                "/nix/var/nix/profiles/default/bin/cc"
            ));
            assert!(
                !is_system_passthrough_path("/workspace/nix/store/file"),
                "only absolute host Nix paths should bypass the daemon"
            );
        }

        #[test]
        fn sandbox_tmp_paths_bypass_daemon_for_compiler_scratch() {
            assert!(
                should_fastpath_open("/tmp/cc123.s", libc::O_WRONLY | libc::O_CREAT),
                "compiler scratch files under the sandbox tmpfs must stay kernel-visible"
            );
            assert!(
                should_fastpath_open("/var/tmp/tool-cache", libc::O_RDWR | libc::O_CREAT),
                "/var/tmp is a conventional sandbox scratch carve-out"
            );
            assert!(
                should_fastpath_open("/dev/shm/probe", libc::O_RDWR | libc::O_CREAT),
                "/dev/shm scratch should not be routed through the workspace daemon"
            );
            assert!(
                !should_fastpath_open("/tmpdir/cc123.s", libc::O_WRONLY | libc::O_CREAT),
                "tmp path matching must be component-aware"
            );
        }

        #[test]
        fn rename_preflight_detects_raw_dot_leaf_components() {
            assert!(raw_path_leaf_is_dot_component(c"/workspace/dir/."));
            assert!(raw_path_leaf_is_dot_component(c"/workspace/dir/.."));
            assert!(raw_path_leaf_is_dot_component(c"relative/."));
            assert!(raw_path_leaf_is_dot_component(c"relative/.."));
            assert!(
                !raw_path_leaf_is_dot_component(c"/workspace/dir/../file"),
                "intermediate parent components remain daemon-resolved"
            );
            assert!(!raw_path_leaf_is_dot_component(c"/workspace/dir/file"));
        }

        /// Regression test for bench-nim koch-boot's `mkdir -p` chain:
        /// the chdir hook must compute the new cwd from string ops only,
        /// not via `Path::canonicalize`. canonicalize re-enters the shim's
        /// hooked stat/open and silently falls back to the original
        /// relative path on failure — leaving the shim tracking
        /// "nim-bootstrap" instead of
        /// "/home/.../nim-bootstrap". Subsequent `absolutize_path_for_daemon`
        /// joins a relative-cwd with a relative-path, and the daemon
        /// resolves the result against its own process cwd, producing
        /// arbitrary paths outside the workspace.
        ///
        /// GNU `mkdir -p /a/b/c/d` walks each component with
        /// `chdir(/a)` → `chdir(b)` → `chdir(c)` → `mkdir(d)`. The
        /// shim must reconstruct `/a/b/c` purely from the inputs.
        #[test]
        fn compute_chdir_target_absolutises_relative_targets() {
            let cwd = PathBuf::from("/home");
            assert_eq!(
                compute_chdir_target(&cwd, Path::new("zahary")),
                PathBuf::from("/home/zahary"),
                "relative target must be joined onto current absolute cwd"
            );
        }

        #[test]
        fn compute_chdir_target_uses_absolute_target_verbatim() {
            let cwd = PathBuf::from("/home/zahary");
            assert_eq!(
                compute_chdir_target(&cwd, Path::new("/tmp")),
                PathBuf::from("/tmp"),
                "absolute target must replace cwd entirely"
            );
        }

        #[test]
        fn compute_chdir_target_normalises_dot_components() {
            let cwd = PathBuf::from("/a/b");
            assert_eq!(
                compute_chdir_target(&cwd, Path::new("./c")),
                PathBuf::from("/a/b/c"),
                "leading `./` must be dropped"
            );
        }

        #[test]
        fn compute_chdir_target_resolves_parent_components() {
            let cwd = PathBuf::from("/a/b/c");
            assert_eq!(
                compute_chdir_target(&cwd, Path::new("../d")),
                PathBuf::from("/a/b/d"),
                "`..` must pop a component from cwd"
            );
            assert_eq!(
                compute_chdir_target(&cwd, Path::new("../../e")),
                PathBuf::from("/a/e"),
                "chained `..` must pop multiple components"
            );
        }

        #[test]
        fn compute_chdir_target_walking_mkdir_p() {
            // Reproduces the mkdir -p strace pattern:
            //   chdir("/home") chdir("zahary") chdir("blocksense") ...
            // Each step must produce an absolute path so that the next
            // chdir's relative join sees the right anchor and the
            // eventual mkdir of the leaf hits the right absolute path.
            let mut cwd = PathBuf::from("/start");
            for component in &["/home", "zahary", "blocksense", "agent-harbor"] {
                cwd = compute_chdir_target(&cwd, Path::new(component));
            }
            assert_eq!(
                cwd,
                PathBuf::from("/home/zahary/blocksense/agent-harbor"),
                "walking chdir chain must build absolute path correctly"
            );
        }
    }

    /// Send file descriptor via SCM_RIGHTS (for testing/debugging)
    #[allow(dead_code)]
    fn send_fd_response(stream: &UnixStream, fd: RawFd) -> Result<(), String> {
        let response = Response::fd_open(fd as u32);

        let ssz_bytes = encode_ssz(&response);
        let ssz_len = ssz_bytes.len() as u32;

        // Send response with file descriptor via SCM_RIGHTS
        let len_bytes = ssz_len.to_le_bytes();
        let mut iov = iovec {
            iov_base: len_bytes.as_ptr() as *mut libc::c_void,
            iov_len: 4,
        };

        let mut msg: msghdr = unsafe { mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;

        let cmsg_space = unsafe { CMSG_SPACE(mem::size_of::<RawFd>() as libc::c_uint) } as usize;
        let mut cmsg_buf = vec![0u8; cmsg_space];
        msg.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = cmsg_space as _;

        let cmsg = unsafe { CMSG_FIRSTHDR(&msg) };
        if cmsg.is_null() {
            return Err("failed to get control message header".to_string());
        }

        unsafe {
            (*cmsg).cmsg_len = CMSG_LEN(mem::size_of::<RawFd>() as libc::c_uint) as _;
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            *(CMSG_DATA(cmsg) as *mut RawFd) = fd;
        }

        let result = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, 0) };
        if result < 0 {
            return Err(format!(
                "sendmsg failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        Ok(())
    }

    /// Interposed open function (fd_open + fd tracking)
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    /// Returns true when this open should bypass the daemon entirely
    /// and go straight to libc. We do this for read-only opens of
    /// system-immutable paths (Nix store, runtime system, package
    /// profiles, kernel virtual fs). These paths are world-readable,
    /// never modified by the workload, and routing them through the
    /// daemon (a) round-trips every dynamic library / header lookup
    /// through an IPC channel and (b) returns SCM_RIGHTS-passed fds
    /// whose state has caused ELF readers (notably binutils ld
    /// processing libc.so.6's DT_NEEDED ld-linux.so.2) to silently
    /// miss the dynamic symbol table, surfacing as
    /// `undefined reference to *_dl_audit_preinit@GLIBC_PRIVATE`-style
    /// link errors. Falling through to libc gives the kernel the
    /// exact file the sandbox's mount namespace exposes, which is the
    /// same host inode the daemon would have opened anyway — just
    /// without the IPC round-trip.
    fn should_fastpath_device_open(path_str: &str) -> bool {
        path_str == "/dev/null"
            || path_str == "/dev/zero"
            || path_str == "/dev/random"
            || path_str == "/dev/urandom"
            || path_str == "/dev/tty"
            || path_str == "/dev/stdin"
            || path_str == "/dev/stdout"
            || path_str == "/dev/stderr"
            || path_str.starts_with("/dev/fd/")
    }

    pub(super) fn is_sandbox_tmp_passthrough_path(path: &Path) -> bool {
        let normalized_path = normalize_lexical_path(path);

        // A workspace may itself live below a conventional temporary root. This is
        // common in test runners (and in ephemeral CI workspaces), where TMPDIR is
        // deliberately placed on tmpfs. The logical workspace must win over the
        // broad `/tmp`/`/dev/shm` native carveout; otherwise open(2) creates a file
        // on the host while a later path operation such as link(2) is sent to the
        // AgentHarborFS daemon, which correctly reports ENOENT for the missing overlay
        // entry. Keep only the launcher's explicit `.ah-tmp` directory native.
        if is_configured_native_tmp_path(&normalized_path) {
            return true;
        }
        let workspace_root = std::env::var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT")
            .ok()
            .map(|root| normalize_lexical_path(Path::new(&root)));
        if workspace_root
            .as_ref()
            .is_some_and(|root| normalized_path == *root || normalized_path.starts_with(root))
        {
            return false;
        }

        if is_conventional_sandbox_tmp_path(&normalized_path) {
            return true;
        }

        // A process `ah branch exec` bound to an interpose branch is isolated
        // from its source only: everything outside the workspace is the
        // host's (`specs/CLI/snapshot.md` § `ah branch exec`, "The binding is
        // filesystem isolation only"). Its launcher says so, and those paths
        // are served natively, with the host's identities, rather than
        // through the daemon (whose descriptors for them are placeholders or
        // copies, so a component-by-component `openat` walk that checks
        // `fstat` against `fstatat`, as `ah`'s own log directory does, saw
        // a different directory).
        if host_paths_outside_workspace() && !is_agentharborfs_workspace_path(&normalized_path) {
            return true;
        }

        false
    }

    /// Whether the launcher declared every path outside the workspace the
    /// host's (`AGENTHARBORFS_INTERPOSE_HOST_OUTSIDE_WORKSPACE=1`, set by
    /// `ah branch exec`; never by a sandbox, which confines those paths).
    fn host_paths_outside_workspace() -> bool {
        std::env::var_os("AGENTHARBORFS_INTERPOSE_HOST_OUTSIDE_WORKSPACE").is_some_and(|v| v == "1")
    }

    /// Return whether a path belongs to a launcher-owned native temp/cache root.
    ///
    /// This deliberately excludes the broad `/tmp` and `/dev/shm` rule. Known
    /// AgentHarborFS backstores often live below those roots, and their paths still
    /// need to be translated back to the logical workspace identity by APIs
    /// such as `realpath(3)`.
    fn is_configured_native_tmp_path(normalized_path: &Path) -> bool {
        let workspace_root = std::env::var("AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT")
            .ok()
            .map(|root| normalize_lexical_path(Path::new(&root)));
        let workspace_tmp = workspace_root
            .as_ref()
            .map(|root| normalize_lexical_path(&root.join(".ah-tmp")));
        if workspace_tmp
            .as_ref()
            .is_some_and(|tmp| normalized_path == *tmp || normalized_path.starts_with(tmp))
        {
            return true;
        }

        let backstore_root = std::env::var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT")
            .ok()
            .map(|root| normalize_lexical_path(Path::new(&root)));
        let backstore_tmp = std::env::var("AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT")
            .ok()
            .map(|root| normalize_lexical_path(&Path::new(&root).join(".ah-tmp")));

        ["TMPDIR", "TEMP", "TMP", "XDG_CACHE_HOME"]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .map(|value| normalize_lexical_path(Path::new(&value)))
            .any(|tmp| {
                let is_under_backstore = backstore_root
                    .as_ref()
                    .is_some_and(|root| tmp == *root || tmp.starts_with(root.as_path()));
                let is_launcher_tmp = workspace_tmp.as_ref() == Some(&tmp)
                    || backstore_root.as_ref() == Some(&tmp)
                    || backstore_tmp.as_ref() == Some(&tmp)
                    || is_under_backstore;
                let is_tmp_ancestor =
                    normalized_path != Path::new("/") && tmp.starts_with(normalized_path);
                is_launcher_tmp
                    && (normalized_path == tmp
                        || normalized_path.starts_with(tmp.as_path())
                        || is_tmp_ancestor)
            })
    }

    fn is_conventional_sandbox_tmp_path(path: &Path) -> bool {
        ["/tmp", "/var/tmp", "/dev/shm"]
            .into_iter()
            .map(Path::new)
            .any(|root| path == root || path.starts_with(root))
    }

    fn agentharborfs_workspace_roots() -> Vec<PathBuf> {
        [
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
            "AGENTHARBORFS_INTERPOSE_BACKSTORE_ROOT",
        ]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .flat_map(|value| {
            let root = normalize_lexical_path(Path::new(&value));
            let canonical_root =
                std::fs::canonicalize(&root).ok().map(|path| normalize_lexical_path(&path));
            std::iter::once(root).chain(canonical_root).collect::<Vec<_>>()
        })
        .collect()
    }

    fn is_agentharborfs_workspace_path(path: &Path) -> bool {
        let normalized_path = normalize_lexical_path(path);

        agentharborfs_workspace_roots()
            .into_iter()
            .any(|root| normalized_path == root || normalized_path.starts_with(root.as_path()))
    }

    pub(super) fn is_agentharborfs_workspace_ancestor_path(path: &Path) -> bool {
        let normalized_path = normalize_lexical_path(path);

        agentharborfs_workspace_roots()
            .into_iter()
            .filter(|root| root != &normalized_path)
            .any(|root| root.starts_with(normalized_path.as_path()))
    }

    fn is_agentharborfs_native_metadata_path(path: &Path) -> bool {
        is_sandbox_tmp_passthrough_path(path) || is_agentharborfs_workspace_ancestor_path(path)
    }

    fn is_agentharborfs_native_metadata_or_system_path(path: &Path) -> bool {
        let path_str = path.to_string_lossy();
        is_system_passthrough_path(&path_str) || is_agentharborfs_native_metadata_path(path)
    }

    fn is_agentharborfs_native_mkdir_path(path: &Path) -> bool {
        is_sandbox_tmp_passthrough_path(path) || is_agentharborfs_workspace_ancestor_path(path)
    }

    fn is_agentharborfs_native_mutation_path(path: &Path) -> bool {
        is_sandbox_tmp_passthrough_path(path)
    }

    /// The host's identity (device, inode) of the directory at `path`, from
    /// the real `stat` (never the daemon's view, whose inodes are the
    /// core's); `None` when it cannot be examined. See `mirror_to_host`.
    pub(super) fn native_dir_identity(path: &Path) -> Option<DirIdentity> {
        let cpath = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = stackable_hooks::call_real!(stat, cpath.as_ptr(), &mut st);
        (rc == 0 && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR)
            .then_some((st.st_dev as u64, st.st_ino as u64))
    }

    pub(super) fn should_passthrough_native_rename_paths(old_path: &Path, new_path: &Path) -> bool {
        is_sandbox_tmp_passthrough_path(old_path) && is_sandbox_tmp_passthrough_path(new_path)
    }

    fn is_agentharborfs_daemon_workspace_path(path: &Path) -> bool {
        let path_str = path.to_string_lossy();
        is_agentharborfs_workspace_path(path)
            && !is_system_passthrough_path(&path_str)
            && !is_agentharborfs_native_metadata_path(path)
    }

    fn absolute_process_path(path: &CStr) -> PathBuf {
        let raw = path.to_string_lossy().into_owned();
        let p = Path::new(&raw);
        if p.is_absolute() {
            PathBuf::from(raw)
        } else {
            let cwd = with_dirfd_mapping(|mapping| mapping.cwd.clone());
            cwd.join(p)
        }
    }

    fn should_fastpath_open(path_str: &str, flags: c_int) -> bool {
        if should_fastpath_device_open(path_str) {
            return true;
        }
        if is_sandbox_tmp_passthrough_path(Path::new(path_str)) {
            return true;
        }

        let is_readonly_only = (flags
            & (libc::O_WRONLY
                | libc::O_RDWR
                | libc::O_CREAT
                | libc::O_TRUNC
                | libc::O_APPEND
                | libc::O_EXCL))
            == 0;
        is_readonly_only
            && (path_str.starts_with("/nix/store/")
                || path_str.starts_with("/run/current-system/")
                || path_str.starts_with("/run/booted-system/")
                || path_str.starts_with("/etc/static/")
                || path_str == "/etc/resolv.conf"
                || path_str.starts_with("/proc/")
                || path_str.starts_with("/sys/"))
    }

    fn raw_path_leaf_is_dot_component(path: &CStr) -> bool {
        let bytes = path.to_bytes();
        let mut end = bytes.len();
        while end > 0 && is_raw_path_separator(bytes[end - 1]) {
            end -= 1;
        }
        if end == 0 {
            return false;
        }

        let start = bytes[..end]
            .iter()
            .rposition(|byte| is_raw_path_separator(*byte))
            .map_or(0, |index| index + 1);
        matches!(&bytes[start..end], b"." | b"..")
    }

    fn is_raw_path_separator(byte: u8) -> bool {
        byte == b'/' || (cfg!(windows) && byte == b'\\')
    }

    /// Shared open(2) implementation used by both the LD_PRELOAD `open`
    /// hook and helpers such as `my_fopen`/`my_freopen` that need to
    /// open files through the daemon without re-entering the hook
    /// chain (the per-thread `HookGuard` would short-circuit a
    /// nested `libc::open` straight to real libc, bypassing the
    /// overlay). Returns -1 with errno set on failure, mirroring
    /// libc semantics. `socket_fallback` is invoked only when the
    /// daemon socket was never configured; the open hook supplies a
    /// `call_next!` thunk so the syscall transparently falls through
    /// to real libc in degraded mode.
    unsafe fn do_open_via_daemon(
        path: *const c_char,
        flags: c_int,
        mode: mode_t,
        socket_fallback: impl FnOnce() -> c_int,
    ) -> c_int {
        if path.is_null() {
            return -1;
        }

        let c_path = unsafe { CStr::from_ptr(path) };
        if let Some(errno) = invalid_path_argument_errno(c_path) {
            log_message("open: empty path argument, failing before daemon forwarding");
            unsafe { set_errno(errno) };
            return -1;
        }

        // Some callers omit the mode argument when O_CREAT isn't set; when interposed we may
        // still receive a zeroed mode. Default to a sane create mask to mirror libc semantics
        // when O_CREAT is present but the provided mode is zero.
        let mode = if (flags & libc::O_CREAT) != 0 && mode == 0 {
            0o644
        } else {
            mode
        };

        log_message(&format!(
            "interposing open({}, {:#x}, {:#o})",
            c_path.to_string_lossy(),
            flags,
            mode
        ));

        let process_path = absolute_process_path(c_path);
        if is_sandbox_tmp_passthrough_path(&process_path) {
            log_message("open: sandbox temp path routed to native syscall");
            return untrack_fd_after_native_open(socket_fallback(), "open passthrough");
        }

        let (resolved_path, resolved_cpath) =
            match resolve_fd_open_path_with_flags(libc::AT_FDCWD, c_path, "open", flags) {
                Ok(resolved) => resolved,
                Err(errno) => {
                    unsafe { set_errno(errno) };
                    return -1;
                }
            };

        // Bypass the daemon for read-only opens of system-immutable
        // paths (Nix store, runtime system, package profiles). These
        // paths are world-readable, never modified by the workload,
        // and routing them through the daemon (a) round-trips every
        // dynamic library / header lookup through an IPC channel and
        // (b) returns SCM_RIGHTS-passed fds whose state has caused
        // ELF readers (notably binutils ld processing libc.so.6's
        // DT_NEEDED ld-linux.so.2) to silently miss the dynamic
        // symbol table, surfacing as `undefined reference to
        // *_dl_audit_preinit@GLIBC_PRIVATE`-style link errors.
        // Falling through to libc gives the kernel the exact file
        // the sandbox's mount namespace exposes, which is the same
        // host inode the daemon would have opened anyway — just
        // without the IPC round-trip.
        let path_str = resolved_path.to_string_lossy();
        log_message(&format!("open: resolved to {path_str}"));
        if should_fastpath_open(&path_str, flags) {
            log_message(&format!(
                "fast-path: passing through read-only system open of {} to libc",
                path_str
            ));
            return untrack_fd_after_native_open(socket_fallback(), "open fast-path");
        }

        // FD-less remote mode (SSH-Remote-Sessions M2): obtain an opaque
        // handle id from the daemon and hand back a local placeholder fd
        // that read/pread/write/pwrite/lseek/close route to `FsRequest`
        // verbs.  There is no SCM_RIGHTS and no local mount to fall back
        // to, so a daemon error is an explicit errno, never a bypass.
        if remote_mode_enabled() {
            return unsafe { remote_open(&resolved_cpath, &resolved_path, flags) };
        }

        match send_fd_open_request(&resolved_cpath, flags, mode) {
            Ok(fd) => {
                if (flags & libc::O_DIRECTORY) != 0 {
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    let is_dir = unsafe { libc::fstat(fd, &mut st) } == 0
                        && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
                    if is_dir {
                        with_dirfd_mapping(|mapping| {
                            mapping.set_path(fd, resolved_path.clone());
                            log_message(&format!(
                                "tracked directory fd {} -> {:?}",
                                fd, resolved_path
                            ));
                        });
                    } else {
                        log_message(&format!(
                            "not tracking fd {} as a directory: returned fd is not a directory",
                            fd
                        ));
                    }
                }
                log_message(&format!("fd_open succeeded, returning fd {}", fd));
                unsafe { clear_errno_after_interpose_success() };
                fd as c_int
            }
            Err(err) => {
                if !is_socket_configured() {
                    log_message("open: socket not configured, falling back to native syscall");
                    untrack_fd_after_native_open(socket_fallback(), "open socket fallback")
                } else {
                    log_message(&format!(
                        "open failed: {} - propagating error (no fallback)",
                        err
                    ));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
            }
        }
    }

    /// Send a handle-based [`FsRequest`] to the daemon and return the inner
    /// [`FsResponse`] (SSH-Remote-Sessions M2).  Wraps `send_request` using
    /// the FD-less `Request::Fs`/`Response::Fs` carrier; an
    /// [`FsResponse::Error`] is returned to the caller as `Ok(Error)` so the
    /// hook can set the daemon-supplied errno faithfully, while a transport
    /// failure is `Err`.
    fn send_fs_request(request: FsRequest) -> Result<FsResponse, String> {
        send_request(Request::fs(request), |response| match response {
            Response::Fs(inner) => Some(inner),
            _ => None,
        })
    }

    /// Translate an [`FsResponse::Error`] into a libc errno, preferring the
    /// daemon-supplied numeric `code` and falling back to string matching.
    fn fs_error_response_to_errno(err: &agentharborfs_proto::messages::FsErrorResponse) -> c_int {
        if let Some(code) = err.code {
            return code as c_int;
        }
        daemon_error_to_errno(&String::from_utf8_lossy(&err.error))
    }

    /// FD-less remote `open`/`create` (SSH-Remote-Sessions M2).
    ///
    /// Requests an opaque daemon handle id via `FsRequest::Create` (when
    /// `O_CREAT` is set) or `FsRequest::Open`, then mints a local anonymous
    /// `memfd` purely to return a unique, kernel-valid fd to the caller.
    /// The memfd is never read from or written to — all I/O is forwarded to
    /// the daemon handle recorded in [`REMOTE_HANDLE_MAP`].  Returns -1 with
    /// errno set on any failure; there is NO fallback to a real syscall in
    /// remote mode (no local mount exists).
    unsafe fn remote_open(path: &CStr, resolved_path: &Path, flags: c_int) -> c_int {
        let path_str = match path.to_str() {
            Ok(s) => s.to_string(),
            Err(_) => {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }
        };

        let write = (flags & (libc::O_WRONLY | libc::O_RDWR)) != 0;
        let read = (flags & libc::O_WRONLY) == 0; // O_RDONLY or O_RDWR
        let want_create = (flags & libc::O_CREAT) != 0;
        // O_TRUNC intent (SSH-Remote-Sessions M2, Gap A): convey it so the
        // daemon zeroes a pre-existing file on open.  `FsRequest::create`
        // already truncates daemon-side, so this only matters on the plain
        // open path (e.g. `open(O_WRONLY|O_TRUNC)` rewriting an existing file).
        let truncate = (flags & libc::O_TRUNC) != 0;

        // O_CREAT requests a create; if the file already exists the daemon
        // returns EEXIST, in which case (absent O_EXCL) we retry as a plain
        // open — matching open(2) semantics.
        let mut response = if want_create {
            send_fs_request(FsRequest::create(path_str.clone(), read, write))
        } else {
            send_fs_request(FsRequest::open(path_str.clone(), read, write, truncate))
        };

        if want_create && (flags & libc::O_EXCL) == 0 {
            if let Ok(FsResponse::Error(ref e)) = response {
                if e.code == Some(libc::EEXIST as u32) {
                    response =
                        send_fs_request(FsRequest::open(path_str.clone(), read, write, truncate));
                }
            }
        }

        let handle = match response {
            Ok(FsResponse::Handle(h)) => h.handle,
            Ok(FsResponse::Error(e)) => {
                log_message(&format!(
                    "remote open({}) failed: {}",
                    path_str,
                    String::from_utf8_lossy(&e.error)
                ));
                unsafe { set_errno(fs_error_response_to_errno(&e)) };
                return -1;
            }
            Ok(_) => {
                log_message("remote open: unexpected response variant");
                unsafe { set_errno(libc::EIO) };
                return -1;
            }
            Err(err) => {
                log_message(&format!("remote open transport failure: {}", err));
                unsafe { set_errno(libc::EIO) };
                return -1;
            }
        };

        // Mint a unique local fd to represent the remote handle.  On Linux an
        // anonymous memfd is never visible in the workspace.  On macOS there is
        // no memfd_create, so /dev/null gives us a harmless kernel-valid fd;
        // all I/O for this fd is intercepted and forwarded through FsRequest.
        let placeholder = unsafe { create_remote_placeholder_fd() };
        if placeholder < 0 {
            log_message("remote open: placeholder fd allocation failed; closing daemon handle");
            let _ = send_fs_request(FsRequest::close(handle));
            unsafe { set_errno(libc::EMFILE) };
            return -1;
        }

        REMOTE_HANDLE_MAP.lock().unwrap().insert(
            placeholder,
            RemoteHandle {
                handle,
                offset: 0,
                path: path_str.clone(),
            },
        );

        if (flags & libc::O_DIRECTORY) != 0 {
            with_dirfd_mapping(|mapping| {
                mapping.set_path(placeholder, resolved_path.to_path_buf());
            });
        }

        log_message(&format!(
            "remote open({}) -> daemon handle {} via placeholder fd {}",
            path_str, handle, placeholder
        ));
        placeholder
    }

    unsafe fn create_remote_placeholder_fd() -> c_int {
        #[cfg(target_os = "linux")]
        {
            let name = c"agentharborfs-remote-handle";
            unsafe { libc::memfd_create(name.as_ptr(), 0) }
        }

        #[cfg(target_os = "macos")]
        {
            let path = c"/dev/null";
            unsafe { libc::open(path.as_ptr(), libc::O_RDWR) }
        }
    }

    stackable_hooks::hook! {
        unsafe fn open(path: *const c_char, flags: c_int, mode: c_int) -> c_int => my_open {
            unsafe {
                let mode = mode as mode_t;
                do_open_via_daemon(path, flags, mode, || {
                    stackable_hooks::call_next!(path, flags, mode as c_int)
                })
            }
        }
    }

    /// The path the kernel executes for a workspace file: the file on the
    /// branch view where the session has one, else a private copy of the
    /// branch's file (see [`stage_branch_exec`]). `None` outside the
    /// workspace or when no copy can be made: the caller then executes the
    /// path as given, which only reads.
    fn backstore_exec_path(path: &CStr) -> Option<CString> {
        let raw = path.to_string_lossy();
        let requested = Path::new(raw.as_ref());
        let absolute = normalize_lexical_path(&if requested.is_absolute() {
            PathBuf::from(requested)
        } else {
            with_dirfd_mapping(|mapping| mapping.cwd.clone()).join(requested)
        });

        // A store-backed session executes through its branch view, where
        // the core serves the file; no copy is staged
        // (`AgentHarborFS-Persistence.md` § The interpose transport, item 3).
        if let Some(view_path) = branch_view_path(&absolute) {
            use std::os::unix::ffi::OsStrExt;
            return CString::new(view_path.as_os_str().as_bytes()).ok();
        }
        let workspace_root = normalize_lexical_path(Path::new(&std::env::var_os(
            "AGENTHARBORFS_INTERPOSE_WORKSPACE_ROOT",
        )?));
        absolute.strip_prefix(&workspace_root).ok()?;
        if !is_socket_configured() {
            return None;
        }
        stage_branch_exec(&absolute)
    }

    /// Close a descriptor the daemon forwarded, dropping the shim's own
    /// bookkeeping for it, as the `close` hook does (inside a hook, libc
    /// calls do not re-enter the shim).
    fn close_daemon_fd(fd: c_int) {
        // SAFETY: `fd` is a descriptor this shim opened and owns.
        if let Some(rc) = unsafe { cleanup_before_close(fd) } {
            let _ = rc;
            return;
        }
        let _ = stackable_hooks::call_real!(close, fd);
    }

    /// `EPERM` when a bound process asks to start an image the shim cannot
    /// load into (`ah_unix_image`): it would run unbound and write into the
    /// source (`specs/CLI/snapshot.md` § `ah branch exec`, "A bound process
    /// cannot start an image the shim cannot load into"). `requested` is the
    /// path the process named, for the diagnostic; `target` the file the
    /// kernel would execute. `None` for an unbound process, and for an image
    /// the kernel should decide on (an unreadable one included).
    fn refuse_unloadable_image(requested: &CStr, target: &CStr) -> Option<c_int> {
        if !super::bound_launch_requested() {
            return None;
        }
        use std::os::unix::ffi::OsStrExt;
        let target = Path::new(std::ffi::OsStr::from_bytes(target.to_bytes()));
        let unloadable = ah_unix_image::shim_cannot_load(target).ok()??;
        let line = format!(
            "agentharborfs-interpose-shim: refusing to start {}: {unloadable}\n",
            requested.to_string_lossy()
        );
        log_message(line.trim_end());
        let _ = stackable_hooks::call_real!(
            write,
            libc::STDERR_FILENO,
            line.as_ptr().cast(),
            line.len()
        );
        Some(libc::EPERM)
    }

    /// The path `execve` runs (see [`backstore_exec_path`]).
    fn exec_target(candidate: CString) -> CString {
        candidate
    }

    /// Copy the branch's file at `absolute` (a workspace path) for the
    /// kernel to execute, until exec through the core's descriptor lands
    /// (`execveat`, D5 item 2). The file is opened through the daemon, so
    /// the copy is the branch's content in every backstore mode (HostFs,
    /// InMemory, a store), and it is written to a private directory of this
    /// user, `<tmp>/.agentharborfs-exec-<uid>`, never into the branch (where
    /// it would show) or the workspace (the baseline).
    ///
    /// The copy gets the branch file's permission bits without set-user-ID,
    /// set-group-ID and sticky (`mode & 0o777`, by the daemon's `stat`), so
    /// the kernel refuses to execute it exactly when it would refuse the
    /// branch's file, and a copy never runs with elevated privileges. A
    /// stale copy from an earlier exec by the same PID is removed first, so
    /// the new one is created with those bits rather than reusing the old
    /// file's.
    fn stage_branch_exec(absolute: &Path) -> Option<CString> {
        use std::os::unix::ffi::OsStrExt;
        let file_name = absolute.file_name()?.to_string_lossy().into_owned();
        let source = CString::new(absolute.as_os_str().as_bytes()).ok()?;
        let branch_mode = (send_stat_request_typed(&source).ok()?.st_mode & 0o777) as libc::mode_t;
        let src_fd = send_fd_open_request(&source, libc::O_RDONLY | libc::O_CLOEXEC, 0).ok()?;

        let uid = unsafe { libc::geteuid() };
        let dir = std::env::temp_dir().join(format!(".agentharborfs-exec-{uid}"));
        let cdir = CString::new(dir.as_os_str().as_bytes()).ok()?;
        let _ = stackable_hooks::call_real!(mkdir, cdir.as_ptr(), 0o700);
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let private = stackable_hooks::call_real!(lstat, cdir.as_ptr(), &mut st) == 0
            && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR
            && st.st_uid == uid
            && (st.st_mode & 0o077) == 0;
        let staged_path = dir.join(format!("{}-{}", unsafe { libc::getpid() }, file_name));
        let staged = CString::new(staged_path.as_os_str().as_bytes()).ok();
        let dst_fd = match (&staged, private) {
            (Some(staged), true) => {
                let _ = stackable_hooks::call_real!(unlink, staged.as_ptr());
                stackable_hooks::call_real!(
                    open,
                    staged.as_ptr(),
                    libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_WRONLY
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600
                )
            }
            _ => -1,
        };
        if dst_fd < 0 {
            close_daemon_fd(src_fd);
            return None;
        }

        let mut buf = [0u8; 64 * 1024];
        let mut copied = true;
        'copy: loop {
            let n = stackable_hooks::call_real!(read, src_fd, buf.as_mut_ptr().cast(), buf.len());
            if n < 0 {
                copied = false;
                break;
            }
            if n == 0 {
                break;
            }
            let mut written = 0isize;
            while written < n {
                let rc = stackable_hooks::call_real!(
                    write,
                    dst_fd,
                    buf[written as usize..].as_ptr().cast(),
                    (n - written) as usize
                );
                if rc <= 0 {
                    copied = false;
                    break 'copy;
                }
                written += rc;
            }
        }
        close_daemon_fd(src_fd);
        // The branch's bits, set on the descriptor so the umask does not
        // narrow them.
        let moded = copied && stackable_hooks::call_real!(fchmod, dst_fd, branch_mode) == 0;
        if stackable_hooks::call_real!(close, dst_fd) != 0 || !moded {
            return None;
        }
        staged
    }

    stackable_hooks::hook! {
        unsafe fn execve(path: *const c_char, argv: *const *mut c_char, envp: *const *mut c_char) -> c_int => my_execve {
            if path.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(candidate) = backstore_exec_path(c_path) {
                log_message(&format!(
                    "interposing execve({}) via backstore {}",
                    c_path.to_string_lossy(),
                    candidate.to_string_lossy()
                ));
                let exec_path = exec_target(candidate);
                if let Some(errno) = refuse_unloadable_image(c_path, &exec_path) {
                    unsafe { set_errno(errno) };
                    return -1;
                }
                let rc = stackable_hooks::call_next!(exec_path.as_ptr(), argv, envp);
                if unsafe { get_errno() } != libc::ENOENT {
                    return rc;
                }
            }
            if let Some(errno) = refuse_unloadable_image(c_path, c_path) {
                unsafe { set_errno(errno) };
                return -1;
            }

            stackable_hooks::call_next!(path, argv, envp)
        }
    }

    stackable_hooks::hook! {
        unsafe fn execv(path: *const c_char, argv: *const *mut c_char) -> c_int => my_execv {
            if path.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(candidate) = backstore_exec_path(c_path) {
                log_message(&format!(
                    "interposing execv({}) via backstore {}",
                    c_path.to_string_lossy(),
                    candidate.to_string_lossy()
                ));
                let exec_path = exec_target(candidate);
                if let Some(errno) = refuse_unloadable_image(c_path, &exec_path) {
                    unsafe { set_errno(errno) };
                    return -1;
                }
                let rc = stackable_hooks::call_next!(exec_path.as_ptr(), argv);
                if unsafe { get_errno() } != libc::ENOENT {
                    return rc;
                }
            }
            if let Some(errno) = refuse_unloadable_image(c_path, c_path) {
                unsafe { set_errno(errno) };
                return -1;
            }

            stackable_hooks::call_next!(path, argv)
        }
    }

    stackable_hooks::hook! {
        unsafe fn posix_spawn(pid: *mut libc::pid_t, path: *const c_char, file_actions: *const libc::posix_spawn_file_actions_t, attrp: *const libc::posix_spawnattr_t, argv: *const *mut c_char, envp: *const *mut c_char) -> c_int => my_posix_spawn {
            if path.is_null() {
                return libc::EINVAL;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(candidate) = backstore_exec_path(c_path) {
                log_message(&format!(
                    "interposing posix_spawn({}) via backstore {}",
                    c_path.to_string_lossy(),
                    candidate.to_string_lossy()
                ));
                let exec_path = exec_target(candidate);
                if let Some(errno) = refuse_unloadable_image(c_path, &exec_path) {
                    return errno;
                }
                let rc = stackable_hooks::call_next!(pid, exec_path.as_ptr(), file_actions, attrp, argv, envp);
                if rc != libc::ENOENT {
                    return rc;
                }
            }
            if let Some(errno) = refuse_unloadable_image(c_path, c_path) {
                return errno;
            }

            stackable_hooks::call_next!(pid, path, file_actions, attrp, argv, envp)
        }
    }

    fn mkstemp_suffix(mut seed: u64) -> [u8; 6] {
        const ALPHABET: &[u8; 62] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut suffix = [b'A'; 6];
        for byte in &mut suffix {
            *byte = ALPHABET[(seed % ALPHABET.len() as u64) as usize];
            seed /= ALPHABET.len() as u64;
        }
        suffix
    }

    /// Interposed `mkstemp`.
    ///
    /// macOS archive tools create temporary output files with `mkstemp` and
    /// then update those paths through intercepted calls such as `utimensat`.
    /// If `mkstemp` falls through to libc, the daemon never sees the temp
    /// path and later path-based operations fail with ENOENT.
    stackable_hooks::hook! {
        unsafe fn mkstemp(template: *mut c_char) -> c_int => my_mkstemp {
            if template.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            if !is_socket_configured() {
                return stackable_hooks::call_next!(template);
            }

            let c_template = unsafe { CStr::from_ptr(template as *const c_char) };
            // Native temp roots must preserve libc's `mkstemp` contract: the
            // callee receives the trailing `XXXXXX` template and replaces it
            // in place. In particular, Bash uses this path for large here-docs
            // and here-strings. Passing an already-generated suffix through to
            // libc makes the real `mkstemp` reject the template with EINVAL.
            if is_sandbox_tmp_passthrough_path(&absolute_process_path(c_template)) {
                return stackable_hooks::call_next!(template);
            }

            let template_bytes = c_template.to_bytes();
            if template_bytes.len() < 6 || &template_bytes[template_bytes.len() - 6..] != b"XXXXXX" {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            let suffix_start = template_bytes.len() - 6;
            let template_len = template_bytes.len();
            let seed_base = {
                use std::time::{SystemTime, UNIX_EPOCH};
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos() as u64;
                nanos ^ ((unsafe { libc::getpid() } as u64) << 32)
            };

            for attempt in 0..256u64 {
                let suffix = mkstemp_suffix(seed_base.wrapping_add(attempt));
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        suffix.as_ptr() as *const c_char,
                        template.add(suffix_start),
                        suffix.len(),
                    );
                    *template.add(template_len) = 0;
                }

                log_message(&format!(
                    "interposing mkstemp({})",
                    unsafe { CStr::from_ptr(template as *const c_char) }.to_string_lossy()
                ));

                let fd = unsafe {
                    do_open_via_daemon(
                        template as *const c_char,
                        libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                        0o600,
                        || stackable_hooks::call_next!(template),
                    )
                };
                if fd >= 0 {
                    return fd;
                }

                if unsafe { get_errno() } != libc::EEXIST {
                    return -1;
                }
            }

            unsafe { set_errno(libc::EEXIST) };
            -1
        }
    }

    /// Interposed `open64` — glibc's _FILE_OFFSET_BITS=64 variant.
    #[cfg(target_os = "linux")]
    ///
    /// On Linux with 64-bit off_t (the default on x86_64), apps compiled
    /// with `-D_FILE_OFFSET_BITS=64` (which is most modern C code,
    /// including `git` from nixpkgs) link against `open64@GLIBC_2.2.5`
    /// instead of plain `open@GLIBC_2.2.5`. LD_PRELOAD only intercepts
    /// the exact symbol the caller imports, so without this hook every
    /// `open(... O_CREAT|O_EXCL ...)` from git goes straight to the
    /// kernel and lands on the workspace lower_dir — bypassing the
    /// daemon's VFS entirely. That's exactly the bench-nim koch-boot
    /// `dist/checksums` failure: git's lockfile.c creates
    /// `.git/config.lock` directly on the workspace, the rename hook
    /// in the shim then has no upper-VFS state to track, and the
    /// subsequent `unlink` (routed through the daemon) silently
    /// succeeds against the empty VFS while the real on-disk file
    /// persists — the next `open(O_CREAT|O_EXCL)` hits EEXIST.
    stackable_hooks::hook! {
        unsafe fn open64(path: *const c_char, flags: c_int, mode: c_int) -> c_int => my_open64 {
            unsafe {
                let mode = mode as mode_t;
                do_open_via_daemon(path, flags, mode, || {
                    stackable_hooks::call_next!(path, flags, mode as c_int)
                })
            }
        }
    }

    /// Interposed `__open_2` — glibc's FORTIFY-checked open without
    /// mode (used when O_CREAT is NOT set; the compiler can prove
    /// safety at compile time and emits a call to `__open_2` instead
    /// of `open` so glibc can detect missing-mode bugs).
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __open_2(path: *const c_char, flags: c_int) -> c_int => my___open_2 {
            unsafe {
                do_open_via_daemon(path, flags, 0, || {
                    stackable_hooks::call_next!(path, flags)
                })
            }
        }
    }

    /// Interposed `__open64_2` — FORTIFY-checked open64 without mode.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __open64_2(path: *const c_char, flags: c_int) -> c_int => my___open64_2 {
            unsafe {
                do_open_via_daemon(path, flags, 0, || {
                    stackable_hooks::call_next!(path, flags)
                })
            }
        }
    }

    /// Interposed openat function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    stackable_hooks::hook! {
        unsafe fn openat(dirfd: c_int, path: *const c_char, flags: c_int, mode: c_int) -> c_int => my_openat {
            let mode = mode as mode_t;

            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("openat: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }

            log_message(&format!("interposing openat({}, {}, {:#x}, {:#o})", dirfd, c_path.to_string_lossy(), flags, mode));

            let process_path = absolute_process_path(c_path);
            if is_sandbox_tmp_passthrough_path(&process_path) {
                log_message("openat: sandbox temp path routed to native syscall");
                return untrack_fd_after_native_open(
                    stackable_hooks::call_next!(dirfd, path, flags, mode as c_int),
                    "openat passthrough",
                );
            }

            // Resolve the path using dirfd; honour O_NOFOLLOW so symlinks
            // at the leaf reach the daemon unchanged.
            let (resolved_path, resolved_cpath) =
                match resolve_fd_open_path_with_flags(dirfd, c_path, "openat", flags) {
                    Ok(resolved) => resolved,
                    Err(errno) => {
                        unsafe { set_errno(errno) };
                        return -1;
                    }
                };

            // Fast-path bypass for read-only system paths (see
            // should_fastpath_open). binutils ld processing libc.so.6 is
            // the canonical case — when ld asks for the dynamic symbol
            // table via openat → daemon → SCM_RIGHTS fd round-trip,
            // some part of the ELF dyn-table read silently truncates
            // and ld surfaces "undefined reference to
            // *_dl_audit_preinit@GLIBC_PRIVATE" style errors.
            let path_str = resolved_path.to_string_lossy();
            if should_fastpath_open(&path_str, flags) {
                log_message(&format!(
                    "fast-path: passing through read-only system openat of {} to libc",
                    path_str
                ));
                return untrack_fd_after_native_open(
                    stackable_hooks::call_next!(dirfd, path, flags, mode as c_int),
                    "openat fast-path",
                );
            }

            // FD-less remote mode (SSH-Remote-Sessions M2).
            if remote_mode_enabled() {
                return unsafe { remote_open(&resolved_cpath, &resolved_path, flags) };
            }

            // Use the resolved path with fd_open
            match send_fd_open_request(&resolved_cpath, flags, mode) {
                Ok(fd) => {
                    // Track directory fd if needed
                    if (flags & libc::O_DIRECTORY) != 0 {
                        with_dirfd_mapping(|mapping| {
                            mapping.set_path(fd, resolved_path.clone());
                            log_message(&format!("tracked directory fd {} -> {:?}", fd, resolved_path));
                        });
                    }
                    log_message(&format!("openat fd_open succeeded, returning fd {}", fd));
                    fd as c_int
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("openat: socket not configured, falling back to native syscall");
                        untrack_fd_after_native_open(
                            stackable_hooks::call_next!(dirfd, path, flags, mode as c_int),
                            "openat socket fallback",
                        )
                    } else {
                        // openat is path-based - NEVER fall back to real syscall
                        log_message(&format!("openat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed `openat64` — _FILE_OFFSET_BITS=64 variant of openat.
    /// See the comment on `open64` for why this is required. Delegates
    /// to the same logic as `openat`.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn openat64(dirfd: c_int, path: *const c_char, flags: c_int, mode: c_int) -> c_int => my_openat64 {
            let mode = mode as mode_t;

            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                unsafe { set_errno(errno) };
                return -1;
            }

            log_message(&format!("interposing openat64({}, {}, {:#x}, {:#o})", dirfd, c_path.to_string_lossy(), flags, mode));

            let (resolved_path, resolved_cpath) =
                match resolve_fd_open_path_with_flags(dirfd, c_path, "openat64", flags) {
                    Ok(resolved) => resolved,
                    Err(errno) => {
                        unsafe { set_errno(errno) };
                        return -1;
                    }
                };

            let path_str = resolved_path.to_string_lossy();
            if should_fastpath_open(&path_str, flags) {
                return untrack_fd_after_native_open(
                    stackable_hooks::call_next!(dirfd, path, flags, mode as c_int),
                    "openat64 fast-path",
                );
            }

            // FD-less remote mode (SSH-Remote-Sessions M2).
            #[cfg(target_os = "linux")]
            if remote_mode_enabled() {
                return unsafe { remote_open(&resolved_cpath, &resolved_path, flags) };
            }

            match send_fd_open_request(&resolved_cpath, flags, mode) {
                Ok(fd) => {
                    if (flags & libc::O_DIRECTORY) != 0 {
                        with_dirfd_mapping(|mapping| {
                            mapping.set_path(fd, resolved_path.clone());
                        });
                    }
                    fd as c_int
                }
                Err(err) => {
                    if !is_socket_configured() {
                        untrack_fd_after_native_open(
                            stackable_hooks::call_next!(dirfd, path, flags, mode as c_int),
                            "openat64 socket fallback",
                        )
                    } else {
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed `__openat_2` — FORTIFY-checked openat without mode.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __openat_2(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int => my___openat_2 {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                unsafe { set_errno(errno) };
                return -1;
            }

            let (resolved_path, resolved_cpath) =
                match resolve_fd_open_path_with_flags(dirfd, c_path, "__openat_2", flags) {
                    Ok(resolved) => resolved,
                    Err(errno) => {
                        unsafe { set_errno(errno) };
                        return -1;
                    }
                };

            let path_str = resolved_path.to_string_lossy();
            if should_fastpath_open(&path_str, flags) {
                return untrack_fd_after_native_open(
                    stackable_hooks::call_next!(dirfd, path, flags),
                    "__openat_2 fast-path",
                );
            }

            // FD-less remote mode (SSH-Remote-Sessions M2).
            #[cfg(target_os = "linux")]
            if remote_mode_enabled() {
                return unsafe { remote_open(&resolved_cpath, &resolved_path, flags) };
            }

            match send_fd_open_request(&resolved_cpath, flags, 0) {
                Ok(fd) => {
                    if (flags & libc::O_DIRECTORY) != 0 {
                        with_dirfd_mapping(|mapping| {
                            mapping.set_path(fd, resolved_path.clone());
                        });
                    }
                    fd as c_int
                }
                Err(err) => {
                    if !is_socket_configured() {
                        untrack_fd_after_native_open(
                            stackable_hooks::call_next!(dirfd, path, flags),
                            "__openat_2 socket fallback",
                        )
                    } else {
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed `__openat64_2` — FORTIFY-checked openat64 without mode.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __openat64_2(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int => my___openat64_2 {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                unsafe { set_errno(errno) };
                return -1;
            }

            let (resolved_path, resolved_cpath) =
                match resolve_fd_open_path_with_flags(dirfd, c_path, "__openat64_2", flags) {
                    Ok(resolved) => resolved,
                    Err(errno) => {
                        unsafe { set_errno(errno) };
                        return -1;
                    }
                };

            let path_str = resolved_path.to_string_lossy();
            if should_fastpath_open(&path_str, flags) {
                return untrack_fd_after_native_open(
                    stackable_hooks::call_next!(dirfd, path, flags),
                    "__openat64_2 fast-path",
                );
            }

            // FD-less remote mode (SSH-Remote-Sessions M2).
            #[cfg(target_os = "linux")]
            if remote_mode_enabled() {
                return unsafe { remote_open(&resolved_cpath, &resolved_path, flags) };
            }

            match send_fd_open_request(&resolved_cpath, flags, 0) {
                Ok(fd) => {
                    if (flags & libc::O_DIRECTORY) != 0 {
                        with_dirfd_mapping(|mapping| {
                            mapping.set_path(fd, resolved_path.clone());
                        });
                    }
                    fd as c_int
                }
                Err(err) => {
                    if !is_socket_configured() {
                        untrack_fd_after_native_open(
                            stackable_hooks::call_next!(dirfd, path, flags),
                            "__openat64_2 socket fallback",
                        )
                    } else {
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed creat function
    stackable_hooks::hook! {
        unsafe fn creat(path: *const c_char, mode: c_int) -> c_int => my_creat {
            let mode = mode as mode_t;

            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("creat: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }

            let flags = libc::O_CREAT | libc::O_TRUNC | libc::O_WRONLY;

            log_message(&format!("interposing creat({}, {:#o})", c_path.to_string_lossy(), mode));
            let absolute = PathBuf::from(absolutize_path_for_daemon(c_path));
            if is_sandbox_tmp_passthrough_path(&absolute) {
                log_message("creat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path, mode as c_int);
            }

            let (resolved_path, resolved_cpath) =
                match resolve_fd_open_path(libc::AT_FDCWD, c_path, "creat") {
                    Ok(resolved) => resolved,
                    Err(errno) => {
                        unsafe { set_errno(errno) };
                        return -1;
                    }
                };

            // FD-less remote mode (SSH-Remote-Sessions M2).
            if remote_mode_enabled() {
                return unsafe { remote_open(&resolved_cpath, &resolved_path, flags) };
            }

            match send_fd_open_request(&resolved_cpath, flags, mode) {
                Ok(fd) => {
                    log_message(&format!("fd_open succeeded, returning fd {}", fd));
                    fd as c_int
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("creat: socket not configured, falling back to native syscall");
                        untrack_fd_after_native_open(
                            stackable_hooks::call_next!(path, mode as c_int),
                            "creat socket fallback",
                        )
                    } else {
                        // creat is path-based - NEVER fall back to real syscall
                        log_message(&format!("creat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Translate an fopen mode string ("r", "w+", "ab", "wxe", ...) into
    /// the equivalent open(2) flag set. Mirrors glibc semantics including
    /// the `e` (O_CLOEXEC) and `x` (O_EXCL) extensions. `b` and `m` are
    /// recognised but have no syscall effect on POSIX. Unknown trailing
    /// characters (e.g. the `,ccs=…` charset suffix) are ignored.
    fn fopen_mode_to_open_flags(mode: &str) -> Option<c_int> {
        let mut chars = mode.chars();
        let base = match chars.next()? {
            'r' => libc::O_RDONLY,
            'w' => libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC,
            'a' => libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
            _ => return None,
        };
        let mut flags = base;
        for c in chars {
            match c {
                '+' => {
                    flags = (flags & !(libc::O_RDONLY | libc::O_WRONLY)) | libc::O_RDWR;
                }
                'e' => flags |= libc::O_CLOEXEC,
                'x' => flags |= libc::O_EXCL,
                'b' | 'm' => {}
                ',' => break,
                _ => {}
            }
        }
        Some(flags)
    }

    /// Open `filename` through the daemon-aware `open` hook and wrap the
    /// resulting fd in a `FILE*` via libc's `fdopen`. Routing fopen through
    /// our own `my_open` ensures the daemon decides how to service the
    /// path — daemon-managed paths get the overlay handle, while paths
    /// under writable carve-outs (`/tmp`, `/var/tmp`, `/dev`) are
    /// transparently passed through to the host filesystem. Returning
    /// ENOSYS unconditionally (as the previous stub did) broke any
    /// program that uses `fopen` for temp files — most notably gcc's cc1,
    /// which writes its intermediate `.s` to `/tmp/ccXXXXXX.s` and
    /// aborts compilation if that fopen fails.
    stackable_hooks::hook! {
        unsafe fn fopen(filename: *const c_char, mode: *const c_char) -> *mut libc::FILE => my_fopen {
            if filename.is_null() || mode.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            }

            let mode_cstr = unsafe { CStr::from_ptr(mode) };
            let mode_str = mode_cstr.to_string_lossy();
            let Some(flags) = fopen_mode_to_open_flags(&mode_str) else {
                log_message(&format!("fopen: invalid mode string {:?}", mode_str));
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            };

            log_message(&format!(
                "interposing fopen({}, {:?}) -> open flags {:#x}",
                unsafe { CStr::from_ptr(filename) }.to_string_lossy(),
                mode_str,
                flags
            ));

            // Standard fopen creates new files with 0666 (subject to umask).
            let fd = unsafe {
                do_open_via_daemon(filename, flags, 0o666, || {
                    libc::open(filename, flags, 0o666)
                })
            };
            if fd < 0 {
                return std::ptr::null_mut();
            }

            let fp = unsafe { libc::fdopen(fd, mode) };
            if fp.is_null() {
                let saved = unsafe { get_errno() };
                unsafe { libc::close(fd) };
                unsafe { set_errno(saved) };
            } else {
                unsafe { clear_errno_after_interpose_success() };
            }
            fp
        }
    }

    /// freopen reopens `stream` against `filename`. Implement on top of
    /// our `my_open` + libc's `freopen`-via-fd contract: close the
    /// existing FILE* without touching the underlying fd (so we don't
    /// race with the daemon's handle table), then call libc's
    /// `freopen("/dev/fd/N", mode, stream)` so libc rewires the stream's
    /// buffer onto our newly-opened fd. Falling back to ENOSYS broke
    /// programs that redirect stdio, e.g. shells running
    /// `freopen("/dev/null", "w", stderr)`.
    stackable_hooks::hook! {
        unsafe fn freopen(filename: *const c_char, mode: *const c_char, stream: *mut libc::FILE) -> *mut libc::FILE => my_freopen {
            if filename.is_null() || mode.is_null() || stream.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            }

            let mode_cstr = unsafe { CStr::from_ptr(mode) };
            let mode_str = mode_cstr.to_string_lossy();
            let Some(flags) = fopen_mode_to_open_flags(&mode_str) else {
                log_message(&format!("freopen: invalid mode string {:?}", mode_str));
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            };

            log_message(&format!(
                "interposing freopen({}, {:?})",
                unsafe { CStr::from_ptr(filename) }.to_string_lossy(),
                mode_str
            ));

            let fd = unsafe {
                do_open_via_daemon(filename, flags, 0o666, || {
                    libc::open(filename, flags, 0o666)
                })
            };
            if fd < 0 {
                return std::ptr::null_mut();
            }

            let proc_path = format!("/dev/fd/{}\0", fd);
            let proc_cstr = unsafe { CStr::from_bytes_with_nul_unchecked(proc_path.as_bytes()) };
            let fp = unsafe { libc::freopen(proc_cstr.as_ptr(), mode, stream) };
            if fp.is_null() {
                let saved = unsafe { get_errno() };
                unsafe { libc::close(fd) };
                unsafe { set_errno(saved) };
            } else {
                // freopen's /dev/fd path opens its own fd referring to the
                // same description; we no longer need ours.
                unsafe { libc::close(fd) };
            }
            fp
        }
    }

    /// Interposed `fopen64` — _FILE_OFFSET_BITS=64 variant of fopen.
    /// nixpkgs git imports `fopen64@GLIBC_2.2.5`; without this hook
    /// every `fopen` call from git bypasses the shim and reads/writes
    /// the workspace lower_dir directly, missing daemon-managed
    /// upper-layer state.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn fopen64(filename: *const c_char, mode: *const c_char) -> *mut libc::FILE => my_fopen64 {
            if filename.is_null() || mode.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            }
            let mode_cstr = unsafe { CStr::from_ptr(mode) };
            let mode_str = mode_cstr.to_string_lossy();
            let Some(flags) = fopen_mode_to_open_flags(&mode_str) else {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            };
            log_message(&format!(
                "interposing fopen64({}, {:?}) -> open flags {:#x}",
                unsafe { CStr::from_ptr(filename) }.to_string_lossy(),
                mode_str,
                flags
            ));
            let fd = unsafe {
                do_open_via_daemon(filename, flags, 0o666, || {
                    libc::open(filename, flags, 0o666)
                })
            };
            if fd < 0 {
                return std::ptr::null_mut();
            }
            let fp = unsafe { libc::fdopen(fd, mode) };
            if fp.is_null() {
                let saved = unsafe { *libc::__errno_location() };
                unsafe { libc::close(fd) };
                unsafe { set_errno(saved) };
            }
            fp
        }
    }

    /// Interposed `freopen64` — _FILE_OFFSET_BITS=64 variant of freopen.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn freopen64(filename: *const c_char, mode: *const c_char, stream: *mut libc::FILE) -> *mut libc::FILE => my_freopen64 {
            if filename.is_null() || mode.is_null() || stream.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            }
            let mode_cstr = unsafe { CStr::from_ptr(mode) };
            let mode_str = mode_cstr.to_string_lossy();
            let Some(flags) = fopen_mode_to_open_flags(&mode_str) else {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            };
            log_message(&format!(
                "interposing freopen64({}, {:?})",
                unsafe { CStr::from_ptr(filename) }.to_string_lossy(),
                mode_str
            ));
            let fd = unsafe {
                do_open_via_daemon(filename, flags, 0o666, || {
                    libc::open(filename, flags, 0o666)
                })
            };
            if fd < 0 {
                return std::ptr::null_mut();
            }
            let proc_path = format!("/dev/fd/{}\0", fd);
            let proc_cstr = unsafe { CStr::from_bytes_with_nul_unchecked(proc_path.as_bytes()) };
            let fp = unsafe { libc::freopen(proc_cstr.as_ptr(), mode, stream) };
            if fp.is_null() {
                let saved = unsafe { *libc::__errno_location() };
                unsafe { libc::close(fd) };
                unsafe { set_errno(saved) };
            } else {
                unsafe { libc::close(fd) };
            }
            fp
        }
    }

    /// Heap-allocated wrapper for a daemon-managed directory handle.
    ///
    /// Prior to this change, `opendir()` cast the FsCore handle ID
    /// directly to a `*mut libc::DIR` — a tiny integer like `0xb`. Any
    /// libc function that introspected the DIR struct (glibc's
    /// `dirfd()`, internal cleanup paths, even `readdir`'s own struct
    /// dereferences on some libc variants) crashed with `SIGSEGV` at
    /// `si_addr=0xc`, since the kernel hadn't mapped page 0.
    /// Observed in `just bench-nim`'s `sandbox-agentharborfs-interpose` cell:
    /// `git init -q` reliably segfaults while reading
    /// `/usr/share/git-core/templates/`.
    ///
    /// Returning a pointer to a real heap allocation gives unhooked
    /// libc paths something dereferenceable. The struct itself carries
    /// the daemon handle, a pre-fetched entry buffer (so successive
    /// `readdir()` calls return one entry at a time without re-asking
    /// the daemon), and a `libc::dirent` slot the readdir hook fills
    /// and returns to the caller.
    #[repr(C)]
    struct AgentHarborFsDirHandle {
        /// Magic number so closedir/readdir can sanity-check that the
        /// pointer was actually allocated by us (vs. an inherited DIR*
        /// from a process that ran before the shim loaded).
        magic: u64,
        /// Kernel fd consumed by `fdopendir`, if this handle was built
        /// from one. Keep it open until `closedir` so code that duplicates
        /// `dirfd` internally can still resolve relative paths.
        owned_fd: Option<c_int>,
        fscore_handle: u64,
        entries: Vec<DirEntry>,
        position: usize,
        fetched: bool,
        /// Storage for the dirent we return from `readdir()`. Lives
        /// for the lifetime of the DIR handle so the returned pointer
        /// stays valid until the next `readdir()` call or `closedir()`.
        dirent_buf: libc::dirent,
    }

    const AGENTHARBORFS_DIR_MAGIC: u64 = 0x00A6_E7F5_00D7_C0DE_u64;

    /// Wrap an FsCore directory handle in an owned [`AgentHarborFsDirHandle`]
    /// and leak it as `*mut libc::DIR`. The matching `closedir` hook
    /// reclaims the allocation.
    fn allocate_dir_handle(fscore_handle: u64, owned_fd: Option<c_int>) -> *mut libc::DIR {
        let boxed = Box::new(AgentHarborFsDirHandle {
            magic: AGENTHARBORFS_DIR_MAGIC,
            owned_fd,
            fscore_handle,
            entries: Vec::new(),
            position: 0,
            fetched: false,
            // SAFETY: zero-initialising `libc::dirent` is fine — we
            // fully overwrite the relevant fields before handing the
            // pointer to the caller in `readdir`.
            dirent_buf: unsafe { std::mem::zeroed() },
        });
        Box::into_raw(boxed) as *mut libc::DIR
    }

    /// Recover an [`AgentHarborFsDirHandle`] from a `*mut libc::DIR` that was
    /// produced by [`allocate_dir_handle`]. Returns `None` for any DIR
    /// pointer the shim did not allocate (inherited from before the
    /// shim loaded, opened via a non-hooked codepath, etc.) so the
    /// caller can fall through to the real libc function.
    unsafe fn dir_handle_from_ptr<'a>(
        dirp: *mut libc::DIR,
    ) -> Option<&'a mut AgentHarborFsDirHandle> {
        if dirp.is_null() {
            return None;
        }
        let candidate = dirp as *mut AgentHarborFsDirHandle;
        // Magic-number check is best-effort but catches the common
        // mistakes: pre-shim DIRs (random heap pointer, magic doesn't
        // match) and the old fake-pointer values (≤ 0xffff which point
        // into unmapped page-zero memory).
        if (candidate as usize) < 0x1000 {
            return None;
        }
        let r = unsafe { &mut *candidate };
        if r.magic != AGENTHARBORFS_DIR_MAGIC {
            return None;
        }
        Some(r)
    }

    fn path_component_has_glob_magic(component: &str) -> bool {
        component.as_bytes().iter().any(|b| matches!(*b, b'*' | b'?' | b'['))
    }

    fn malloc_c_string(value: &str) -> Option<*mut c_char> {
        let bytes = value.as_bytes();
        let ptr = unsafe { libc::malloc(bytes.len() + 1) as *mut c_char };
        if ptr.is_null() {
            return None;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
            *ptr.add(bytes.len()) = 0;
        }
        Some(ptr)
    }

    unsafe fn write_glob_results(
        pglob: *mut libc::glob_t,
        flags: c_int,
        matches: &[String],
    ) -> c_int {
        let offset = if flags & libc::GLOB_DOOFFS != 0 {
            unsafe { (*pglob).gl_offs }
        } else {
            0
        };
        let pointer_count = offset + matches.len() + 1;
        let pathv = unsafe {
            libc::calloc(pointer_count, std::mem::size_of::<*mut c_char>()) as *mut *mut c_char
        };
        if pathv.is_null() {
            return libc::GLOB_NOSPACE;
        }

        for (index, matched_path) in matches.iter().enumerate() {
            let Some(path_ptr) = malloc_c_string(matched_path) else {
                for cleanup_index in 0..index {
                    let existing = unsafe { *pathv.add(offset + cleanup_index) };
                    if !existing.is_null() {
                        unsafe { libc::free(existing.cast()) };
                    }
                }
                unsafe { libc::free(pathv.cast()) };
                return libc::GLOB_NOSPACE;
            };
            unsafe { *pathv.add(offset + index) = path_ptr };
        }
        unsafe {
            (*pglob).gl_pathc = matches.len();
            (*pglob).gl_pathv = pathv;
            // `gl_flags` is a GNU extension present on glibc's `glob_t` but absent
            // from macOS/BSD `glob_t` (which exposes only gl_pathc/gl_offs/gl_pathv).
            #[cfg(target_os = "linux")]
            {
                (*pglob).gl_flags = flags;
            }
        }
        0
    }

    fn synthesize_glob_matches(pattern: &CStr, flags: c_int) -> Result<Vec<String>, c_int> {
        if flags & libc::GLOB_APPEND != 0 {
            return Err(libc::GLOB_NOMATCH);
        }

        let pattern_text = pattern.to_str().map_err(|_| libc::GLOB_NOMATCH)?;
        let pattern_path = Path::new(pattern_text);
        let leaf_pattern = pattern_path
            .file_name()
            .and_then(|leaf| leaf.to_str())
            .ok_or(libc::GLOB_NOMATCH)?;
        let parent = pattern_path.parent().unwrap_or_else(|| Path::new("."));
        let parent_text = if parent.as_os_str().is_empty() {
            "."
        } else {
            parent.to_str().ok_or(libc::GLOB_NOMATCH)?
        };
        if path_component_has_glob_magic(parent_text) {
            return Err(libc::GLOB_NOMATCH);
        }

        let parent_cstr = CString::new(parent_text.as_bytes()).map_err(|_| libc::GLOB_NOMATCH)?;
        let abs_parent = absolutize_path_for_daemon(parent_cstr.as_c_str());
        let abs_parent_cstr =
            CString::new(abs_parent.as_bytes()).map_err(|_| libc::GLOB_NOMATCH)?;
        let leaf_cstr = CString::new(leaf_pattern.as_bytes()).map_err(|_| libc::GLOB_NOMATCH)?;

        let handle =
            send_dir_open_request(abs_parent_cstr.as_c_str()).map_err(|_| libc::GLOB_NOMATCH)?;
        let entries = match send_dir_read_request(handle) {
            Ok(entries) => entries,
            Err(_) => {
                let _ = send_dir_close_request(handle);
                return Err(libc::GLOB_NOMATCH);
            }
        };
        let _ = send_dir_close_request(handle);

        let mut matches = Vec::new();
        for entry in entries {
            let Ok(name_cstr) = CString::new(entry.name.as_slice()) else {
                continue;
            };
            let matched = unsafe { libc::fnmatch(leaf_cstr.as_ptr(), name_cstr.as_ptr(), 0) == 0 };
            if !matched {
                continue;
            }
            let name = name_cstr.to_string_lossy();
            let matched_path = if parent_text == "." {
                name.into_owned()
            } else {
                parent.join(name.as_ref()).to_string_lossy().into_owned()
            };
            matches.push(matched_path);
        }

        if flags & libc::GLOB_NOSORT == 0 {
            matches.sort();
        }

        Ok(matches)
    }

    type GlobErrFunc = Option<extern "C" fn(*const c_char, c_int) -> c_int>;

    /// Interposed glob function.
    ///
    /// glibc's `glob(3)` walks directories through libc-internal symbols, so
    /// our public `opendir`/`readdir` hooks do not see those lookups. Nim's
    /// `walkFiles` uses `glob`, including package discovery via
    /// `walkFiles(d / "*.nimble")`; synthesize simple basename-pattern matches
    /// from AgentHarborFS when native glob cannot see lower-layer entries.
    stackable_hooks::hook! {
        unsafe fn glob(
            pattern: *const c_char,
            flags: c_int,
            errfunc: GlobErrFunc,
            pglob: *mut libc::glob_t
        ) -> c_int => my_glob {
            let native = stackable_hooks::call_next!(pattern, flags, errfunc, pglob);
            if native != libc::GLOB_NOMATCH || pattern.is_null() || pglob.is_null() {
                return native;
            }

            let pattern_cstr = unsafe { CStr::from_ptr(pattern) };
            log_message(&format!(
                "interposing glob({}, {:#x}) after native GLOB_NOMATCH",
                pattern_cstr.to_string_lossy(),
                flags
            ));

            match synthesize_glob_matches(pattern_cstr, flags) {
                Ok(matches) if !matches.is_empty() => {
                    let rc = unsafe { write_glob_results(pglob, flags, &matches) };
                    if rc == 0 {
                        log_message(&format!("glob synthesized {} AgentHarborFS match(es)", matches.len()));
                        unsafe { clear_errno_after_interpose_success() };
                    }
                    rc
                }
                Ok(_) | Err(_) => native,
            }
        }
    }

    /// Interposed opendir function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    stackable_hooks::hook! {
        unsafe fn opendir(dirname: *const c_char) -> *mut libc::DIR => my_opendir {
            if dirname.is_null() {
                return std::ptr::null_mut();
            }

            let c_path = unsafe { CStr::from_ptr(dirname) };
            log_message(&format!("interposing opendir({})", c_path.to_string_lossy()));

            // The daemon resolves paths against its own namespace and has no
            // notion of the calling process's cwd. Convert relative paths
            // here (cwd is tracked by the shim's chdir/fchdir hooks). Same
            // root cause as the stat/lstat fix above — applies to every
            // path-based op the shim forwards to the daemon.
            let abs_path = absolutize_path_for_daemon(c_path);
            let abs_cpath = match std::ffi::CString::new(abs_path.as_bytes()) {
                Ok(c) => c,
                Err(_) => {
                    log_message("opendir: path contains interior NUL — cannot send to daemon");
                    unsafe { set_errno(libc::EINVAL) };
                    return std::ptr::null_mut();
                }
            };

            // Try to create directory handle with AgentHarborFS entries
            match send_dir_open_request(abs_cpath.as_c_str()) {
                Ok(fscore_handle) => {
                    log_message(&format!("FsCore returned directory handle {}", fscore_handle));
                    let dir_ptr = allocate_dir_handle(fscore_handle, None);
                    log_message(&format!(
                        "returning AgentHarborFsDirHandle for FsCore handle {} at {:?}",
                        fscore_handle, dir_ptr
                    ));
                    dir_ptr
                }
                Err(err) => {
                    // CRITICAL: Do NOT fall back - propagate error
                    log_message(&format!("opendir failed: {} - failing with errno (no fallback)", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    std::ptr::null_mut()
                }
            }
        }
    }

    /// Interposed fdopendir function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, FD-based operations on daemon-managed FDs
    /// must NOT fall back. For inherited FDs, fallback is acceptable.
    stackable_hooks::hook! {
        unsafe fn fdopendir(fd: c_int) -> *mut libc::DIR => my_fdopendir {
            log_message(&format!("interposing fdopendir({})", fd));

            // Resolve the FD to a path via the dirfd tracking table
            let path = resolve_dirfd(fd);
            match path {
                Some(p) => {
                    let path_str = p.to_string_lossy().to_string();
                    log_message(&format!("fdopendir({}) resolved to path: {}", fd, path_str));

                    let c_path = match std::ffi::CString::new(path_str.as_bytes()) {
                        Ok(c) => c,
                        Err(_) => {
                            log_message(&format!("fdopendir({}) failed to create CString", fd));
                            unsafe { set_errno(libc::EINVAL) };
                            return std::ptr::null_mut();
                        }
                    };

                    // Use the same dir_open request as opendir
                    match send_dir_open_request(&c_path) {
                        Ok(fscore_handle) => {
                            log_message(&format!("fdopendir({}) got FsCore directory handle {}", fd, fscore_handle));
                            allocate_dir_handle(fscore_handle, Some(fd))
                        }
                        Err(err) => {
                            log_message(&format!("fdopendir({}) dir_open failed: {} - failing with errno (no fallback)", fd, err));
                            let errno = daemon_error_to_errno(&err);
                            unsafe { set_errno(errno) };
                            std::ptr::null_mut()
                        }
                    }
                }
                None => {
                    // FD not tracked - this may be an inherited FD or one not opened via our hooks.
                    // Fall back to the real fdopendir via the next hook in the chain.
                    log_message(&format!("fdopendir({}) - FD not tracked, falling back to real fdopendir", fd));
                    stackable_hooks::call_real!(fdopendir, fd)
                }
            }
        }
    }

    /// Fill a `libc::dirent` from a daemon-supplied [`DirEntry`].
    ///
    /// Glibc's `dirent` is a fixed-size struct (256-byte `d_name`).
    /// We never produce inode numbers (the daemon doesn't expose one),
    /// so we fabricate a stable hash from the position so anything
    /// keying off `d_ino` won't see all-zeros and dedupe everything to
    /// the first entry. `d_off` advances monotonically so `telldir`/
    /// `seekdir` clients (rare, but glibc itself relies on it for
    /// rewinddir) get a sensible-looking stream offset.
    fn fill_dirent_from_daemon_entry(
        dirent: &mut libc::dirent,
        entry: &DirEntry,
        position: usize,
    ) -> Result<(), &'static str> {
        let name_len = entry.name.len();
        // `d_name` has a 256-byte fixed buffer (`char d_name[256]`)
        // and the contents must be NUL-terminated. Drop entries whose
        // name overflows — they'd never have survived the kernel path
        // resolution anyway (NAME_MAX = 255).
        if name_len >= dirent.d_name.len() {
            return Err("dirent name overflows libc::dirent::d_name");
        }
        dirent.d_ino = (position as u64).wrapping_add(1);
        // glibc's `dirent` has `d_off`; Apple libc has `d_seekoff` instead.
        #[cfg(target_os = "linux")]
        {
            dirent.d_off = position as i64 + 1;
        }
        #[cfg(target_os = "macos")]
        {
            dirent.d_seekoff = position as u64 + 1;
        }
        dirent.d_reclen = std::mem::size_of::<libc::dirent>() as u16;
        dirent.d_type = match entry.kind {
            1 => libc::DT_DIR,
            2 => libc::DT_LNK,
            _ => libc::DT_REG,
        };
        // Copy the name as a C string. `as i8` cast covers the
        // platforms where `c_char` is signed (Linux x86_64).
        for (slot, src) in dirent.d_name.iter_mut().zip(entry.name.iter()) {
            *slot = *src as libc::c_char;
        }
        dirent.d_name[name_len] = 0;
        // Apple's `struct dirent` carries the name's length in `d_namlen`,
        // and readers take the name from it rather than from the NUL
        // (Rust's `std::fs::DirEntry` among them,
        // <https://github.com/rust-lang/rust/blob/master/library/std/src/sys/fs/unix.rs>);
        // left unset, a parked repository came back with an empty or
        // garbage name and `ah agent workspace finish-subset` found it
        // "not parked".
        #[cfg(target_os = "macos")]
        {
            dirent.d_namlen = name_len as u16;
        }
        Ok(())
    }

    /// Interposed readdir function
    stackable_hooks::hook! {
        unsafe fn readdir(dirp: *mut libc::DIR) -> *mut libc::dirent => my_readdir {
            // Fall through to libc for any DIR* the shim didn't allocate
            // (inherited from before LD_PRELOAD, opened via a syscall we
            // don't hook, etc.). Without this fallback `readdir` on
            // such a DIR would mis-cast the pointer and crash.
            let dir = match unsafe { dir_handle_from_ptr(dirp) } {
                Some(d) => d,
                None => {
                    log_message(&format!(
                        "readdir({:?}) - not an AgentHarborFS DIR handle, calling next hook",
                        dirp
                    ));
                    return stackable_hooks::call_next!(dirp);
                }
            };

            // Lazily fetch the full entry list on first call. The
            // daemon protocol returns all entries at once
            // (`send_dir_read_request`); serve them one at a time so
            // standard POSIX iteration patterns work unchanged.
            if !dir.fetched {
                match send_dir_read_request(dir.fscore_handle) {
                    Ok(entries) => {
                        log_message(&format!(
                            "readdir: cached {} entries for handle {}",
                            entries.len(),
                            dir.fscore_handle
                        ));
                        dir.entries = entries;
                        dir.fetched = true;
                    }
                    Err(err) => {
                        if is_inherited_fd_error(&err) {
                            log_message(&format!(
                                "readdir: inherited directory handle ({}), falling back to original",
                                err
                            ));
                            return stackable_hooks::call_next!(dirp);
                        }
                        log_message(&format!(
                            "readdir failed: {} - failing with errno (no fallback)",
                            err
                        ));
                        let errno = daemon_error_to_errno(&err);
                        unsafe { set_errno(errno) };
                        return std::ptr::null_mut();
                    }
                }
            }

            // Advance past entries whose name doesn't fit in `d_name`
            // (very unusual — kernel NAME_MAX = 255). Logging the drop
            // surfaces the data loss instead of silently truncating.
            while dir.position < dir.entries.len() {
                let pos = dir.position;
                let entry = dir.entries[pos].clone();
                dir.position += 1;
                if let Err(why) = fill_dirent_from_daemon_entry(
                    &mut dir.dirent_buf,
                    &entry,
                    pos,
                ) {
                    log_message(&format!(
                        "readdir: skipping entry {:?} ({})",
                        String::from_utf8_lossy(&entry.name),
                        why
                    ));
                    continue;
                }
                log_message(&format!(
                    "readdir: returning entry {} (kind={})",
                    String::from_utf8_lossy(&entry.name),
                    entry.kind
                ));
                return &mut dir.dirent_buf as *mut libc::dirent;
            }

            log_message(&format!(
                "readdir: end of directory for handle {}",
                dir.fscore_handle
            ));
            std::ptr::null_mut()
        }
    }

    /// Interposed `readdir64` function.
    ///
    /// On Linux with `_FILE_OFFSET_BITS=64` (default for nearly every
    /// distro since glibc 2.32), `readdir` and `readdir64` are the same
    /// underlying symbol — but the explicit name is still part of the
    /// glibc ABI and some programs (older builds of git, anything built
    /// with `-D_LARGEFILE64_SOURCE`) call it directly. Without this
    /// hook, libc's own `readdir64` body would dereference our
    /// AgentHarborFsDirHandle as if it were a libc `DIR` struct and hang
    /// (or crash, depending on the magic bits at the right offset).
    /// Delegate to the same body as `readdir`.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn readdir64(dirp: *mut libc::DIR) -> *mut libc::dirent64 => my_readdir64 {
            // `libc::dirent64` is layout-identical to `libc::dirent` on
            // every Linux ABI we care about (glibc/musl, x86_64/arm64),
            // so we can safely reuse the readdir buffer and just
            // cast the returned pointer.
            let dir = match unsafe { dir_handle_from_ptr(dirp) } {
                Some(d) => d,
                None => {
                    log_message(&format!(
                        "readdir64({:?}) - not an AgentHarborFS DIR handle, calling next hook",
                        dirp
                    ));
                    return stackable_hooks::call_next!(dirp);
                }
            };
            if !dir.fetched {
                match send_dir_read_request(dir.fscore_handle) {
                    Ok(entries) => {
                        log_message(&format!(
                            "readdir64: cached {} entries for handle {}",
                            entries.len(),
                            dir.fscore_handle
                        ));
                        dir.entries = entries;
                        dir.fetched = true;
                    }
                    Err(err) => {
                        if is_inherited_fd_error(&err) {
                            return stackable_hooks::call_next!(dirp);
                        }
                        let errno = daemon_error_to_errno(&err);
                        unsafe { set_errno(errno) };
                        return std::ptr::null_mut();
                    }
                }
            }
            while dir.position < dir.entries.len() {
                let pos = dir.position;
                let entry = dir.entries[pos].clone();
                dir.position += 1;
                if fill_dirent_from_daemon_entry(&mut dir.dirent_buf, &entry, pos).is_err() {
                    continue;
                }
                return (&mut dir.dirent_buf as *mut libc::dirent) as *mut libc::dirent64;
            }
            std::ptr::null_mut()
        }
    }

    /// Interposed `readdir_r` function.
    ///
    /// Rust's `std::fs::ReadDir` iterates with `readdir_r` on macOS
    /// (<https://github.com/rust-lang/rust/blob/master/library/std/src/sys/fs/unix.rs>),
    /// and libc's body reads the `DIR` struct directly. Handed one of the
    /// shim's [`AgentHarborFsDirHandle`]s by the `opendir` hook, it read
    /// the wrapper as a libc `DIR` and faulted, which killed every Rust
    /// program that listed a directory of a bound branch (a nested `ah`
    /// under `ah branch exec` died of `SIGSEGV` in `_readdir_unlocked`;
    /// issues/2026-11-26-macos-interpose-branches-leak-between-siblings-and-a-nested-ah-crashes-under-the-shim.org).
    /// POSIX: on success it returns 0 and sets `*result` to `entry`, or to
    /// null at the end of the directory; on failure it returns the error
    /// number (<https://pubs.opengroup.org/onlinepubs/9699919799/functions/readdir_r.html>).
    stackable_hooks::hook! {
        unsafe fn readdir_r(dirp: *mut libc::DIR, entry: *mut libc::dirent, result: *mut *mut libc::dirent) -> c_int => my_readdir_r {
            let dir = match unsafe { dir_handle_from_ptr(dirp) } {
                Some(d) => d,
                None => return stackable_hooks::call_next!(dirp, entry, result),
            };
            if entry.is_null() || result.is_null() {
                return libc::EINVAL;
            }
            if !dir.fetched {
                match send_dir_read_request(dir.fscore_handle) {
                    Ok(entries) => {
                        log_message(&format!(
                            "readdir_r: cached {} entries for handle {}",
                            entries.len(),
                            dir.fscore_handle
                        ));
                        dir.entries = entries;
                        dir.fetched = true;
                    }
                    Err(err) => {
                        if is_inherited_fd_error(&err) {
                            return stackable_hooks::call_next!(dirp, entry, result);
                        }
                        log_message(&format!("readdir_r failed: {err}"));
                        unsafe { *result = std::ptr::null_mut() };
                        return daemon_error_to_errno(&err);
                    }
                }
            }
            while dir.position < dir.entries.len() {
                let pos = dir.position;
                let daemon_entry = dir.entries[pos].clone();
                dir.position += 1;
                // SAFETY: the caller's `entry` is a `struct dirent` it owns.
                let slot = unsafe { &mut *entry };
                if fill_dirent_from_daemon_entry(slot, &daemon_entry, pos).is_err() {
                    continue;
                }
                unsafe { *result = entry };
                return 0;
            }
            unsafe { *result = std::ptr::null_mut() };
            0
        }
    }

    /// Interposed `dirfd` function.
    ///
    /// glibc's body literally `return dirp->fd;`. With our heap
    /// wrapper at `dirp`, the kernel-side fd at that offset is the
    /// magic constant (0x00A6_E7F5…) and any subsequent kernel call
    /// that consumed it would either silently fail with EBADF or
    /// hang waiting for I/O on a nonexistent fd. Programs that probe
    /// `dirfd` (git's template-copy path, tar, find) deserve a
    /// definite EBADF rather than corrupted-pointer derived garbage.
    /// We return `-1` with EBADF for AgentHarborFS-owned DIR handles —
    /// inherited DIR* fall through to the real libc function so
    /// behaviour is preserved for non-shim-owned descriptors.
    stackable_hooks::hook! {
        unsafe fn dirfd(dirp: *mut libc::DIR) -> c_int => my_dirfd {
            if let Some(_dir) = unsafe { dir_handle_from_ptr(dirp) } {
                log_message(&format!(
                    "dirfd({:?}) on AgentHarborFS DIR handle - returning EBADF \
                     (daemon-backed directories have no kernel fd)",
                    dirp
                ));
                unsafe { set_errno(libc::EBADF) };
                return -1;
            }
            stackable_hooks::call_next!(dirp)
        }
    }

    /// Interposed closedir function
    ///
    /// CRITICAL: For daemon-managed handles, must NOT fall back on error.
    /// For inherited handles, fallback is acceptable.
    stackable_hooks::hook! {
        unsafe fn closedir(dirp: *mut libc::DIR) -> c_int => my_closedir {
            log_message(&format!("interposing closedir({:?})", dirp));

            // If this DIR wasn't allocated by us, let libc tear it down.
            // dir_handle_from_ptr's magic check distinguishes inherited
            // DIR* from the wrapper struct `opendir` builds — pass
            // those straight through to the real `closedir`.
            let (fscore_handle, owned_fd) = match unsafe { dir_handle_from_ptr(dirp) } {
                Some(d) => (d.fscore_handle, d.owned_fd),
                None => {
                    log_message(&format!(
                        "closedir({:?}) - not an AgentHarborFS DIR handle, calling next hook",
                        dirp
                    ));
                    let native_fd = stackable_hooks::call_real!(dirfd, dirp);
                    if native_fd >= 0 {
                        with_dirfd_mapping(|mapping| {
                            mapping.remove_path(native_fd);
                            log_message(&format!(
                                "closedir({:?}) removed native dirfd {} tracking",
                                dirp, native_fd
                            ));
                        });
                        FD_HANDLE_MAP.lock().unwrap().remove(&native_fd);
                    }
                    return stackable_hooks::call_next!(dirp);
                }
            };

            // Send DirClose request to FsCore.
            let close_rc = match send_dir_close_request(fscore_handle) {
                Ok(()) => {
                    log_message(&format!("FsCore closedir succeeded for handle {}", fscore_handle));
                    0
                }
                Err(err) => {
                    log_message(&format!(
                        "closedir failed: {} - propagating errno (no fallback)",
                        err
                    ));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
            };
            let dir_close_errno = if close_rc < 0 {
                unsafe { get_errno() }
            } else {
                0
            };

            let fd_close_rc = if let Some(fd) = owned_fd {
                with_dirfd_mapping(|mapping| {
                    mapping.remove_path(fd);
                    log_message(&format!("removed fd {} from tracking after closedir", fd));
                });
                FD_HANDLE_MAP.lock().unwrap().remove(&fd);
                let rc = stackable_hooks::call_real!(close, fd);
                if rc < 0 {
                    log_message(&format!("closedir failed to close owned fd {}", fd));
                } else {
                    log_message(&format!("closedir closed owned fd {}", fd));
                }
                rc
            } else {
                0
            };

            // Drop the wrapper allocation regardless of close_rc.
            // Leaking it would keep the entry cache around forever and
            // any subsequent `readdir` on a freed pointer would crash
            // — we already told the kernel-side caller that the dir is
            // closed.
            unsafe { drop(Box::from_raw(dirp as *mut AgentHarborFsDirHandle)) };
            if close_rc < 0 {
                unsafe { set_errno(dir_close_errno) };
                close_rc
            } else if fd_close_rc < 0 {
                -1
            } else {
                0
            }
        }
    }

    /// Returns true for kernel virtual filesystems / system-managed paths
    /// whose contents are per-process or per-host and must NEVER be routed
    /// through the daemon. The daemon resolves these in *its own* process
    /// context, which produces wildly wrong answers — e.g. `/proc/self/exe`
    /// from the daemon points at `agentharborfs-daemon`, so a sandboxed `koch`'s
    /// `getAppDir()` ends up at `target/release/` instead of the workspace
    /// and `cloneDependency("dist", ...)` clones to the wrong place.
    fn is_system_passthrough_path(p: &str) -> bool {
        p.starts_with("/proc/")
            || p.starts_with("/sys/")
            || p == "/nix"
            || p == "/nix/store"
            || p.starts_with("/nix/store/")
            || p == "/nix/var"
            || p == "/nix/var/nix"
            || p == "/nix/var/nix/profiles"
            || p.starts_with("/nix/var/nix/profiles/")
            || p.starts_with("/run/current-system/")
            || p.starts_with("/run/booted-system/")
            || p.starts_with("/etc/static/")
            || p == "/etc/resolv.conf"
    }

    fn should_passthrough_path_to_libc(path: &str) -> bool {
        is_system_passthrough_path(path) || is_sandbox_tmp_passthrough_path(Path::new(path))
    }

    pub(super) fn normalize_interpose_realpath(path: &Path) -> PathBuf {
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
                std::path::Component::RootDir => normalized.push(Path::new("/")),
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    let _ = normalized.pop();
                }
                std::path::Component::Normal(part) => normalized.push(part),
            }
        }
        let normalized = if normalized.as_os_str().is_empty() {
            PathBuf::from("/")
        } else {
            normalized
        };

        if is_configured_native_tmp_path(&normalized) {
            normalized
        } else {
            translate_backstore_path_to_workspace(&normalized)
        }
    }

    #[cfg(target_os = "macos")]
    fn normalize_interpose_executable_path(path: &Path) -> PathBuf {
        let staged_source = path.file_name().and_then(|name| {
            let name = name.to_string_lossy();
            let rest = name.strip_prefix(".ah-exec-")?;
            let (pid, source_name) = rest.split_once('-')?;
            if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            Some(path.with_file_name(source_name))
        });

        normalize_interpose_realpath(staged_source.as_deref().unwrap_or(path))
    }

    unsafe fn copy_realpath_result(resolved: &CString, resolved_path: *mut c_char) -> *mut c_char {
        let bytes = resolved.as_bytes_with_nul();
        let destination = if resolved_path.is_null() {
            unsafe { libc::malloc(bytes.len()) as *mut c_char }
        } else {
            resolved_path
        };
        if destination.is_null() {
            unsafe { set_errno(libc::ENOMEM) };
            return std::ptr::null_mut();
        }
        unsafe {
            std::ptr::copy_nonoverlapping(resolved.as_ptr(), destination, bytes.len());
        }
        destination
    }

    /// Interposed realpath function.
    ///
    /// Native realpath only sees the interpose backstore mount. Lower-layer
    /// AgentHarborFS files may be visible to daemon-mediated stat/open while absent
    /// from that backstore, which breaks resolvers such as Nim's
    /// `expandFilename`. Try libc first for exact host behavior, then synthesize
    /// a daemon-validated absolute path for virtual lower entries.
    stackable_hooks::hook! {
        unsafe fn realpath(path: *const c_char, resolved_path: *mut c_char) -> *mut c_char => my_realpath {
            if path.is_null() {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("realpath: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return std::ptr::null_mut();
            }

            let path_text = c_path.to_string_lossy();
            log_message(&format!("interposing realpath({})", path_text));

            if should_passthrough_path_to_libc(&path_text) {
                log_message(&format!(
                    "fast-path: realpath({}) routed to libc (native passthrough path)",
                    path_text
                ));
                return stackable_hooks::call_next!(path, resolved_path);
            }

            let native = stackable_hooks::call_next!(path, resolved_path);
            if !native.is_null() {
                let native_path = unsafe { CStr::from_ptr(native) };
                let normalized =
                    normalize_interpose_realpath(Path::new(&native_path.to_string_lossy().into_owned()));
                let normalized_bytes = normalized.to_string_lossy();
                if normalized_bytes.as_ref() == native_path.to_string_lossy() {
                    return native;
                }

                let Ok(resolved) = CString::new(normalized_bytes.as_bytes()) else {
                    unsafe { set_errno(libc::EINVAL) };
                    return std::ptr::null_mut();
                };
                let result = unsafe { copy_realpath_result(&resolved, resolved_path) };
                if resolved_path.is_null() {
                    unsafe { libc::free(native as *mut libc::c_void) };
                }
                if !result.is_null() {
                    log_message(&format!(
                        "realpath normalized native backstore path {} -> {}",
                        native_path.to_string_lossy(),
                        resolved.to_string_lossy()
                    ));
                    unsafe { clear_errno_after_interpose_success() };
                }
                return result;
            }
            let native_errno = unsafe { get_errno() };
            if native_errno != libc::ENOENT && native_errno != libc::ENOTDIR {
                return std::ptr::null_mut();
            }

            let absolute = absolutize_path_for_daemon(c_path);
            let absolute_cstr = match CString::new(absolute.as_str()) {
                Ok(path) => path,
                Err(_) => {
                    unsafe { set_errno(libc::EINVAL) };
                    return std::ptr::null_mut();
                }
            };

            match send_stat_request_typed(absolute_cstr.as_c_str()) {
                Ok(_) => {
                    let normalized = normalize_interpose_realpath(Path::new(&absolute));
                    let resolved = match CString::new(normalized.to_string_lossy().as_bytes()) {
                        Ok(path) => path,
                        Err(_) => {
                            unsafe { set_errno(libc::EINVAL) };
                            return std::ptr::null_mut();
                        }
                    };
                    let result = unsafe { copy_realpath_result(&resolved, resolved_path) };
                    if !result.is_null() {
                        log_message(&format!(
                            "realpath synthesized daemon-visible path {}",
                            resolved.to_string_lossy()
                        ));
                        unsafe { clear_errno_after_interpose_success() };
                    }
                    result
                }
                Err(InterposeError::NeverConnected(_)) => {
                    unsafe { set_errno(native_errno) };
                    std::ptr::null_mut()
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    std::ptr::null_mut()
                }
                Err(_) => {
                    unsafe { set_errno(libc::EIO) };
                    std::ptr::null_mut()
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        #[link_name = "realpath$DARWIN_EXTSN"]
        fn realpath_darwin_extsn_symbol(
            path: *const c_char,
            resolved_path: *mut c_char,
        ) -> *mut c_char;

        #[link_name = "__stackable_dispatch_realpath"]
        fn stackable_dispatch_realpath_symbol(
            path: *const c_char,
            resolved_path: *mut c_char,
        ) -> *mut c_char;
    }

    #[cfg(target_os = "macos")]
    unsafe extern "C" fn realpath_darwin_extsn_replacement(
        path: *const c_char,
        resolved_path: *mut c_char,
    ) -> *mut c_char {
        unsafe { stackable_dispatch_realpath_symbol(path, resolved_path) }
    }

    #[cfg(target_os = "macos")]
    #[allow(non_upper_case_globals)]
    #[link_section = "__DATA,__interpose"]
    #[used]
    static __AGENTHARBORFS_INTERPOSE_realpath_DARWIN_EXTSN:
        stackable_hooks::dyld_insert_libraries::Interpose =
        stackable_hooks::dyld_insert_libraries::Interpose {
            replacement: realpath_darwin_extsn_replacement as *const (),
            replacee: realpath_darwin_extsn_symbol as *const (),
        };

    /// Interposed readlink function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    /// EXCEPTION: kernel virtual filesystems (/proc, /sys, …) are per-process
    /// and must be resolved by the kernel directly, not by the daemon.
    stackable_hooks::hook! {
        unsafe fn readlink(pathname: *const c_char, buf: *mut c_char, bufsiz: libc::size_t) -> libc::ssize_t => my_readlink {
            if pathname.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(pathname) };
            let path_str = c_path.to_string_lossy();
            log_message(&format!("interposing readlink({}, bufsiz={})", path_str, bufsiz));

            if should_passthrough_path_to_libc(&path_str) {
                log_message(&format!(
                    "fast-path: readlink({}) routed to libc (native passthrough path)",
                    path_str
                ));
                return stackable_hooks::call_next!(pathname, buf, bufsiz);
            }

            match send_readlink_request(c_path) {
                Ok(link_target) => {
                    // Copy the link target to the provided buffer
                    let target_bytes = link_target.as_bytes();
                    let copy_len = std::cmp::min(target_bytes.len(), bufsiz);
                    if !buf.is_null() && copy_len > 0 {
                        unsafe {
                            std::ptr::copy_nonoverlapping(target_bytes.as_ptr() as *const c_char, buf, copy_len);
                        }
                    }
                    log_message(&format!("readlink succeeded, returning {} bytes", copy_len));
                    copy_len as libc::ssize_t
                }
                Err(err) => {
                    // CRITICAL: Do NOT fall back - propagate error
                    log_message(&format!("readlink failed: {} - failing with errno (no fallback)", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    /// Interposed readlinkat function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    /// EXCEPTION: kernel virtual filesystems (/proc, /sys, …) are per-process
    /// and must be resolved by the kernel directly, not by the daemon.
    stackable_hooks::hook! {
        unsafe fn readlinkat(dirfd: c_int, pathname: *const c_char, buf: *mut c_char, bufsiz: libc::size_t) -> libc::ssize_t => my_readlinkat {
            if pathname.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(pathname) };
            let path_str = c_path.to_string_lossy();
            log_message(&format!("interposing readlinkat({}, {}, bufsiz={})", dirfd, path_str, bufsiz));

            if should_passthrough_path_to_libc(&path_str) {
                log_message(&format!(
                    "fast-path: readlinkat({}, {}) routed to libc (native passthrough path)",
                    dirfd, path_str
                ));
                return stackable_hooks::call_next!(dirfd, pathname, buf, bufsiz);
            }

            // For non-/proc paths fall through to readlink by absolutising
            // through the dirfd map and re-using send_readlink_request.
            let abs = resolve_at_path(dirfd, c_path);
            let abs_str = abs.to_string_lossy().into_owned();
            let c_abs = match std::ffi::CString::new(abs_str) {
                Ok(s) => s,
                Err(_) => {
                    unsafe { set_errno(libc::EINVAL) };
                    return -1;
                }
            };
            match send_readlink_request(c_abs.as_c_str()) {
                Ok(link_target) => {
                    let target_bytes = link_target.as_bytes();
                    let copy_len = std::cmp::min(target_bytes.len(), bufsiz);
                    if !buf.is_null() && copy_len > 0 {
                        unsafe {
                            std::ptr::copy_nonoverlapping(target_bytes.as_ptr() as *const c_char, buf, copy_len);
                        }
                    }
                    log_message(&format!("readlinkat succeeded, returning {} bytes", copy_len));
                    copy_len as libc::ssize_t
                }
                Err(err) => {
                    log_message(&format!("readlinkat failed: {} - failing with errno (no fallback)", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    // Note: _INODE64 variants are not implemented as they require symbol names with '$'
    // which is not valid in Rust function names. The base functions handle the common case.

    /// Convert a connection error to the appropriate InterposeError type.
    /// If socket is not configured, returns NeverConnected (allows graceful fallback).
    /// If socket is configured, returns ConnectionFailed (fail with EIO).
    fn connection_error(msg: String) -> InterposeError {
        if msg == ERR_RECONNECT_IN_PROGRESS {
            InterposeError::NeverConnected(msg)
        } else if is_socket_configured() {
            InterposeError::ConnectionFailed(msg)
        } else {
            InterposeError::NeverConnected(msg)
        }
    }

    /// Convert a possibly-relative path into the absolute form the daemon
    /// can resolve against its own namespace.
    ///
    /// The daemon has no notion of the calling process's cwd, so a bare
    /// relative path like `"koch.nim"` from `bash`'s `[ -f koch.nim ]`
    /// resolves to "not found" no matter how the workspace is configured.
    /// Path-based hooks (`stat`, `lstat`, …) must always send absolute
    /// paths. Symlinks and `..` are deliberately *not* canonicalized here
    /// — `lstat` must observe symlinks at the requested path, and
    /// canonicalize() also fails for paths that don't exist yet.
    fn absolutize_path_for_daemon(path: &CStr) -> String {
        let raw = path.to_string_lossy().into_owned();
        let p = Path::new(&raw);
        let absolute = if p.is_absolute() {
            PathBuf::from(raw)
        } else {
            let cwd = with_dirfd_mapping(|mapping| mapping.cwd.clone());
            cwd.join(p)
        };

        translate_backstore_path_to_workspace(&absolute).to_string_lossy().into_owned()
    }

    /// Send stat request and receive file status.
    ///
    /// This is a PATH-BASED operation. Per AgentHarborFS critical requirements, ALL daemon
    /// errors must be propagated to the application - no fallback to real syscalls.
    ///
    /// Returns:
    /// - `Ok(StatData)` on success
    /// - `Err(InterposeError::DaemonError)` when the daemon returns an error
    /// - `Err(InterposeError::ConnectionFailed)` for connection/communication failures
    fn send_stat_request_typed(path: &CStr) -> Result<StatData, InterposeError> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::stat(path_str);

        match send_request(request, |response| match response {
            Response::Stat(stat_response) => {
                log_message("received stat response");
                Some(Ok(stat_response.stat))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(stat)) => Ok(stat),
            // Path-based operation: always propagate daemon errors, never fall back
            Ok(Err(daemon_err)) => Err(InterposeError::DaemonError(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send lstat request and receive file status (without following symlinks).
    ///
    /// This is a PATH-BASED operation. Per AgentHarborFS critical requirements, ALL daemon
    /// errors must be propagated to the application - no fallback to real syscalls.
    ///
    /// Returns:
    /// - `Ok(StatData)` on success
    /// - `Err(InterposeError::DaemonError)` when the daemon returns an error
    /// - `Err(InterposeError::ConnectionFailed)` for connection/communication failures
    fn send_lstat_request_typed(path: &CStr) -> Result<StatData, InterposeError> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::lstat(path_str);

        match send_request(request, |response| match response {
            Response::Lstat(lstat_response) => {
                log_message("received lstat response");
                Some(Ok(lstat_response.stat))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(stat)) => Ok(stat),
            // Path-based operation: always propagate daemon errors, never fall back
            Ok(Err(daemon_err)) => Err(InterposeError::DaemonError(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send fstat request and receive file status for open file descriptor.
    ///
    /// This is an FD-BASED operation. For inherited FDs (stdin/stdout/stderr, FDs opened
    /// before the shim was loaded), fallback to real syscall is acceptable since these
    /// FDs existed before sandboxing and are not security-relevant.
    ///
    /// Returns:
    /// - `Ok(StatData)` on success
    /// - `Err(InterposeError::DaemonError)` when the daemon returns an error for a managed fd
    /// - `Err(InterposeError::InheritedFd)` when the fd is an inherited one not known to daemon
    /// - `Err(InterposeError::ConnectionFailed)` for connection/communication failures
    fn send_fstat_request_typed(fd: c_int) -> Result<StatData, InterposeError> {
        // If the fd isn't in FD_HANDLE_MAP, it wasn't allocated by the
        // daemon — it's either an inherited fd (stdin/stdout/stderr, or
        // a parent process's fd) or a fast-path fd (read-only opens of
        // /nix/store, /proc, etc. that bypassed the daemon).
        //
        // CRITICAL: do NOT send `fd as u32` as a handle_token. The daemon's
        // handle space is unrelated to fd numbers, so `fd as u32` will
        // collide with an unrelated real daemon handle that happens to
        // have the same numeric value, and the daemon will return stat
        // data for the wrong file. binutils ld processing libc.so.6 was
        // the canonical victim: ld fast-path-opened libc.so.6 to fd 212,
        // then fstat'd it. The shim's "use fd as token" fallback hit
        // daemon handle 212 (a workspace file from an earlier daemon-
        // mediated open), the daemon returned its stat, and ld parsed
        // libc.so.6 against that file's size + offsets — silently
        // truncating the dynamic symbol table and surfacing as
        // "undefined reference to _dl_audit_preinit@GLIBC_PRIVATE"
        // style link errors.
        let handle_token = match FD_HANDLE_MAP.lock().unwrap().get(&fd).copied() {
            Some(token) => token,
            None => {
                return Err(InterposeError::InheritedFd(format!(
                    "fd {} not tracked by daemon",
                    fd
                )));
            }
        };
        log_message(&format!(
            "fstat fd {} routed to daemon handle {}",
            fd, handle_token
        ));
        let request = Request::fstat(handle_token);

        match send_request(request, |response| match response {
            Response::Fstat(fstat_response) => {
                log_message(&format!("received fstat response for fd {}", fd));
                Some(Ok(fstat_response.stat))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(stat)) => Ok(stat),
            // FD-based operation: classify error to detect inherited FDs
            Ok(Err(daemon_err)) => Err(classify_fd_error(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send ftruncate request to truncate file by file descriptor.
    /// FD-BASED operation: returns InterposeError for inherited fd classification.
    fn send_ftruncate_request_typed(fd: c_int, length: off_t) -> Result<(), InterposeError> {
        // See send_fstat_request_typed for the rationale on rejecting
        // untracked fds — using `fd as u32` collides with unrelated
        // daemon handles.
        let handle_token = match FD_HANDLE_MAP.lock().unwrap().get(&fd).copied() {
            Some(token) => token,
            None => {
                return Err(InterposeError::InheritedFd(format!(
                    "fd {} not tracked by daemon",
                    fd
                )));
            }
        };
        let request = Request::ftruncate(handle_token, length as u64);

        match send_request(request, |response| match response {
            Response::Ftruncate(_) => {
                log_message(&format!("received ftruncate response for fd {}", fd));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(daemon_err)) => Err(classify_fd_error(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send futimes request to change file timestamps by file descriptor.
    /// FD-BASED operation: returns InterposeError for inherited fd classification.
    fn send_futimes_request_typed(
        fd: c_int,
        times: Option<&[timespec; 2]>,
    ) -> Result<(), InterposeError> {
        // See send_fstat_request_typed for the rationale on rejecting
        // untracked fds — using `fd as u32` collides with unrelated
        // daemon handles.
        let handle_token = match FD_HANDLE_MAP.lock().unwrap().get(&fd).copied() {
            Some(token) => token,
            None => {
                return Err(InterposeError::InheritedFd(format!(
                    "fd {} not tracked by daemon",
                    fd
                )));
            }
        };
        let times_data = times.map(|t| {
            (
                TimespecData {
                    tv_sec: t[0].tv_sec as u64,
                    tv_nsec: t[0].tv_nsec as u32,
                },
                TimespecData {
                    tv_sec: t[1].tv_sec as u64,
                    tv_nsec: t[1].tv_nsec as u32,
                },
            )
        });
        let request = Request::futimes(handle_token, times_data);

        match send_request(request, |response| match response {
            Response::Futimes(_) => {
                log_message(&format!("received futimes response for fd {}", fd));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(daemon_err)) => Err(classify_fd_error(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send futimens request to change file timestamps by file descriptor (nanosecond precision).
    /// FD-BASED operation: returns InterposeError for inherited fd classification.
    fn send_futimens_request_typed(
        fd: c_int,
        times: Option<&[timespec; 2]>,
    ) -> Result<(), InterposeError> {
        // See send_fstat_request_typed for the rationale on rejecting
        // untracked fds — using `fd as u32` collides with unrelated
        // daemon handles.
        let handle_token = match FD_HANDLE_MAP.lock().unwrap().get(&fd).copied() {
            Some(token) => token,
            None => {
                return Err(InterposeError::InheritedFd(format!(
                    "fd {} not tracked by daemon",
                    fd
                )));
            }
        };
        let times_data = times.map(|t| {
            (
                TimespecData {
                    tv_sec: t[0].tv_sec as u64,
                    tv_nsec: t[0].tv_nsec as u32,
                },
                TimespecData {
                    tv_sec: t[1].tv_sec as u64,
                    tv_nsec: t[1].tv_nsec as u32,
                },
            )
        });
        let request = Request::futimens(handle_token, times_data);

        match send_request(request, |response| match response {
            Response::Futimens(_) => {
                log_message(&format!("received futimens response for fd {}", fd));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(daemon_err)) => Err(classify_fd_error(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send fstatat request and receive file status relative to directory fd.
    ///
    /// This is a path-based operation, so daemon-reported failures must remain
    /// fail-closed. A process that loaded the shim without configuring a socket,
    /// however, must be able to degrade to the native syscall as documented.
    fn send_fstatat_request_typed(
        dirfd: c_int,
        path: &CStr,
        flags: c_int,
    ) -> Result<StatData, InterposeError> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let request = Request::fstatat(path_str.clone(), flags as u32);

        match send_request(request, |response| match response {
            Response::Fstatat(fstatat_response) => {
                log_message(&format!(
                    "received fstatat response for resolved path {}",
                    path_str
                ));
                Some(Ok(fstatat_response.stat))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(stat)) => Ok(stat),
            Ok(Err(daemon_err)) => Err(InterposeError::DaemonError(daemon_err)),
            Err(connection_err) => Err(connection_error(connection_err)),
        }
    }

    fn valid_access_mode(mode: c_int) -> bool {
        mode & !(libc::R_OK | libc::W_OK | libc::X_OK) == 0
    }

    fn current_groups_contain(gid: gid_t) -> bool {
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if count <= 0 {
            return false;
        }

        let mut groups = vec![0 as gid_t; count as usize];
        let actual = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
        if actual <= 0 {
            return false;
        }
        groups.truncate(actual as usize);
        groups.into_iter().any(|group| group == gid)
    }

    fn access_bits_for_identity(stat: &StatData, uid: uid_t, gid: gid_t) -> c_int {
        if uid == stat.st_uid as uid_t {
            ((stat.st_mode >> 6) & 0o7) as c_int
        } else if gid == stat.st_gid as gid_t || current_groups_contain(stat.st_gid as gid_t) {
            ((stat.st_mode >> 3) & 0o7) as c_int
        } else {
            (stat.st_mode & 0o7) as c_int
        }
    }

    fn access_is_allowed(stat: &StatData, mode: c_int, use_effective_ids: bool) -> bool {
        if mode == libc::F_OK {
            return true;
        }

        let uid = if use_effective_ids {
            unsafe { libc::geteuid() }
        } else {
            unsafe { libc::getuid() }
        };
        let gid = if use_effective_ids {
            unsafe { libc::getegid() }
        } else {
            unsafe { libc::getgid() }
        };

        // Match Linux access(2) root semantics closely enough for interpose
        // workloads: read/write are allowed by DAC override, but execute
        // still requires at least one execute bit on regular files.
        if uid == 0 {
            return (mode & libc::X_OK) == 0 || (stat.st_mode & 0o111) != 0;
        }

        let allowed = access_bits_for_identity(stat, uid, gid);
        if (mode & libc::R_OK) != 0 && (allowed & 0o4) == 0 {
            return false;
        }
        if (mode & libc::W_OK) != 0 && (allowed & 0o2) == 0 {
            return false;
        }
        if (mode & libc::X_OK) != 0 && (allowed & 0o1) == 0 {
            return false;
        }
        true
    }

    fn finish_access_check(
        stat_result: Result<StatData, InterposeError>,
        mode: c_int,
        use_effective_ids: bool,
        syscall_name: &str,
    ) -> c_int {
        match stat_result {
            Ok(stat) => {
                if access_is_allowed(&stat, mode, use_effective_ids) {
                    log_message(&format!("{syscall_name} succeeded"));
                    unsafe { clear_errno_after_interpose_success() };
                    0
                } else {
                    log_message(&format!("{syscall_name} denied by mode bits"));
                    unsafe { set_errno(libc::EACCES) };
                    -1
                }
            }
            Err(InterposeError::DaemonError(err)) => {
                log_message(&format!("{syscall_name} failed (daemon error): {err}"));
                unsafe { set_errno(daemon_error_to_errno(&err)) };
                -1
            }
            Err(InterposeError::InheritedFd(_)) => {
                log_message(&format!(
                    "{syscall_name} failed: unexpected InheritedFd error for path operation"
                ));
                unsafe { set_errno(libc::EIO) };
                -1
            }
            Err(InterposeError::ConnectionFailed(err)) => {
                log_message(&format!(
                    "{syscall_name} failed (connection): {err} - failing with EIO"
                ));
                unsafe { set_errno(libc::EIO) };
                -1
            }
            Err(InterposeError::NeverConnected(_)) => {
                // Caller must provide the native fallback because access(2)
                // and faccessat(2) have different argument lists.
                unsafe { set_errno(0) };
                -2
            }
        }
    }

    /// Send chown request to change file owner and group
    fn send_chown_request(path: &CStr, uid: uid_t, gid: gid_t) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::chown(path_str, uid, gid);

        send_request(request, |response| match response {
            Response::Chown(_) => {
                log_message("received chown response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send lchown request to change file owner and group (without following symlinks)
    fn send_lchown_request(path: &CStr, uid: uid_t, gid: gid_t) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::lchown(path_str, uid, gid);

        send_request(request, |response| match response {
            Response::Lchown(_) => {
                log_message("received lchown response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send fchown request to change file owner and group by file descriptor
    fn send_fchown_request(fd: c_int, uid: uid_t, gid: gid_t) -> Result<(), InterposeError> {
        // See send_fstat_request_typed for the rationale on rejecting
        // untracked fds — using `fd as u32` collides with unrelated
        // daemon handles.
        let handle_token = match FD_HANDLE_MAP.lock().unwrap().get(&fd).copied() {
            Some(token) => token,
            None => {
                return Err(InterposeError::InheritedFd(format!(
                    "fd {} not tracked by daemon",
                    fd
                )));
            }
        };
        let request = Request::fchown(handle_token, uid, gid);

        match send_request(request, |response| match response {
            Response::Fchown(_) => {
                log_message(&format!("received fchown response for fd {}", fd));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(daemon_err)) => Err(classify_fd_error(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send fchownat request to change file owner and group relative to directory fd
    fn send_fchownat_request(
        dirfd: c_int,
        path: &CStr,
        uid: uid_t,
        gid: gid_t,
        flags: c_int,
    ) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let request = Request::fchownat(path_str.clone(), uid, gid, flags as u32);

        send_request(request, |response| match response {
            Response::Fchownat(_) => {
                log_message(&format!(
                    "received fchownat response for resolved path {}",
                    path_str
                ));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send chmod request to change file mode
    fn send_chmod_request(path: &CStr, mode: mode_t) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::chmod(path_str, mode as u32);

        send_request(request, |response| match response {
            Response::Chmod(_) => {
                log_message("received chmod response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send fchmod request to change file mode by file descriptor
    /// Returns Result<(), InterposeError> to properly classify daemon errors for FD-based fallback
    fn send_fchmod_request_typed(fd: c_int, mode: mode_t) -> Result<(), InterposeError> {
        // See send_fstat_request_typed for the rationale on rejecting
        // untracked fds — using `fd as u32` collides with unrelated
        // daemon handles.
        let handle_token = match FD_HANDLE_MAP.lock().unwrap().get(&fd).copied() {
            Some(token) => token,
            None => {
                return Err(InterposeError::InheritedFd(format!(
                    "fd {} not tracked by daemon",
                    fd
                )));
            }
        };
        let request = Request::fchmod(handle_token, mode as u32);

        match send_request(request, |response| match response {
            Response::Fchmod(_) => {
                log_message(&format!("received fchmod response for fd {}", fd));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(())) => Ok(()),
            // FD-based operation: classify error to detect inherited FDs
            Ok(Err(daemon_err)) => Err(classify_fd_error(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send fchmodat request to change file mode relative to directory fd
    fn send_fchmodat_request(
        dirfd: c_int,
        path: &CStr,
        mode: mode_t,
        flags: c_int,
    ) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let request = Request::fchmodat(path_str.clone(), mode as u32, flags as u32);

        send_request(request, |response| match response {
            Response::Fchmodat(_) => {
                log_message(&format!(
                    "received fchmodat response for resolved path {}",
                    path_str
                ));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send statfs request to get filesystem statistics
    fn send_statfs_request(path: &CStr) -> Result<StatfsData, String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::statfs(path_str);

        send_request(request, |response| match response {
            Response::Statfs(statfs_response) => {
                log_message("received statfs response");
                Some(Ok(statfs_response.statfs))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send fstatfs request to get filesystem statistics by file descriptor
    /// Send fstatfs request with proper error classification for FD-based fallback
    fn send_fstatfs_request_typed(fd: c_int) -> Result<StatfsData, InterposeError> {
        // See send_fstat_request_typed for the rationale on rejecting
        // untracked fds. The daemon's fstatfs request takes a handle
        // token, not the process-local fd number.
        let handle_token = match FD_HANDLE_MAP.lock().unwrap().get(&fd).copied() {
            Some(token) => token,
            None => {
                return Err(InterposeError::InheritedFd(format!(
                    "fd {} not tracked by daemon",
                    fd
                )));
            }
        };
        let request = Request::fstatfs(handle_token);

        match send_request(request, |response| match response {
            Response::Fstatfs(fstatfs_response) => {
                log_message(&format!("received fstatfs response for fd {}", fd));
                Some(Ok(fstatfs_response.statfs))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        }) {
            Ok(Ok(statfs)) => Ok(statfs),
            // FD-based operation: classify error to detect inherited FDs
            Ok(Err(daemon_err)) => Err(classify_fd_error(daemon_err)),
            Err(conn_err) => Err(connection_error(conn_err)),
        }
    }

    /// Send truncate request to change file size
    fn send_truncate_request(path: &CStr, length: off_t) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::truncate(path_str, length as u64);

        send_request(request, |response| match response {
            Response::Truncate(_) => {
                log_message("received truncate response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send ftruncate request to change file size by file descriptor
    /// Send utimes request to change file access and modification times
    fn send_utimes_request(path: &CStr, times: Option<&[timespec; 2]>) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let times_data = times.map(|t| {
            (
                TimespecData {
                    tv_sec: t[0].tv_sec as u64,
                    tv_nsec: t[0].tv_nsec as u32,
                },
                TimespecData {
                    tv_sec: t[1].tv_sec as u64,
                    tv_nsec: t[1].tv_nsec as u32,
                },
            )
        });
        let request = Request::utimes(path_str, times_data);

        send_request(request, |response| match response {
            Response::Utimes(_) => {
                log_message("received utimes response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send utimensat request to change file access and modification times relative to directory fd
    fn send_utimensat_request(
        dirfd: c_int,
        path: &CStr,
        times: Option<&[timespec; 2]>,
        flags: c_int,
    ) -> Result<(), String> {
        // When `AT_SYMLINK_NOFOLLOW` is set the caller wants to update
        // the symlink's own times, so resolve only the parent — never
        // follow a leaf symlink in our path-normalisation step (which
        // would otherwise send the symlink's target to the daemon and
        // silently break the nofollow contract).
        let nofollow = (flags & libc::AT_SYMLINK_NOFOLLOW) != 0;
        let resolved_path = if nofollow {
            resolve_at_path_nofollow_leaf(dirfd, path)
        } else {
            resolve_at_path(dirfd, path)
        };
        let path_str = resolved_path.to_string_lossy().into_owned();
        let times_data = times.map(|t| {
            (
                TimespecData {
                    tv_sec: t[0].tv_sec as u64,
                    tv_nsec: t[0].tv_nsec as u32,
                },
                TimespecData {
                    tv_sec: t[1].tv_sec as u64,
                    tv_nsec: t[1].tv_nsec as u32,
                },
            )
        });
        let request = Request::utimensat(path_str.clone(), times_data, flags as u32);

        send_request(request, |response| match response {
            Response::Utimensat(_) => {
                log_message(&format!(
                    "received utimensat response for resolved path {}",
                    path_str
                ));
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Interposed stat function
    stackable_hooks::hook! {
        unsafe fn access(path: *const c_char, mode: c_int) -> c_int => my_access {
            if path.is_null() {
                unsafe { set_errno(libc::EFAULT) };
                return -1;
            }
            if !valid_access_mode(mode) {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                unsafe { set_errno(errno) };
                return -1;
            }

            log_message(&format!(
                "interposing access({}, {:#x})",
                c_path.to_string_lossy(),
                mode
            ));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_metadata_or_system_path(&absolute) {
                log_message("access: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(path, mode);
            }

            let result = finish_access_check(
                send_stat_request_typed(c_path),
                mode,
                false,
                "access",
            );
            if result == -2 {
                log_message("access: socket not configured, falling back to native syscall");
                stackable_hooks::call_next!(path, mode)
            } else {
                result
            }
        }
    }

    stackable_hooks::hook! {
        unsafe fn faccessat(dirfd: c_int, path: *const c_char, mode: c_int, flags: c_int) -> c_int => my_faccessat {
            if path.is_null() {
                unsafe { set_errno(libc::EFAULT) };
                return -1;
            }
            if !valid_access_mode(mode) {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            let supported_flags = libc::AT_EACCESS | libc::AT_SYMLINK_NOFOLLOW;
            if flags & !supported_flags != 0 {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                unsafe { set_errno(errno) };
                return -1;
            }

            log_message(&format!(
                "interposing faccessat({}, {}, {:#x}, {:#x})",
                dirfd,
                c_path.to_string_lossy(),
                mode,
                flags
            ));

            let stat_flags = flags & libc::AT_SYMLINK_NOFOLLOW;
            if is_untracked_positive_dirfd(dirfd) && !Path::new(c_path.to_string_lossy().as_ref()).is_absolute() {
                if let Some(resolved_path) = resolve_native_dirfd_at_path(dirfd, c_path) {
                    let resolved_str = resolved_path.to_string_lossy();
                    if is_agentharborfs_daemon_workspace_path(&resolved_path) {
                        log_message(&format!(
                            "faccessat: inherited dirfd resolved to workspace path {}, routing through daemon",
                            resolved_str
                        ));
                        let c_resolved = match CString::new(resolved_str.as_bytes()) {
                            Ok(path) => path,
                            Err(_) => {
                                unsafe { set_errno(libc::EINVAL) };
                                return -1;
                            }
                        };
                        let stat_result = if stat_flags != 0 {
                            send_lstat_request_typed(c_resolved.as_c_str())
                        } else {
                            send_stat_request_typed(c_resolved.as_c_str())
                        };
                        let result = finish_access_check(
                            stat_result,
                            mode,
                            (flags & libc::AT_EACCESS) != 0,
                            "faccessat",
                        );
                        if result == -2 {
                            log_message("faccessat: socket not configured, falling back to native syscall");
                            return stackable_hooks::call_next!(dirfd, path, mode, flags);
                        }
                        return result;
                    }
                }
                log_message("faccessat: inherited dirfd routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, mode, flags);
            }

            let resolved_path = if (stat_flags & libc::AT_SYMLINK_NOFOLLOW) != 0 {
                resolve_at_path_nofollow_leaf(dirfd, c_path)
            } else {
                resolve_at_path(dirfd, c_path)
            };
            if is_agentharborfs_native_metadata_or_system_path(&resolved_path) {
                log_message("faccessat: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, mode, flags);
            }

            let stat_result = send_fstatat_request_typed(dirfd, c_path, stat_flags);
            let result = finish_access_check(
                stat_result,
                mode,
                (flags & libc::AT_EACCESS) != 0,
                "faccessat",
            );
            if result == -2 {
                log_message("faccessat: socket not configured, falling back to native syscall");
                stackable_hooks::call_next!(dirfd, path, mode, flags)
            } else {
                result
            }
        }
    }

    /// Interposed stat function
    stackable_hooks::hook! {
        unsafe fn stat(path: *const c_char, buf: *mut libc::stat) -> c_int => my_stat {
            if path.is_null() || buf.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("stat: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }
            log_message(&format!("interposing stat({})", c_path.to_string_lossy()));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_metadata_or_system_path(&absolute) {
                log_message("stat: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(path, buf);
            }

            match send_stat_request_typed(c_path) {
                Ok(stat_data) => {
                    // Convert StatData to libc::stat
                    let libc_stat = stat_data_to_libc_stat(&stat_data, None);

                    unsafe { *buf = libc_stat };
                    log_message(&format!(
                        "stat succeeded mode={:#o} size={} path={}",
                        stat_data.st_mode,
                        stat_data.st_size,
                        c_path.to_string_lossy()
                    ));
                    unsafe { clear_errno_after_interpose_success() };
                    0 // Success
                }
                Err(InterposeError::DaemonError(err)) => {
                    // Daemon returned an error - propagate to application
                    log_message(&format!("stat failed (daemon error): {}", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
                Err(InterposeError::InheritedFd(_)) => {
                    // This shouldn't happen for path-based operations
                    log_message("stat failed: unexpected InheritedFd error for path operation");
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    // Connection failed - CRITICAL: do NOT fall back, fail with EIO
                    // Per AgentHarborFS.md critical requirements, no fallback for path operations
                    log_message(&format!("stat failed (connection): {} - failing with EIO (no fallback)", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    // Shim was never connected to a daemon - graceful degradation per README
                    // Fall back to native syscall
                    log_message("stat: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(path, buf)
                }
            }
        }
    }

    /// Interposed lstat function
    stackable_hooks::hook! {
        unsafe fn lstat(path: *const c_char, buf: *mut libc::stat) -> c_int => my_lstat {
            if path.is_null() || buf.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("lstat: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }
            log_message(&format!("interposing lstat({})", c_path.to_string_lossy()));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_metadata_or_system_path(&absolute) {
                log_message("lstat: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(path, buf);
            }

            match send_lstat_request_typed(c_path) {
                Ok(stat_data) => {
                    // Convert StatData to libc::stat
                    let libc_stat = stat_data_to_libc_stat(&stat_data, None);

                    unsafe { *buf = libc_stat };
                    log_message(&format!(
                        "lstat succeeded mode={:#o} size={} path={}",
                        stat_data.st_mode,
                        stat_data.st_size,
                        c_path.to_string_lossy()
                    ));
                    unsafe { clear_errno_after_interpose_success() };
                    0 // Success
                }
                Err(InterposeError::DaemonError(err)) => {
                    // Daemon returned an error - propagate to application
                    log_message(&format!("lstat failed (daemon error): {}", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
                Err(InterposeError::InheritedFd(_)) => {
                    // This shouldn't happen for path-based operations
                    log_message("lstat failed: unexpected InheritedFd error for path operation");
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    // Connection failed - CRITICAL: do NOT fall back, fail with EIO
                    // Per AgentHarborFS.md critical requirements, no fallback for path operations
                    log_message(&format!("lstat failed (connection): {} - failing with EIO (no fallback)", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    // Shim was never connected to a daemon - graceful degradation per README
                    // Fall back to native syscall
                    log_message("lstat: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(path, buf)
                }
            }
        }
    }

    /// Interposed fstat function
    stackable_hooks::hook! {
        unsafe fn fstat(fd: c_int, buf: *mut libc::stat) -> c_int => my_fstat {
            if buf.is_null() {
                return -1;
            }

            log_message(&format!("interposing fstat({})", fd));

            match send_fstat_request_typed(fd) {
                Ok(stat_data) => {
                    // In interpose mode, writes bypass the VFS and go directly
                    // to the backstore file via the kernel. Get the real file
                    // size from the actual fd to account for untracked writes.
                    let real_size = {
                        let mut real_st: libc::stat = unsafe { std::mem::zeroed() };
                        if stackable_hooks::call_next!(fd, &mut real_st as *mut _) == 0 {
                            real_st.st_size as u64
                        } else {
                            stat_data.st_size
                        }
                    };

                    // Convert StatData to libc::stat, using VFS metadata for
                    // mode/uid/gid/times but real file size from kernel.
                    let libc_stat = stat_data_to_libc_stat(&stat_data, Some(real_size));

                    unsafe { *buf = libc_stat };
                    log_message(&format!(
                        "fstat succeeded for fd {} mode={:#o} size={} real_size={}",
                        fd, stat_data.st_mode, stat_data.st_size, real_size
                    ));
                    unsafe { clear_errno_after_interpose_success() };
                    0 // Success
                }
                Err(InterposeError::DaemonError(err)) => {
                    // Daemon returned an error - propagate to application
                    log_message(&format!("fstat failed (daemon error): {}", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
                Err(InterposeError::InheritedFd(err)) => {
                    // FD is an inherited one (stdin/stdout/stderr, or opened before shim loaded)
                    // Fallback is acceptable for inherited FDs as they existed before sandboxing
                    log_message(&format!("fstat: inherited fd ({}), falling back to original", err));
                    stackable_hooks::call_next!(fd, buf)
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    // Connection failed - fail with EIO (can't verify if FD is daemon-managed or not)
                    log_message(&format!("fstat failed (connection): {} - failing with EIO", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    // Shim was never connected to a daemon - graceful degradation per README
                    // Fall back to native syscall
                    log_message("fstat: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(fd, buf)
                }
            }
        }
    }

    /// Interposed fstatat function
    stackable_hooks::hook! {
        unsafe fn fstatat(dirfd: c_int, path: *const c_char, buf: *mut libc::stat, flags: c_int) -> c_int => my_fstatat {
            if path.is_null() || buf.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                if !fstatat_allows_empty_path(flags) {
                    log_message("fstatat: empty path argument, failing before daemon forwarding");
                    unsafe { set_errno(errno) };
                    return -1;
                }
            }
            log_message(&format!("interposing fstatat({}, {}, {:#x})", dirfd, c_path.to_string_lossy(), flags));

            if is_untracked_positive_dirfd(dirfd) && !Path::new(c_path.to_string_lossy().as_ref()).is_absolute() {
                if let Some(resolved_path) = resolve_native_dirfd_at_path(dirfd, c_path) {
                    let resolved_str = resolved_path.to_string_lossy();
                    if is_agentharborfs_daemon_workspace_path(&resolved_path) {
                        log_message(&format!(
                            "fstatat: inherited dirfd resolved to workspace path {}, routing through daemon",
                            resolved_str
                        ));
                        let c_resolved = match CString::new(resolved_str.as_bytes()) {
                            Ok(path) => path,
                            Err(_) => {
                                unsafe { set_errno(libc::EINVAL) };
                                return -1;
                            }
                        };
                        let stat_result = if (flags & libc::AT_SYMLINK_NOFOLLOW) != 0 {
                            send_lstat_request_typed(c_resolved.as_c_str())
                        } else {
                            send_stat_request_typed(c_resolved.as_c_str())
                        };
                        match stat_result {
                            Ok(stat_data) => {
                                let libc_stat = stat_data_to_libc_stat(&stat_data, None);
                                unsafe { *buf = libc_stat };
                                unsafe { clear_errno_after_interpose_success() };
                                return 0;
                            }
                            Err(InterposeError::DaemonError(err)) => {
                                unsafe { set_errno(daemon_error_to_errno(&err)) };
                                return -1;
                            }
                            Err(InterposeError::NeverConnected(_)) => {
                                log_message("fstatat: socket not configured, falling back to native syscall");
                                return stackable_hooks::call_next!(dirfd, path, buf, flags);
                            }
                            Err(_) => {
                                unsafe { set_errno(libc::EIO) };
                                return -1;
                            }
                        }
                    }
                }
                log_message("fstatat: inherited dirfd routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, buf, flags);
            }

            let resolved_path = resolve_at_path(dirfd, c_path);
            if is_agentharborfs_native_metadata_or_system_path(&resolved_path) {
                log_message("fstatat: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, buf, flags);
            }

            match send_fstatat_request_typed(dirfd, c_path, flags) {
                Ok(stat_data) => {
                    // Convert StatData to libc::stat
                    let libc_stat = stat_data_to_libc_stat(&stat_data, None);

                    unsafe { *buf = libc_stat };
                    log_message("fstatat succeeded");
                    unsafe { clear_errno_after_interpose_success() };
                    0 // Success
                }
                Err(InterposeError::DaemonError(err)) => {
                    // CRITICAL: Do NOT fall back - propagate daemon errors.
                    log_message(&format!("fstatat failed: {} - failing with errno (no fallback)", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("fstatat: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(dirfd, path, buf, flags)
                }
                Err(InterposeError::ConnectionFailed(_))
                | Err(InterposeError::InheritedFd(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
            }
        }
    }

    /// Interposed Linux statx.
    ///
    /// GNU coreutils increasingly calls `statx` directly for pathname
    /// metadata. Without this hook, tools such as `ls` bypass the daemon and
    /// report ENOENT for lower-layer paths whose AgentHarborFS view has been
    /// virtualized into the interpose backstore.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn statx(dirfd: c_int, path: *const c_char, flags: c_int, mask: libc::c_uint, buf: *mut libc::statx) -> c_int => my_statx {
            if path.is_null() || buf.is_null() {
                unsafe { set_errno(libc::EFAULT) };
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if c_path.to_bytes().is_empty() && flags & libc::AT_EMPTY_PATH == 0 {
                unsafe { set_errno(libc::ENOENT) };
                return -1;
            }

            log_message(&format!(
                "interposing statx({}, {}, {:#x}, {:#x})",
                dirfd,
                c_path.to_string_lossy(),
                flags,
                mask
            ));
            let resolved_path = resolve_at_path(dirfd, c_path);
            if is_sandbox_tmp_passthrough_path(&resolved_path) {
                log_message("statx: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, flags, mask, buf);
            }

            match send_fstatat_request_typed(dirfd, c_path, statx_flags_for_fstatat(flags)) {
                Ok(stat_data) => {
                    unsafe { *buf = stat_data_to_libc_statx(&stat_data, mask) };
                    log_message("statx succeeded");
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    log_message(&format!("statx failed: {} - failing with errno (no fallback)", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("statx: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(dirfd, path, flags, mask, buf)
                }
                Err(InterposeError::ConnectionFailed(_))
                | Err(InterposeError::InheritedFd(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
            }
        }
    }

    // ---- _FILE_OFFSET_BITS=64 stat variants ----
    //
    // Apps compiled with `-D_FILE_OFFSET_BITS=64` (most modern C code,
    // including nixpkgs `git` and friends) import `stat64`/`lstat64`/
    // `fstat64`/`fstatat64` from glibc instead of the plain symbols.
    // LD_PRELOAD only intercepts the exact symbol the caller imports,
    // so without these hooks every stat from git/etc. goes straight to
    // the kernel and reads the workspace lower_dir directly — bypassing
    // the daemon's VFS and the backstore upper layer. The downstream
    // symptom in bench-nim was git init "succeeding" but ls showing
    // `.git/config` as `-?????????` because lstat couldn't find it on
    // the workspace, and git itself bailing out with `invalid config
    // file` for the same reason on its next stat-based read.
    //
    // On x86_64 Linux `libc::stat` and `libc::stat64` are layout-
    // identical (both 144 bytes, same field order) because there's no
    // separate 32-bit stat — the kernel always emits the 64-bit form.
    // So the *64 hooks just reinterpret the buffer pointer and call
    // through to the existing send_*_request helpers.

    /// Interposed stat64 — _FILE_OFFSET_BITS=64 variant of stat.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn stat64(path: *const c_char, buf: *mut libc::stat64) -> c_int => my_stat64 {
            if path.is_null() || buf.is_null() {
                return -1;
            }
            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("stat64: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }
            log_message(&format!("interposing stat64({})", c_path.to_string_lossy()));
            let absolute = PathBuf::from(absolutize_path_for_daemon(c_path));
            if is_sandbox_tmp_passthrough_path(&absolute) {
                log_message("stat64: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path, buf);
            }
            match send_stat_request_typed(c_path) {
                Ok(stat_data) => {
                    let libc_stat = stat_data_to_libc_stat(&stat_data, None);
                    // SAFETY: libc::stat and libc::stat64 are layout-identical
                    // on x86_64 Linux (same size, same field order).
                    unsafe { *(buf as *mut libc::stat) = libc_stat };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::InheritedFd(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    stackable_hooks::call_next!(path, buf)
                }
            }
        }
    }

    /// Interposed lstat64 — _FILE_OFFSET_BITS=64 variant of lstat.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn lstat64(path: *const c_char, buf: *mut libc::stat64) -> c_int => my_lstat64 {
            if path.is_null() || buf.is_null() {
                return -1;
            }
            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("lstat64: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }
            log_message(&format!("interposing lstat64({})", c_path.to_string_lossy()));
            let absolute = PathBuf::from(absolutize_path_for_daemon(c_path));
            if is_sandbox_tmp_passthrough_path(&absolute) {
                log_message("lstat64: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path, buf);
            }
            match send_lstat_request_typed(c_path) {
                Ok(stat_data) => {
                    let libc_stat = stat_data_to_libc_stat(&stat_data, None);
                    unsafe { *(buf as *mut libc::stat) = libc_stat };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::InheritedFd(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    stackable_hooks::call_next!(path, buf)
                }
            }
        }
    }

    /// Interposed fstat64 — _FILE_OFFSET_BITS=64 variant of fstat.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn fstat64(fd: c_int, buf: *mut libc::stat64) -> c_int => my_fstat64 {
            if buf.is_null() {
                return -1;
            }
            log_message(&format!("interposing fstat64({})", fd));
            match send_fstat_request_typed(fd) {
                Ok(stat_data) => {
                    let real_size = {
                        let mut real_st: libc::stat64 = unsafe { std::mem::zeroed() };
                        if stackable_hooks::call_next!(fd, &mut real_st as *mut _) == 0 {
                            real_st.st_size as u64
                        } else {
                            stat_data.st_size
                        }
                    };
                    let libc_stat = stat_data_to_libc_stat(&stat_data, Some(real_size));
                    unsafe { *(buf as *mut libc::stat) = libc_stat };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::InheritedFd(_)) => {
                    stackable_hooks::call_next!(fd, buf)
                }
                Err(InterposeError::ConnectionFailed(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    stackable_hooks::call_next!(fd, buf)
                }
            }
        }
    }

    /// Interposed fstatat64 — _FILE_OFFSET_BITS=64 variant of fstatat.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn fstatat64(dirfd: c_int, path: *const c_char, buf: *mut libc::stat64, flags: c_int) -> c_int => my_fstatat64 {
            if path.is_null() || buf.is_null() {
                return -1;
            }
            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                if !fstatat_allows_empty_path(flags) {
                    log_message("fstatat64: empty path argument, failing before daemon forwarding");
                    unsafe { set_errno(errno) };
                    return -1;
                }
            }
            log_message(&format!("interposing fstatat64({}, {}, {:#x})", dirfd, c_path.to_string_lossy(), flags));
            let resolved_path = resolve_at_path(dirfd, c_path);
            if is_sandbox_tmp_passthrough_path(&resolved_path) {
                log_message("fstatat64: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, buf, flags);
            }
            match send_fstatat_request_typed(dirfd, c_path, flags) {
                Ok(stat_data) => {
                    let libc_stat = stat_data_to_libc_stat(&stat_data, None);
                    unsafe { *(buf as *mut libc::stat) = libc_stat };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("fstatat64: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(dirfd, path, buf, flags)
                }
                Err(InterposeError::ConnectionFailed(_))
                | Err(InterposeError::InheritedFd(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
            }
        }
    }

    /// Interposed __xstat — older glibc ABI helper.
    /// glibc <2.33 routed `stat()` through `__xstat(version, path, buf)`
    /// and the linker resolved app-level `stat` to a static inline that
    /// called `__xstat`. Newer glibc emits a direct `stat`/`stat64`
    /// import, but binaries built against the older interface still
    /// import `__xstat`. The version arg disambiguates struct layouts;
    /// _STAT_VER on x86_64 Linux is 1 for `struct stat` (same layout as
    /// stat64 on this arch).
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __xstat(version: c_int, path: *const c_char, buf: *mut libc::stat) -> c_int => my___xstat {
            let _ = version;
            if path.is_null() || buf.is_null() {
                return -1;
            }
            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("__xstat: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }
            log_message(&format!("interposing __xstat({}, {})", version, c_path.to_string_lossy()));
            let absolute = PathBuf::from(absolutize_path_for_daemon(c_path));
            if is_sandbox_tmp_passthrough_path(&absolute) {
                log_message("__xstat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(version, path, buf);
            }
            match send_stat_request_typed(c_path) {
                Ok(stat_data) => {
                    unsafe { *buf = stat_data_to_libc_stat(&stat_data, None) };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(_) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
            }
        }
    }

    /// Interposed __lxstat — older glibc ABI helper for lstat.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __lxstat(version: c_int, path: *const c_char, buf: *mut libc::stat) -> c_int => my___lxstat {
            let _ = version;
            if path.is_null() || buf.is_null() {
                return -1;
            }
            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                log_message("__lxstat: empty path argument, failing before daemon forwarding");
                unsafe { set_errno(errno) };
                return -1;
            }
            log_message(&format!("interposing __lxstat({}, {})", version, c_path.to_string_lossy()));
            let absolute = PathBuf::from(absolutize_path_for_daemon(c_path));
            if is_sandbox_tmp_passthrough_path(&absolute) {
                log_message("__lxstat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(version, path, buf);
            }
            match send_lstat_request_typed(c_path) {
                Ok(stat_data) => {
                    unsafe { *buf = stat_data_to_libc_stat(&stat_data, None) };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(_) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
            }
        }
    }

    /// Interposed __fxstat — older glibc ABI helper for fstat.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __fxstat(version: c_int, fd: c_int, buf: *mut libc::stat) -> c_int => my___fxstat {
            let _ = version;
            if buf.is_null() {
                return -1;
            }
            log_message(&format!("interposing __fxstat({}, {})", version, fd));
            match send_fstat_request_typed(fd) {
                Ok(stat_data) => {
                    unsafe { *buf = stat_data_to_libc_stat(&stat_data, None) };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::InheritedFd(_)) => {
                    stackable_hooks::call_next!(version, fd, buf)
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(_) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
            }
        }
    }

    /// Interposed __fxstatat — older glibc ABI helper for fstatat.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn __fxstatat(version: c_int, dirfd: c_int, path: *const c_char, buf: *mut libc::stat, flags: c_int) -> c_int => my___fxstatat {
            let _ = version;
            if path.is_null() || buf.is_null() {
                return -1;
            }
            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(errno) = invalid_path_argument_errno(c_path) {
                if !fstatat_allows_empty_path(flags) {
                    log_message("__fxstatat: empty path argument, failing before daemon forwarding");
                    unsafe { set_errno(errno) };
                    return -1;
                }
            }
            log_message(&format!("interposing __fxstatat({}, {}, {}, {:#x})", version, dirfd, c_path.to_string_lossy(), flags));
            let resolved_path = resolve_at_path(dirfd, c_path);
            if is_sandbox_tmp_passthrough_path(&resolved_path) {
                log_message("__fxstatat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(version, dirfd, path, buf, flags);
            }
            match send_fstatat_request_typed(dirfd, c_path, flags) {
                Ok(stat_data) => {
                    unsafe { *buf = stat_data_to_libc_stat(&stat_data, None) };
                    unsafe { clear_errno_after_interpose_success() };
                    0
                }
                Err(InterposeError::DaemonError(err)) => {
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("__fxstatat: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(version, dirfd, path, buf, flags)
                }
                Err(InterposeError::ConnectionFailed(_))
                | Err(InterposeError::InheritedFd(_)) => {
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
            }
        }
    }

    /// Interposed statfs function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    stackable_hooks::hook! {
        unsafe fn statfs(path: *const c_char, buf: *mut libc::statfs) -> c_int => my_statfs {
            if path.is_null() || buf.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing statfs({})", c_path.to_string_lossy()));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_metadata_or_system_path(&absolute) {
                log_message("statfs: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(path, buf);
            }

            match send_statfs_request(c_path) {
                Ok(statfs_data) => {
                    // Convert StatfsData to libc::statfs
                    let libc_statfs = statfs_data_to_libc_statfs(&statfs_data);

                    unsafe { *buf = libc_statfs };
                    log_message("statfs succeeded");
                    0 // Success
                }
                Err(err) => {
                    // CRITICAL: Do NOT fall back - propagate error
                    log_message(&format!("statfs failed: {} - failing with errno (no fallback)", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    /// Interposed fstatfs function
    ///
    /// FD-based operation: for inherited FDs, fallback is acceptable.
    stackable_hooks::hook! {
        unsafe fn fstatfs(fd: c_int, buf: *mut libc::statfs) -> c_int => my_fstatfs {
            if buf.is_null() {
                return -1;
            }

            log_message(&format!("interposing fstatfs({})", fd));

            match send_fstatfs_request_typed(fd) {
                Ok(statfs_data) => {
                    // Convert StatfsData to libc::statfs
                    let libc_statfs = statfs_data_to_libc_statfs(&statfs_data);

                    unsafe { *buf = libc_statfs };
                    log_message(&format!("fstatfs succeeded for fd {}", fd));
                    0 // Success
                }
                Err(InterposeError::InheritedFd(err)) => {
                    // FD is an inherited one - fallback is acceptable
                    log_message(&format!("fstatfs: inherited fd ({}), falling back to original", err));
                    stackable_hooks::call_next!(fd, buf)
                }
                Err(InterposeError::DaemonError(err)) => {
                    log_message(&format!("fstatfs failed (daemon): {} - propagating error", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    log_message(&format!("fstatfs failed (connection): {} - failing with EIO", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("fstatfs: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(fd, buf)
                }
            }
        }
    }

    /// Interposed truncate function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    stackable_hooks::hook! {
        unsafe fn truncate(path: *const c_char, length: off_t) -> c_int => my_truncate {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing truncate({}, {})", c_path.to_string_lossy(), length));

            match send_truncate_request(c_path, length) {
                Ok(()) => {
                    log_message("truncate succeeded");
                    0 // Success
                }
                Err(err) => {
                    // CRITICAL: Do NOT fall back - propagate error
                    log_message(&format!("truncate failed: {} - failing with errno (no fallback)", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    /// Interposed ftruncate function
    ///
    /// FD-based operation: for inherited FDs, fallback is acceptable.
    stackable_hooks::hook! {
        unsafe fn ftruncate(fd: c_int, length: off_t) -> c_int => my_ftruncate {
            log_message(&format!("interposing ftruncate({}, {})", fd, length));

            // FD-less remote mode (SSH-Remote-Sessions M2, Gap B): a remote
            // placeholder fd has no real OS file behind it; the FD-passing
            // token map below would miss it and the fallback would truncate the
            // empty placeholder memfd.  Forward truncate-by-handle to the
            // daemon's FsCore instead.
            if let Some(h) = remote_handle_for(fd) {
                let len = if length < 0 { 0 } else { length as u64 };
                return match send_fs_request(FsRequest::truncate(h.handle, len)) {
                    Ok(FsResponse::Ok(_)) => 0,
                    Ok(FsResponse::Error(e)) => {
                        unsafe { set_errno(fs_error_response_to_errno(&e)) };
                        -1
                    }
                    Ok(_) => {
                        unsafe { set_errno(libc::EIO) };
                        -1
                    }
                    Err(err) => {
                        log_message(&format!("remote ftruncate transport failure: {}", err));
                        unsafe { set_errno(libc::EIO) };
                        -1
                    }
                };
            }

            match send_ftruncate_request_typed(fd, length) {
                Ok(()) => {
                    log_message(&format!("ftruncate succeeded for fd {}", fd));
                    0
                }
                Err(InterposeError::InheritedFd(err)) => {
                    log_message(&format!("ftruncate: inherited fd ({}), falling back to original", err));
                    stackable_hooks::call_next!(fd, length)
                }
                Err(InterposeError::DaemonError(err)) => {
                    log_message(&format!("ftruncate failed (daemon): {} - propagating error", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    log_message(&format!("ftruncate failed (connection): {} - failing with EIO", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("ftruncate: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(fd, length)
                }
            }
        }
    }

    /// Interposed utimes function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    stackable_hooks::hook! {
        unsafe fn utimes(path: *const c_char, times: *const timespec) -> c_int => my_utimes {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let times_opt = if times.is_null() {
                // Use current time if times is NULL
                None
            } else {
                Some(unsafe { &std::ptr::read(times as *const [timespec; 2]) })
            };
            log_message(&format!("interposing utimes({}, times={:?})", c_path.to_string_lossy(), times_opt.as_ref().map(|t| (t[0].tv_sec, t[1].tv_sec))));

            match send_utimes_request(c_path, times_opt) {
                Ok(()) => {
                    log_message("utimes succeeded");
                    0 // Success
                }
                Err(err) => {
                    // CRITICAL: Do NOT fall back - propagate error
                    log_message(&format!("utimes failed: {} - failing with errno (no fallback)", err));
                    let errno = daemon_error_to_errno(&err);
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    /// Interposed futimes function
    ///
    /// FD-based operation: for inherited FDs, fallback is acceptable.
    stackable_hooks::hook! {
        unsafe fn futimes(fd: c_int, times: *const timespec) -> c_int => my_futimes {
            log_message(&format!("interposing futimes({})", fd));

            let times_opt = if times.is_null() {
                None
            } else {
                Some(unsafe { &std::ptr::read(times as *const [timespec; 2]) })
            };

            match send_futimes_request_typed(fd, times_opt) {
                Ok(()) => {
                    log_message(&format!("futimes succeeded for fd {}", fd));
                    0
                }
                Err(InterposeError::InheritedFd(err)) => {
                    log_message(&format!("futimes: inherited fd ({}), falling back to original", err));
                    stackable_hooks::call_next!(fd, times)
                }
                Err(InterposeError::DaemonError(err)) => {
                    log_message(&format!("futimes failed (daemon): {} - propagating error", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    log_message(&format!("futimes failed (connection): {} - failing with EIO", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("futimes: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(fd, times)
                }
            }
        }
    }

    /// Interposed utimensat function
    stackable_hooks::hook! {
        unsafe fn utimensat(dirfd: c_int, path: *const c_char, times: *const timespec, flags: c_int) -> c_int => my_utimensat {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let times_opt = if times.is_null() {
                // Use current time if times is NULL
                None
            } else {
                Some(unsafe { &std::ptr::read(times as *const [timespec; 2]) })
            };
            log_message(&format!("interposing utimensat({}, {}, times={:?}, flags={:#x})", dirfd, c_path.to_string_lossy(), times_opt.as_ref().map(|t| (t[0].tv_sec, t[1].tv_sec)), flags));

            match send_utimensat_request(dirfd, c_path, times_opt, flags) {
                Ok(()) => {
                    log_message("utimensat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("utimensat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(dirfd, path, times, flags)
                    } else {
                        // utimensat is path-based - NEVER fall back to real syscall
                        log_message(&format!("utimensat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed futimens function
    ///
    /// FD-based operation: for inherited FDs, fallback is acceptable.
    stackable_hooks::hook! {
        unsafe fn futimens(fd: c_int, times: *const timespec) -> c_int => my_futimens {
            log_message(&format!("interposing futimens({})", fd));

            let times_opt = if times.is_null() {
                None
            } else {
                Some(unsafe { &std::ptr::read(times as *const [timespec; 2]) })
            };

            match send_futimens_request_typed(fd, times_opt) {
                Ok(()) => {
                    log_message(&format!("futimens succeeded for fd {}", fd));
                    0
                }
                Err(InterposeError::InheritedFd(err)) => {
                    log_message(&format!("futimens: inherited fd ({}), falling back to original", err));
                    stackable_hooks::call_next!(fd, times)
                }
                Err(InterposeError::DaemonError(err)) => {
                    log_message(&format!("futimens failed (daemon): {} - propagating error", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    log_message(&format!("futimens failed (connection): {} - failing with EIO", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("futimens: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(fd, times)
                }
            }
        }
    }

    /// Interposed chown function
    stackable_hooks::hook! {
        unsafe fn chown(path: *const c_char, uid: uid_t, gid: gid_t) -> c_int => my_chown {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing chown({}, {}, {})", c_path.to_string_lossy(), uid, gid));

            match send_chown_request(c_path, uid, gid) {
                Ok(()) => {
                    log_message("chown succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("chown: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path, uid, gid)
                    } else {
                        // chown is path-based - NEVER fall back to real syscall
                        log_message(&format!("chown failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed lchown function
    stackable_hooks::hook! {
        unsafe fn lchown(path: *const c_char, uid: uid_t, gid: gid_t) -> c_int => my_lchown {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing lchown({}, {}, {})", c_path.to_string_lossy(), uid, gid));

            match send_lchown_request(c_path, uid, gid) {
                Ok(()) => {
                    log_message("lchown succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("lchown: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path, uid, gid)
                    } else {
                        // lchown is path-based - NEVER fall back to real syscall
                        log_message(&format!("lchown failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed fchown function
    stackable_hooks::hook! {
        unsafe fn fchown(fd: c_int, uid: uid_t, gid: gid_t) -> c_int => my_fchown {
            log_message(&format!("interposing fchown({}, {}, {})", fd, uid, gid));

            match send_fchown_request(fd, uid, gid) {
                Ok(()) => {
                    log_message(&format!("fchown succeeded for fd {}", fd));
                    0 // Success
                }
                Err(InterposeError::InheritedFd(err)) => {
                    log_message(&format!("fchown: inherited fd ({}), falling back to original", err));
                    stackable_hooks::call_next!(fd, uid, gid)
                }
                Err(InterposeError::DaemonError(err)) => {
                    log_message(&format!("fchown failed (daemon): {} - propagating error", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    log_message(&format!("fchown failed (connection): {} - failing with EIO", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    log_message("fchown: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(fd, uid, gid)
                }
            }
        }
    }

    /// Interposed fchownat function
    stackable_hooks::hook! {
        unsafe fn fchownat(dirfd: c_int, path: *const c_char, uid: uid_t, gid: gid_t, flags: c_int) -> c_int => my_fchownat {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing fchownat({}, {}, {}, {}, {:#x})", dirfd, c_path.to_string_lossy(), uid, gid, flags));

            match send_fchownat_request(dirfd, c_path, uid, gid, flags) {
                Ok(()) => {
                    log_message("fchownat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("fchownat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(dirfd, path, uid, gid, flags)
                    } else {
                        // fchownat is path-based (uses dirfd+path) - NEVER fall back to real syscall
                        log_message(&format!("fchownat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed chmod function
    stackable_hooks::hook! {
        unsafe fn chmod(path: *const c_char, mode: mode_t) -> c_int => my_chmod {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing chmod({}, {:#o})", c_path.to_string_lossy(), mode));

            match send_chmod_request(c_path, mode) {
                Ok(()) => {
                    log_message("chmod succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("chmod: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path, mode)
                    } else {
                        // chmod is path-based - NEVER fall back to real syscall
                        log_message(&format!("chmod failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed fchmod function
    stackable_hooks::hook! {
        unsafe fn fchmod(fd: c_int, mode: mode_t) -> c_int => my_fchmod {
            log_message(&format!("interposing fchmod({}, {:#o})", fd, mode));

            match send_fchmod_request_typed(fd, mode) {
                Ok(()) => {
                    log_message(&format!("fchmod succeeded for fd {}", fd));
                    0 // Success
                }
                Err(InterposeError::InheritedFd(err)) => {
                    // FD is an inherited one (stdin/stdout/stderr, or opened before shim loaded)
                    // Fallback is acceptable for inherited FDs as they existed before sandboxing
                    log_message(&format!("fchmod: inherited fd ({}), falling back to original", err));
                    stackable_hooks::call_next!(fd, mode)
                }
                Err(InterposeError::DaemonError(err)) => {
                    // Daemon returned an error - propagate it
                    log_message(&format!("fchmod failed (daemon): {} - propagating error", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
                Err(InterposeError::ConnectionFailed(err)) => {
                    // Connection failed - fail with EIO (can't verify if FD is daemon-managed or not)
                    log_message(&format!("fchmod failed (connection): {} - failing with EIO", err));
                    unsafe { set_errno(libc::EIO) };
                    -1
                }
                Err(InterposeError::NeverConnected(_)) => {
                    // Shim was never connected to a daemon - graceful degradation per README
                    // Fall back to native syscall
                    log_message("fchmod: socket not configured, falling back to native syscall");
                    stackable_hooks::call_next!(fd, mode)
                }
            }
        }
    }

    /// Interposed fchmodat function
    stackable_hooks::hook! {
        unsafe fn fchmodat(dirfd: c_int, path: *const c_char, mode: mode_t, flags: c_int) -> c_int => my_fchmodat {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing fchmodat({}, {}, {:#o}, {:#x})", dirfd, c_path.to_string_lossy(), mode, flags));

            match send_fchmodat_request(dirfd, c_path, mode, flags) {
                Ok(()) => {
                    log_message("fchmodat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("fchmodat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(dirfd, path, mode, flags)
                    } else {
                        // fchmodat is path-based (uses dirfd+path) - NEVER fall back to real syscall
                        log_message(&format!("fchmodat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    fn send_rename_request(old_path: &CStr, new_path: &CStr) -> Result<(), String> {
        let old_path_str = absolutize_path_for_daemon(old_path);
        let new_path_str = absolutize_path_for_daemon(new_path);
        let request = Request::rename(old_path_str, new_path_str);

        send_request(request, |response| match response {
            Response::Rename(_) => {
                log_message("received rename response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send renameat request
    fn send_renameat_request(
        old_dirfd: c_int,
        old_path: &CStr,
        new_dirfd: c_int,
        new_path: &CStr,
    ) -> Result<(), String> {
        let old_resolved_path = resolve_at_path(old_dirfd, old_path);
        let new_resolved_path = resolve_at_path(new_dirfd, new_path);
        let old_path_str = old_resolved_path.to_string_lossy().into_owned();
        let new_path_str = new_resolved_path.to_string_lossy().into_owned();
        let request = Request::renameat(old_path_str, new_path_str);

        send_request(request, |response| match response {
            Response::Renameat(_) => {
                log_message("received renameat response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send renameatx_np request (macOS-specific)
    fn send_renameatx_np_request(
        old_dirfd: c_int,
        old_path: &CStr,
        new_dirfd: c_int,
        new_path: &CStr,
        flags: c_int,
    ) -> Result<(), String> {
        let old_path_str = absolutize_path_for_daemon(old_path);
        let new_path_str = absolutize_path_for_daemon(new_path);
        let request = Request::renameatx_np(
            old_dirfd as u32,
            old_path_str,
            new_dirfd as u32,
            new_path_str,
            flags as u32,
        );

        send_request(request, |response| match response {
            Response::RenameatxNp(_) => {
                log_message("received renameatx_np response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send link request
    fn send_link_request(old_path: &CStr, new_path: &CStr) -> Result<(), String> {
        let old_path_str = absolutize_path_for_daemon(old_path);
        let new_path_str = absolutize_path_for_daemon(new_path);
        let request = Request::link(old_path_str, new_path_str);

        send_request(request, |response| match response {
            Response::Link(_) => {
                log_message("received link response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send linkat request
    fn send_linkat_request(
        old_dirfd: c_int,
        old_path: &CStr,
        new_dirfd: c_int,
        new_path: &CStr,
        flags: c_int,
    ) -> Result<(), String> {
        let old_resolved_path = resolve_at_path(old_dirfd, old_path);
        let new_resolved_path = resolve_at_path(new_dirfd, new_path);
        let old_path_str = old_resolved_path.to_string_lossy().into_owned();
        let new_path_str = new_resolved_path.to_string_lossy().into_owned();
        let request = Request::linkat(old_path_str, new_path_str, flags as u32);

        send_request(request, |response| match response {
            Response::Linkat(_) => {
                log_message("received linkat response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send symlink request
    fn send_symlink_request(target: &CStr, linkpath: &CStr) -> Result<(), String> {
        let target_str = target.to_string_lossy().into_owned();
        let linkpath_str = absolutize_path_for_daemon(linkpath);
        let request = Request::symlink(target_str, linkpath_str);

        send_request(request, |response| match response {
            Response::Symlink(_) => {
                log_message("received symlink response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send symlinkat request
    fn send_symlinkat_request(
        target: &CStr,
        new_dirfd: c_int,
        linkpath: &CStr,
    ) -> Result<(), String> {
        let target_str = target.to_string_lossy().into_owned();
        let resolved_linkpath = resolve_at_path(new_dirfd, linkpath);
        let linkpath_str = resolved_linkpath.to_string_lossy().into_owned();
        let request = Request::symlinkat(target_str, linkpath_str);

        send_request(request, |response| match response {
            Response::Symlinkat(_) => {
                log_message("received symlinkat response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send unlink request
    fn send_unlink_request(path: &CStr) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::unlink(path_str);

        send_request(request, |response| match response {
            Response::Unlink(_) => {
                log_message("received unlink response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send unlinkat request
    fn send_unlinkat_request(dirfd: c_int, path: &CStr, flags: c_int) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let request = Request::unlinkat(path_str, flags as u32);

        send_request(request, |response| match response {
            Response::Unlinkat(_) => {
                log_message("received unlinkat response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send remove request (alias for unlink)
    fn send_remove_request(path: &CStr) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::remove(path_str);

        send_request(request, |response| match response {
            Response::Remove(_) => {
                log_message("received remove response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send rmdir request
    fn send_rmdir_request(path: &CStr) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let request = Request::rmdir(path_str);

        send_request(request, |response| match response {
            Response::Rmdir(_) => {
                log_message("received rmdir response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    // ---------------------------------------------------------------------
    // Process umask, read without ever changing it.
    //
    // `umask(2)` is the only portable way to read the umask and it always
    // *sets* one too; the classic "umask(0); umask(old)" read leaves the
    // process umask at 0 for a moment, and any file or directory another
    // thread creates in that window gets world-writable permissions. The
    // shim runs inside arbitrary multi-threaded agent processes, so it must
    // never do that while other threads can exist. Instead:
    //
    // * Linux: the kernel exposes the umask read-only as the `Umask:` line of
    //   `/proc/self/status` (Linux >= 4.7). It is authoritative and read with
    //   raw syscalls, so it reaches neither the shim's own hooks nor libc
    //   state.
    // * macOS (and Linux without that line): there is no read-only API, so
    //   the shim tracks the umask itself. The interposed `umask()` records
    //   every value the process sets, and the starting value is captured once
    //   by `prime_umask_cache`: with the classic swap only while the process
    //   is provably single-threaded (the constructor, checked through the
    //   kernel's thread count on macOS), and otherwise in a forked child,
    //   which inherits the umask and can change its own copy without
    //   affecting this process.
    //
    // Hooks only track `umask()` calls that go through the dynamic symbol;
    // a raw `SYS_umask` syscall is invisible on macOS. That would make the
    // shim compute a different create mode than the caller asked for, never
    // widen it for another thread, which is the race this replaces.
    // ---------------------------------------------------------------------

    /// Tracked umask; `UMASK_UNKNOWN` until primed or first set.
    static TRACKED_UMASK: std::sync::atomic::AtomicU32 =
        std::sync::atomic::AtomicU32::new(UMASK_UNKNOWN);
    /// Incremented by every tracked `umask()` call, so a probe that raced
    /// one is discarded in favour of the value the call recorded.
    static UMASK_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    const UMASK_UNKNOWN: u32 = u32::MAX;

    /// Serialises "set the umask, record it" so the record always matches
    /// the kernel's value. A raw pthread mutex (not `std::sync::Mutex`) so the
    /// fork handlers below can hold it across `fork()`; otherwise a fork
    /// taken while another thread is inside `umask()` would leave the
    /// child's copy locked forever.
    struct UmaskLock(std::cell::UnsafeCell<libc::pthread_mutex_t>);
    // SAFETY: the mutex is only used through the pthread API, which is
    // thread-safe by contract.
    unsafe impl Sync for UmaskLock {}
    static UMASK_LOCK: UmaskLock =
        UmaskLock(std::cell::UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER));
    static UMASK_FORK_HANDLERS: std::sync::Once = std::sync::Once::new();

    extern "C" fn umask_lock_acquire() {
        // SAFETY: a statically initialised mutex that is never destroyed.
        unsafe { libc::pthread_mutex_lock(UMASK_LOCK.0.get()) };
    }

    extern "C" fn umask_lock_release() {
        // SAFETY: as above; every release pairs with an acquire on this
        // thread (in the child, with the parent's `prepare` acquire).
        unsafe { libc::pthread_mutex_unlock(UMASK_LOCK.0.get()) };
    }

    fn with_umask_lock<R>(f: impl FnOnce() -> R) -> R {
        UMASK_FORK_HANDLERS.call_once(|| {
            // SAFETY: registers plain `extern "C"` functions; failure only
            // means the fork-time protection is missing (ENOMEM).
            unsafe {
                libc::pthread_atfork(
                    Some(umask_lock_acquire),
                    Some(umask_lock_release),
                    Some(umask_lock_release),
                )
            };
        });
        // Block signals while the lock is held: `umask` is async-signal-safe,
        // so a handler may call it (or `fork`, whose prepare handler takes
        // this lock) and would otherwise deadlock on a lock its own thread
        // holds.
        struct Release(libc::sigset_t);
        impl Drop for Release {
            fn drop(&mut self) {
                umask_lock_release();
                // SAFETY: restores the mask saved before the lock was taken.
                unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
            }
        }
        // SAFETY: plain signal-mask manipulation on local sigsets.
        let saved = unsafe {
            let mut all: libc::sigset_t = std::mem::zeroed();
            let mut saved: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            libc::pthread_sigmask(libc::SIG_BLOCK, &all, &mut saved);
            saved
        };
        umask_lock_acquire();
        let _release = Release(saved);
        f()
    }

    stackable_hooks::hook! {
        unsafe fn umask(mask: mode_t) -> mode_t => my_umask {
            with_umask_lock(|| {
                let previous = stackable_hooks::call_next!(mask);
                TRACKED_UMASK.store(mask as u32 & 0o777, std::sync::atomic::Ordering::SeqCst);
                UMASK_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                previous
            })
        }
    }

    /// Parse the `Umask:` line of a `/proc/<pid>/status` document.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn parse_status_umask(status: &[u8]) -> Option<u32> {
        status.split(|byte| *byte == b'\n').find_map(|line| {
            let value = line.strip_prefix(b"Umask:")?;
            let value = std::str::from_utf8(value).ok()?.trim();
            u32::from_str_radix(value, 8).ok().filter(|mask| *mask <= 0o777)
        })
    }

    /// The kernel's own record of the umask, or `None` when `/proc` is not
    /// mounted or predates the `Umask:` line (Linux < 4.7).
    #[cfg(target_os = "linux")]
    fn read_proc_status_umask() -> Option<u32> {
        // SAFETY: raw syscalls on a fd this function owns, into a local
        // buffer whose length is passed alongside it.
        unsafe {
            let fd = libc::syscall(
                libc::SYS_openat,
                libc::AT_FDCWD,
                c"/proc/self/status".as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC,
            ) as c_int;
            if fd < 0 {
                return None;
            }
            let mut buf = [0u8; 8192];
            let mut len = 0usize;
            while len < buf.len() {
                let n = libc::syscall(libc::SYS_read, fd, buf[len..].as_mut_ptr(), buf.len() - len);
                if n <= 0 {
                    break;
                }
                len += n as usize;
            }
            libc::syscall(libc::SYS_close, fd);
            parse_status_umask(&buf[..len])
        }
    }

    /// Whether this process currently has exactly one thread, as the kernel
    /// counts them. `false` when it cannot tell.
    fn process_is_single_threaded() -> bool {
        #[cfg(target_os = "macos")]
        {
            let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::proc_taskinfo>() as c_int;
            // SAFETY: `info` is a writable `proc_taskinfo` of `size` bytes.
            let written = unsafe {
                libc::proc_pidinfo(
                    libc::getpid(),
                    libc::PROC_PIDTASKINFO,
                    0,
                    (&mut info as *mut libc::proc_taskinfo).cast(),
                    size,
                )
            };
            written == size && info.pti_threadnum == 1
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Read the umask by swapping it. Only sound while no other thread
    /// exists, which the caller must have established.
    fn read_umask_by_swap_single_threaded() -> u32 {
        let previous = stackable_hooks::call_real!(umask, 0);
        stackable_hooks::call_real!(umask, previous);
        previous as u32 & 0o777
    }

    /// Read the umask in a forked child: the child inherits it, swaps its
    /// own copy and reports it over a pipe; this process's umask is never
    /// touched. The child runs only async-signal-safe system calls.
    fn probe_umask_in_child() -> Option<u32> {
        #[cfg(target_os = "linux")]
        // SAFETY: raw syscalls only. The child (a plain `SIGCHLD` clone,
        // i.e. fork without running atfork handlers) makes three syscalls
        // and exits; nothing in it touches libc or Rust runtime state.
        unsafe {
            let mut fds = [0 as c_int; 2];
            if libc::syscall(libc::SYS_pipe2, fds.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
                return None;
            }
            let [read_fd, write_fd] = fds;
            let pid = libc::syscall(libc::SYS_clone, libc::SIGCHLD as libc::c_long, 0, 0, 0, 0);
            if pid == 0 {
                let mask = libc::syscall(libc::SYS_umask, 0) as u16;
                let bytes = mask.to_ne_bytes();
                libc::syscall(libc::SYS_write, write_fd, bytes.as_ptr(), bytes.len());
                libc::syscall(libc::SYS_exit_group, 0);
                unreachable!("exit_group returned");
            }
            libc::syscall(libc::SYS_close, write_fd);
            let mut bytes = [0u8; 2];
            let mut len = 0usize;
            if pid > 0 {
                while len < bytes.len() {
                    let n = libc::syscall(
                        libc::SYS_read,
                        read_fd,
                        bytes[len..].as_mut_ptr(),
                        bytes.len() - len,
                    );
                    if n > 0 {
                        len += n as usize;
                    } else if n < 0 && *libc::__errno_location() == libc::EINTR {
                        continue;
                    } else {
                        break;
                    }
                }
                while libc::syscall(libc::SYS_wait4, pid, std::ptr::null_mut::<c_int>(), 0, 0) < 0
                    && *libc::__errno_location() == libc::EINTR
                {}
            }
            libc::syscall(libc::SYS_close, read_fd);
            (pid > 0 && len == bytes.len()).then(|| u16::from_ne_bytes(bytes) as u32 & 0o777)
        }

        #[cfg(target_os = "macos")]
        // SAFETY: libc calls from inside the shim image are not interposed
        // (dyld never applies an image's `__interpose` tuples to itself).
        // The child runs only `umask`, `write` and `_exit`, all
        // async-signal-safe, as required after `fork` in a threaded process.
        unsafe {
            let mut fds = [0 as c_int; 2];
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                return None;
            }
            let [read_fd, write_fd] = fds;
            let pid = libc::fork();
            if pid == 0 {
                libc::close(read_fd);
                let mask = libc::umask(0) as u16;
                let bytes = mask.to_ne_bytes();
                libc::write(write_fd, bytes.as_ptr().cast(), bytes.len());
                libc::_exit(0);
            }
            libc::close(write_fd);
            let mut bytes = [0u8; 2];
            let mut len = 0usize;
            if pid > 0 {
                while len < bytes.len() {
                    let n =
                        libc::read(read_fd, bytes[len..].as_mut_ptr().cast(), bytes.len() - len);
                    if n > 0 {
                        len += n as usize;
                    } else if n < 0 && *libc::__error() == libc::EINTR {
                        continue;
                    } else {
                        break;
                    }
                }
                while libc::waitpid(pid, std::ptr::null_mut(), 0) < 0
                    && *libc::__error() == libc::EINTR
                {}
            }
            libc::close(read_fd);
            (pid > 0 && len == bytes.len()).then(|| u16::from_ne_bytes(bytes) as u32 & 0o777)
        }
    }

    /// Capture the starting umask into the tracked value if nothing has set
    /// it yet. Called from the library constructor, where the process is
    /// normally still single-threaded and the cheap swap is sound, and
    /// lazily by `get_umask` otherwise.
    pub(super) fn prime_umask_cache() -> Option<u32> {
        use std::sync::atomic::Ordering::SeqCst;
        let known = TRACKED_UMASK.load(SeqCst);
        if known != UMASK_UNKNOWN {
            return Some(known);
        }
        if process_is_single_threaded() {
            return Some(with_umask_lock(|| {
                // Re-checked under the lock: a thread cannot appear without
                // this one creating it, so the count cannot have grown.
                let known = TRACKED_UMASK.load(SeqCst);
                if known != UMASK_UNKNOWN {
                    return known;
                }
                let mask = read_umask_by_swap_single_threaded();
                TRACKED_UMASK.store(mask, SeqCst);
                mask
            }));
        }
        // The probe forks, so it must not hold the lock (the fork handlers
        // take it). A tracked `umask()` call that completes meanwhile bumps
        // the generation and has already recorded the authoritative value.
        let generation = UMASK_GENERATION.load(SeqCst);
        let probed = probe_umask_in_child()?;
        Some(with_umask_lock(|| {
            if UMASK_GENERATION.load(SeqCst) == generation {
                TRACKED_UMASK.store(probed, SeqCst);
                probed
            } else {
                TRACKED_UMASK.load(SeqCst)
            }
        }))
    }

    /// `prime_umask_cache` for the library constructor; a no-op where the
    /// kernel reports the umask itself. Only the single-threaded swap runs
    /// here: when the library is loaded into an already multi-threaded
    /// process (e.g. via `dlopen`, with the loader lock held), forking from
    /// the constructor is avoided and the probe is left to the first
    /// `get_umask` call instead.
    pub(super) fn prime_umask_cache_at_load() {
        #[cfg(target_os = "linux")]
        if read_proc_status_umask().is_some() {
            return;
        }
        if process_is_single_threaded() {
            let _ = prime_umask_cache();
        }
    }

    /// Read the current process umask without ever changing it (see the
    /// section comment above). Falls back to the conservative `0o077` only
    /// if every method fails, which narrows rather than widens new objects.
    fn get_umask() -> mode_t {
        #[cfg(target_os = "linux")]
        if let Some(mask) = read_proc_status_umask() {
            return mask as mode_t;
        }
        prime_umask_cache().unwrap_or(0o077) as mode_t
    }

    /// Send mkdir request
    fn send_mkdir_request(path: &CStr, mode: mode_t) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let effective_mode = mode & !get_umask();
        let request = Request::mkdir(path_str, effective_mode as u32);

        send_request(request, |response| match response {
            Response::Mkdir(_) => {
                log_message("received mkdir response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send mkdirat request
    fn send_mkdirat_request(dirfd: c_int, path: &CStr, mode: mode_t) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let effective_mode = mode & !get_umask();
        let request = Request::mkdirat(path_str, effective_mode as u32);

        send_request(request, |response| match response {
            Response::Mkdirat(_) => {
                log_message("received mkdirat response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send mkfifo request
    fn send_mkfifo_request(path: &CStr, mode: mode_t) -> Result<(), String> {
        let path_str = absolutize_path_for_daemon(path);
        let effective_mode = mode & !get_umask();
        let request = Request::mkfifo(path_str, effective_mode as u32);

        send_request(request, |response| match response {
            Response::Mkfifo(_) => {
                log_message("received mkfifo response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Send mkfifoat request
    fn send_mkfifoat_request(dirfd: c_int, path: &CStr, mode: mode_t) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let effective_mode = mode & !get_umask();
        let request = Request::mkfifoat(path_str, effective_mode as u32);

        send_request(request, |response| match response {
            Response::Mkfifoat(_) => {
                log_message("received mkfifoat response");
                Some(Ok(()))
            }
            Response::Error(err) => {
                let error_msg = String::from_utf8_lossy(&err.error).to_string();
                log_message(&format!("daemon error: {}", error_msg));
                Some(Err(error_msg))
            }
            _ => None,
        })?
    }

    /// Interposed rename function
    stackable_hooks::hook! {
        unsafe fn rename(old_path: *const c_char, new_path: *const c_char) -> c_int => my_rename {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!("interposing rename({}, {})", c_old_path.to_string_lossy(), c_new_path.to_string_lossy()));
            if raw_path_leaf_is_dot_component(c_old_path)
                || raw_path_leaf_is_dot_component(c_new_path)
            {
                log_message("rename: raw dot leaf component rejected before daemon forwarding");
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }
            let absolute_old = PathBuf::from(absolutize_path_for_daemon(c_old_path));
            let absolute_new = PathBuf::from(absolutize_path_for_daemon(c_new_path));
            if should_passthrough_native_rename_paths(&absolute_old, &absolute_new) {
                log_message("rename: sandbox temp paths routed to native syscall");
                return stackable_hooks::call_next!(old_path, new_path);
            }

            match send_rename_request(c_old_path, c_new_path) {
                Ok(()) => {
                    // Also rename on real filesystem to keep it in sync.
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(old_path, new_path);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("rename succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("rename: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(old_path, new_path)
                    } else {
                        // rename is path-based - NEVER fall back to real syscall
                        log_message(&format!("rename failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed renameat function
    stackable_hooks::hook! {
        unsafe fn renameat(old_dirfd: c_int, old_path: *const c_char, new_dirfd: c_int, new_path: *const c_char) -> c_int => my_renameat {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!("interposing renameat({}, {}, {}, {})", old_dirfd, c_old_path.to_string_lossy(), new_dirfd, c_new_path.to_string_lossy()));
            if raw_path_leaf_is_dot_component(c_old_path)
                || raw_path_leaf_is_dot_component(c_new_path)
            {
                log_message("renameat: raw dot leaf component rejected before daemon forwarding");
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }
            let resolved_old = resolve_at_path(old_dirfd, c_old_path);
            let resolved_new = resolve_at_path(new_dirfd, c_new_path);
            if should_passthrough_native_rename_paths(&resolved_old, &resolved_new) {
                log_message("renameat: sandbox temp paths routed to native syscall");
                return stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path);
            }

            match send_renameat_request(old_dirfd, c_old_path, new_dirfd, c_new_path) {
                Ok(()) => {
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("renameat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("renameat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path)
                    } else {
                        // renameat is path-based - NEVER fall back to real syscall
                        log_message(&format!("renameat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed renameat2 (Linux; glibc 2.28+,
    /// <https://man7.org/linux/man-pages/man2/rename.2.html>). GNU coreutils
    /// `mv` renames through it (gnulib `renameatu`, with
    /// `RENAME_NOREPLACE`), so an unhooked `renameat2` renames in the
    /// baseline (`AgentHarborFS.md` § Interpose Mode: Critical Requirements,
    /// item 3).
    ///
    /// With no flags it is `renameat`. The daemon protocol carries no rename
    /// flags (`RENAME_NOREPLACE`, `RENAME_EXCHANGE`, `RENAME_WHITEOUT`), so a
    /// flagged rename of a mediated path is refused with `EINVAL`, the errno
    /// the kernel gives on a file system that does not support the flag;
    /// gnulib's `renameatu` then emulates `RENAME_NOREPLACE` with `fstatat`
    /// and `renameat`, both hooked. It never reaches the real syscall.
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn renameat2(old_dirfd: c_int, old_path: *const c_char, new_dirfd: c_int, new_path: *const c_char, flags: libc::c_uint) -> c_int => my_renameat2 {
            if old_path.is_null() || new_path.is_null() {
                unsafe { set_errno(libc::EFAULT) };
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!("interposing renameat2({}, {}, {}, {}, {:#x})", old_dirfd, c_old_path.to_string_lossy(), new_dirfd, c_new_path.to_string_lossy(), flags));
            if raw_path_leaf_is_dot_component(c_old_path)
                || raw_path_leaf_is_dot_component(c_new_path)
            {
                log_message("renameat2: raw dot leaf component rejected before daemon forwarding");
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }
            let resolved_old = resolve_at_path(old_dirfd, c_old_path);
            let resolved_new = resolve_at_path(new_dirfd, c_new_path);
            if should_passthrough_native_rename_paths(&resolved_old, &resolved_new)
                || !is_socket_configured()
            {
                log_message("renameat2: native path or no daemon; routed to native syscall");
                return stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags);
            }
            if flags != 0 {
                log_message("renameat2: rename flags cannot be forwarded to the daemon; refused with EINVAL");
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }

            match send_renameat_request(old_dirfd, c_old_path, new_dirfd, c_new_path) {
                Ok(()) => {
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_real!(renameat, old_dirfd, old_path, new_dirfd, new_path);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("renameat2 succeeded");
                    0
                }
                Err(err) => {
                    log_message(&format!("renameat2 failed: {} - propagating error (no fallback)", err));
                    unsafe { set_errno(daemon_error_to_errno(&err)) };
                    -1
                }
            }
        }
    }

    /// Interposed renameatx_np function (macOS-specific)
    stackable_hooks::hook! {
        unsafe fn renameatx_np(old_dirfd: c_int, old_path: *const c_char, new_dirfd: c_int, new_path: *const c_char, flags: libc::c_uint) -> c_int => my_renameatx_np {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!("interposing renameatx_np({}, {}, {}, {}, {:#x})", old_dirfd, c_old_path.to_string_lossy(), new_dirfd, c_new_path.to_string_lossy(), flags));
            if raw_path_leaf_is_dot_component(c_old_path)
                || raw_path_leaf_is_dot_component(c_new_path)
            {
                log_message("renameatx_np: raw dot leaf component rejected before daemon forwarding");
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }
            let resolved_old = resolve_at_path(old_dirfd, c_old_path);
            let resolved_new = resolve_at_path(new_dirfd, c_new_path);
            if should_passthrough_native_rename_paths(&resolved_old, &resolved_new) {
                log_message("renameatx_np: sandbox temp paths routed to native syscall");
                return stackable_hooks::call_next!(
                    old_dirfd,
                    old_path,
                    new_dirfd,
                    new_path,
                    flags
                );
            }

            match send_renameatx_np_request(old_dirfd, c_old_path, new_dirfd, c_new_path, flags as c_int) {
                Ok(()) => {
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("renameatx_np succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("renameatx_np: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags)
                    } else {
                        // renameatx_np is path-based - NEVER fall back to real syscall
                        log_message(&format!("renameatx_np failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed link function
    stackable_hooks::hook! {
        unsafe fn link(old_path: *const c_char, new_path: *const c_char) -> c_int => my_link {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!("interposing link({}, {})", c_old_path.to_string_lossy(), c_new_path.to_string_lossy()));

            match send_link_request(c_old_path, c_new_path) {
                Ok(()) => {
                    // Mirror the hardlink on the workspace lower_dir so the
                    // kernel-visible filesystem stays in sync with the
                    // daemon's VFS. Without this git's index-pack
                    // `link(tmp_pack_XXX, pack-HASH.pack)` registers the
                    // link only in the VFS; the subsequent
                    // `unlink(tmp_pack_XXX)` (now hooked + call_next!'d to
                    // workspace) removes the only on-disk copy and
                    // pack-HASH.pack becomes a phantom entry — the next
                    // `open(pack-HASH.pack)` hits ENOENT against the
                    // workspace, and git surfaces "repeatedly vanishing
                    // file" + "unable to rename temporary".
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(old_path, new_path);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("link succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("link: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(old_path, new_path)
                    } else {
                        // link is path-based - NEVER fall back to real syscall
                        log_message(&format!("link failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed linkat function
    stackable_hooks::hook! {
        unsafe fn linkat(old_dirfd: c_int, old_path: *const c_char, new_dirfd: c_int, new_path: *const c_char, flags: c_int) -> c_int => my_linkat {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!("interposing linkat({}, {}, {}, {}, {:#x})", old_dirfd, c_old_path.to_string_lossy(), new_dirfd, c_new_path.to_string_lossy(), flags));

            match send_linkat_request(old_dirfd, c_old_path, new_dirfd, c_new_path, flags) {
                Ok(()) => {
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("linkat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("linkat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags)
                    } else {
                        // linkat is path-based - NEVER fall back to real syscall
                        log_message(&format!("linkat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed symlink function
    stackable_hooks::hook! {
        unsafe fn symlink(target: *const c_char, linkpath: *const c_char) -> c_int => my_symlink {
            if target.is_null() || linkpath.is_null() {
                return -1;
            }

            let c_target = unsafe { CStr::from_ptr(target) };
            let c_linkpath = unsafe { CStr::from_ptr(linkpath) };
            log_message(&format!("interposing symlink({}, {})", c_target.to_string_lossy(), c_linkpath.to_string_lossy()));

            match send_symlink_request(c_target, c_linkpath) {
                Ok(()) => {
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(target, linkpath);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("symlink succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("symlink: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(target, linkpath)
                    } else {
                        // symlink is path-based - NEVER fall back to real syscall
                        log_message(&format!("symlink failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed symlinkat function
    stackable_hooks::hook! {
        unsafe fn symlinkat(target: *const c_char, new_dirfd: c_int, linkpath: *const c_char) -> c_int => my_symlinkat {
            if target.is_null() || linkpath.is_null() {
                return -1;
            }

            let c_target = unsafe { CStr::from_ptr(target) };
            let c_linkpath = unsafe { CStr::from_ptr(linkpath) };
            log_message(&format!("interposing symlinkat({}, {}, {})", c_target.to_string_lossy(), new_dirfd, c_linkpath.to_string_lossy()));

            match send_symlinkat_request(c_target, new_dirfd, c_linkpath) {
                Ok(()) => {
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(target, new_dirfd, linkpath);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("symlinkat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("symlinkat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(target, new_dirfd, linkpath)
                    } else {
                        // symlinkat is path-based - NEVER fall back to real syscall
                        log_message(&format!("symlinkat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed unlink function
    ///
    /// After the daemon-side unlink succeeds we also call through to the
    /// native unlink. Symmetric with mkdir/rename which already do the
    /// same: in interpose+HostFs mode the file may have been written
    /// through to the workspace lower_dir (via fd_open's create branch),
    /// and the daemon's `remove_interpose_upper_file` only looks at the
    /// backstore root. Without the call_next!, lockfiles like
    /// `.git/config.lock` and `.git/shallow.lock` persist on disk forever
    /// — every subsequent `open(O_CREAT|O_EXCL)` hits EEXIST and the
    /// caller (git's lockfile.c) treats the operation as fatal.
    stackable_hooks::hook! {
        unsafe fn unlink(path: *const c_char) -> c_int => my_unlink {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing unlink({})", c_path.to_string_lossy()));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mutation_path(&absolute) {
                log_message("unlink: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path);
            }

            match send_unlink_request(c_path) {
                Ok(()) => {
                    // Also remove from workspace lower_dir to keep the
                    // kernel's view aligned with the daemon's VFS.
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(path);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("unlink succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("unlink: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path)
                    } else {
                        // unlink is path-based - NEVER fall back to real syscall
                        log_message(&format!("unlink failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed unlinkat function
    stackable_hooks::hook! {
        unsafe fn unlinkat(dirfd: c_int, path: *const c_char, flags: c_int) -> c_int => my_unlinkat {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing unlinkat({}, {}, {:#x})", dirfd, c_path.to_string_lossy(), flags));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mutation_path(&absolute) {
                log_message("unlinkat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, flags);
            }

            let resolved_path = resolve_at_path(dirfd, c_path);
            if is_agentharborfs_native_mutation_path(&resolved_path) {
                log_message("unlinkat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, flags);
            }

            match send_unlinkat_request(dirfd, c_path, flags) {
                Ok(()) => {
                    // Symmetric with mkdir/rename hooks: also remove from
                    // workspace lower_dir so the kernel's view stays
                    // aligned with the daemon's VFS. See unlink() above
                    // for the full rationale (lockfile leftovers).
                    let saved_errno = unsafe { get_errno() };
                    let resolved_path = resolve_at_path(dirfd, c_path);
                    if !mirror_to_host() {
                        // The core applied it; nothing to mirror.
                    } else if let Ok(resolved_cpath) =
                        CString::new(resolved_path.as_os_str().as_encoded_bytes())
                    {
                        if (flags & libc::AT_REMOVEDIR) != 0 {
                            stackable_hooks::call_real!(rmdir, resolved_cpath.as_ptr());
                        } else {
                            stackable_hooks::call_real!(unlink, resolved_cpath.as_ptr());
                        }
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("unlinkat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("unlinkat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(dirfd, path, flags)
                    } else {
                        // unlinkat is path-based - NEVER fall back to real syscall
                        log_message(&format!("unlinkat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed remove function (alias for unlink)
    stackable_hooks::hook! {
        unsafe fn remove(path: *const c_char) -> c_int => my_remove {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing remove({})", c_path.to_string_lossy()));
            let absolute = PathBuf::from(absolutize_path_for_daemon(c_path));
            if is_sandbox_tmp_passthrough_path(&absolute) {
                log_message("remove: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path);
            }

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mutation_path(&absolute) {
                log_message("remove: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path);
            }

            match send_remove_request(c_path) {
                Ok(()) => {
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_real!(unlink, path);
                        stackable_hooks::call_real!(rmdir, path);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("remove succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("remove: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path)
                    } else {
                        // remove is path-based - NEVER fall back to real syscall
                        log_message(&format!("remove failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed mkdir function
    stackable_hooks::hook! {
        unsafe fn mkdir(path: *const c_char, mode: mode_t) -> c_int => my_mkdir {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing mkdir({}, {:#o})", c_path.to_string_lossy(), mode));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mkdir_path(&absolute) {
                log_message("mkdir: native path routed to native syscall");
                return stackable_hooks::call_next!(path, mode);
            }

            match send_mkdir_request(c_path, mode) {
                Ok(()) => {
                    // Also create the directory on the real filesystem so that
                    // chdir and other kernel-level operations can see it.
                    // Ignore errors — the VFS is the source of truth.
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(path, mode);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("mkdir succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("mkdir: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path, mode)
                    } else {
                        // mkdir is path-based - NEVER fall back to real syscall
                        log_message(&format!("mkdir failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed rmdir function
    ///
    /// CRITICAL: Per AgentHarborFS.md requirements, path-based operations must NOT fall back.
    stackable_hooks::hook! {
        unsafe fn rmdir(path: *const c_char) -> c_int => my_rmdir {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing rmdir({})", c_path.to_string_lossy()));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mutation_path(&absolute) {
                log_message("rmdir: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path);
            }

            match send_rmdir_request(c_path) {
                Ok(()) => {
                    // Also remove from real filesystem to stay in sync.
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(path);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("rmdir succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("rmdir: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path)
                    } else {
                        // rmdir is path-based - NEVER fall back to real syscall
                        log_message(&format!("rmdir failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed mkdirat function
    stackable_hooks::hook! {
        unsafe fn mkdirat(dirfd: c_int, path: *const c_char, mode: mode_t) -> c_int => my_mkdirat {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing mkdirat({}, {}, {:#o})", dirfd, c_path.to_string_lossy(), mode));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mkdir_path(&absolute) {
                log_message("mkdirat: native path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, mode);
            }

            let resolved_path = resolve_at_path(dirfd, c_path);
            if is_agentharborfs_native_mkdir_path(&resolved_path) {
                log_message("mkdirat: native path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, mode);
            }

            match send_mkdirat_request(dirfd, c_path, mode) {
                Ok(()) => {
                    // Also create on real filesystem for chdir compatibility.
                    let saved_errno = unsafe { get_errno() };
                    if mirror_to_host() {
                        stackable_hooks::call_next!(dirfd, path, mode);
                    }
                    unsafe { set_errno(saved_errno) };
                    log_message("mkdirat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("mkdirat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(dirfd, path, mode)
                    } else {
                        // mkdirat is path-based - NEVER fall back to real syscall
                        log_message(&format!("mkdirat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed mkfifo function
    stackable_hooks::hook! {
        unsafe fn mkfifo(path: *const c_char, mode: mode_t) -> c_int => my_mkfifo {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing mkfifo({}, {:#o})", c_path.to_string_lossy(), mode));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mutation_path(&absolute) {
                log_message("mkfifo: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(path, mode);
            }

            match send_mkfifo_request(c_path, mode) {
                Ok(()) => {
                    log_message("mkfifo succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("mkfifo: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(path, mode)
                    } else {
                        // mkfifo is path-based - NEVER fall back to real syscall
                        log_message(&format!("mkfifo failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    /// Interposed mkfifoat function
    stackable_hooks::hook! {
        unsafe fn mkfifoat(dirfd: c_int, path: *const c_char, mode: mode_t) -> c_int => my_mkfifoat {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing mkfifoat({}, {}, {:#o})", dirfd, c_path.to_string_lossy(), mode));

            let absolute = absolute_process_path(c_path);
            if is_agentharborfs_native_mutation_path(&absolute) {
                log_message("mkfifoat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, mode);
            }

            let resolved_path = resolve_at_path(dirfd, c_path);
            if is_agentharborfs_native_mutation_path(&resolved_path) {
                log_message("mkfifoat: sandbox temp path routed to native syscall");
                return stackable_hooks::call_next!(dirfd, path, mode);
            }

            match send_mkfifoat_request(dirfd, c_path, mode) {
                Ok(()) => {
                    log_message("mkfifoat succeeded");
                    0 // Success
                }
                Err(err) => {
                    // Check if we were never connected (graceful degradation)
                    if !is_socket_configured() {
                        log_message("mkfifoat: socket not configured, falling back to native syscall");
                        stackable_hooks::call_next!(dirfd, path, mode)
                    } else {
                        // mkfifoat is path-based - NEVER fall back to real syscall
                        log_message(&format!("mkfifoat failed: {} - propagating error (no fallback)", err));
                        unsafe { set_errno(daemon_error_to_errno(&err)) };
                        -1
                    }
                }
            }
        }
    }

    // ===== FD-less remote-mode I/O hooks (SSH-Remote-Sessions M2) =====
    //
    // In remote mode an open returns a local placeholder memfd that maps to a
    // daemon-side `FsCore` handle in REMOTE_HANDLE_MAP.  These hooks translate
    // the seekable POSIX read/write/lseek API onto the daemon's positional
    // `FsRequest::{Read,Write}` verbs, maintaining the shim-side file offset.
    // fds NOT in the map pass straight through to the real syscall, so console
    // / socket / pipe fds and any non-workspace fd are unaffected.

    /// Forward a positional `read` to the daemon, returning the byte count or
    /// -1 with errno set.  Shared by `read`/`pread` hooks.
    unsafe fn remote_read_at(handle: u64, offset: u64, buf: *mut c_void, count: usize) -> isize {
        match send_fs_request(FsRequest::read(handle, offset, count)) {
            Ok(FsResponse::Data(d)) => {
                let n = d.data.len().min(count);
                if n > 0 {
                    unsafe { std::ptr::copy_nonoverlapping(d.data.as_ptr(), buf as *mut u8, n) };
                }
                n as isize
            }
            Ok(FsResponse::Error(e)) => {
                unsafe { set_errno(fs_error_response_to_errno(&e)) };
                -1
            }
            Ok(_) => {
                unsafe { set_errno(libc::EIO) };
                -1
            }
            Err(err) => {
                log_message(&format!("remote read transport failure: {}", err));
                unsafe { set_errno(libc::EIO) };
                -1
            }
        }
    }

    /// Forward a positional `write` to the daemon, returning the byte count or
    /// -1 with errno set.  Shared by `write`/`pwrite` hooks.
    unsafe fn remote_write_at(handle: u64, offset: u64, buf: *const c_void, count: usize) -> isize {
        let data = if count > 0 {
            unsafe { std::slice::from_raw_parts(buf as *const u8, count) }.to_vec()
        } else {
            Vec::new()
        };
        match send_fs_request(FsRequest::write(handle, offset, data)) {
            Ok(FsResponse::Written(w)) => w.len as isize,
            Ok(FsResponse::Error(e)) => {
                unsafe { set_errno(fs_error_response_to_errno(&e)) };
                -1
            }
            Ok(_) => {
                unsafe { set_errno(libc::EIO) };
                -1
            }
            Err(err) => {
                log_message(&format!("remote write transport failure: {}", err));
                unsafe { set_errno(libc::EIO) };
                -1
            }
        }
    }

    /// Look up the current shim-side offset for a remote placeholder fd.
    fn remote_handle_for(fd: c_int) -> Option<RemoteHandle> {
        REMOTE_HANDLE_MAP.lock().unwrap().get(&fd).cloned()
    }

    /// Advance the shim-side offset for a remote placeholder fd after a
    /// stream `read`/`write`.
    fn remote_advance_offset(fd: c_int, by: u64) {
        if let Some(h) = REMOTE_HANDLE_MAP.lock().unwrap().get_mut(&fd) {
            h.offset = h.offset.saturating_add(by);
        }
    }

    stackable_hooks::hook! {
        unsafe fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize => my_read_remote {
            if let Some(h) = remote_handle_for(fd) {
                let n = unsafe { remote_read_at(h.handle, h.offset, buf, count) };
                if n > 0 {
                    remote_advance_offset(fd, n as u64);
                }
                return n;
            }
            stackable_hooks::call_next!(fd, buf, count)
        }
    }

    stackable_hooks::hook! {
        unsafe fn write(fd: c_int, buf: *const c_void, count: usize) -> isize => my_write_remote {
            if let Some(h) = remote_handle_for(fd) {
                let n = unsafe { remote_write_at(h.handle, h.offset, buf, count) };
                if n > 0 {
                    remote_advance_offset(fd, n as u64);
                }
                return n;
            }
            stackable_hooks::call_next!(fd, buf, count)
        }
    }

    stackable_hooks::hook! {
        unsafe fn pread(fd: c_int, buf: *mut c_void, count: usize, offset: libc::off_t) -> isize => my_pread_remote {
            if let Some(h) = remote_handle_for(fd) {
                return unsafe { remote_read_at(h.handle, offset as u64, buf, count) };
            }
            stackable_hooks::call_next!(fd, buf, count, offset)
        }
    }

    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn pread64(fd: c_int, buf: *mut c_void, count: usize, offset: libc::off64_t) -> isize => my_pread64_remote {
            if let Some(h) = remote_handle_for(fd) {
                return unsafe { remote_read_at(h.handle, offset as u64, buf, count) };
            }
            stackable_hooks::call_next!(fd, buf, count, offset)
        }
    }

    stackable_hooks::hook! {
        unsafe fn pwrite(fd: c_int, buf: *const c_void, count: usize, offset: libc::off_t) -> isize => my_pwrite_remote {
            if let Some(h) = remote_handle_for(fd) {
                return unsafe { remote_write_at(h.handle, offset as u64, buf, count) };
            }
            stackable_hooks::call_next!(fd, buf, count, offset)
        }
    }

    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn pwrite64(fd: c_int, buf: *const c_void, count: usize, offset: libc::off64_t) -> isize => my_pwrite64_remote {
            if let Some(h) = remote_handle_for(fd) {
                return unsafe { remote_write_at(h.handle, offset as u64, buf, count) };
            }
            stackable_hooks::call_next!(fd, buf, count, offset)
        }
    }

    /// Resolve a remote-handle `lseek`/`lseek64` to a new absolute position,
    /// updating the shim-side offset in [`REMOTE_HANDLE_MAP`].  Returns the
    /// new position, or -1 with errno set.  `SEEK_END` queries the daemon for
    /// the current length via `FsRequest::GetAttr`.
    fn remote_lseek(fd: c_int, h: &RemoteHandle, offset: i64, whence: c_int) -> i64 {
        let base: i64 = match whence {
            libc::SEEK_SET => 0,
            libc::SEEK_CUR => h.offset as i64,
            libc::SEEK_END => match send_fs_request(FsRequest::getattr(h.path.clone())) {
                Ok(FsResponse::Attrs(a)) => a.len as i64,
                Ok(FsResponse::Error(e)) => {
                    unsafe { set_errno(fs_error_response_to_errno(&e)) };
                    return -1;
                }
                _ => {
                    unsafe { set_errno(libc::EIO) };
                    return -1;
                }
            },
            _ => {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            }
        };
        match base.checked_add(offset) {
            Some(p) if p >= 0 => {
                if let Some(slot) = REMOTE_HANDLE_MAP.lock().unwrap().get_mut(&fd) {
                    slot.offset = p as u64;
                }
                p
            }
            _ => {
                unsafe { set_errno(libc::EINVAL) };
                -1
            }
        }
    }

    stackable_hooks::hook! {
        unsafe fn lseek(fd: c_int, offset: libc::off_t, whence: c_int) -> libc::off_t => my_lseek_remote {
            if let Some(h) = remote_handle_for(fd) {
                return remote_lseek(fd, &h, offset as i64, whence) as libc::off_t;
            }
            stackable_hooks::call_next!(fd, offset, whence)
        }
    }

    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn lseek64(fd: c_int, offset: libc::off64_t, whence: c_int) -> libc::off64_t => my_lseek64_remote {
            if let Some(h) = remote_handle_for(fd) {
                return remote_lseek(fd, &h, offset as i64, whence) as libc::off64_t;
            }
            stackable_hooks::call_next!(fd, offset, whence)
        }
    }

    // ===== FD-less remote-mode vectored I/O (SSH-Remote-Sessions M2, Gap B) =====
    //
    // glibc stdio flushes buffered writes through `writev`; if these are not
    // forwarded for a remote placeholder fd they hit the empty placeholder
    // memfd via the real syscall and silently lose / corrupt data.  We
    // decompose the iovec into the existing positional `FsRequest::{Read,Write}`
    // verbs, exactly mirroring the `read`/`write` hooks' offset handling.  fds
    // not in REMOTE_HANDLE_MAP pass straight through unchanged.

    /// Gather the iovec array into a single owned buffer.
    unsafe fn gather_iov(iov: *const libc::iovec, iovcnt: c_int) -> Vec<u8> {
        let mut out = Vec::new();
        if iov.is_null() || iovcnt <= 0 {
            return out;
        }
        let slices = unsafe { std::slice::from_raw_parts(iov, iovcnt as usize) };
        for s in slices {
            if s.iov_len > 0 && !s.iov_base.is_null() {
                let bytes =
                    unsafe { std::slice::from_raw_parts(s.iov_base as *const u8, s.iov_len) };
                out.extend_from_slice(bytes);
            }
        }
        out
    }

    /// Total length of the iovec array (for a no-op short-circuit).
    unsafe fn iov_total_len(iov: *const libc::iovec, iovcnt: c_int) -> usize {
        if iov.is_null() || iovcnt <= 0 {
            return 0;
        }
        let slices = unsafe { std::slice::from_raw_parts(iov, iovcnt as usize) };
        slices.iter().map(|s| s.iov_len).sum()
    }

    /// Scatter up to `data.len()` bytes from `data` across the iovec array,
    /// returning the number of bytes actually placed.
    unsafe fn scatter_iov(iov: *const libc::iovec, iovcnt: c_int, data: &[u8]) -> usize {
        if iov.is_null() || iovcnt <= 0 {
            return 0;
        }
        let slices = unsafe { std::slice::from_raw_parts(iov, iovcnt as usize) };
        let mut copied = 0usize;
        for s in slices {
            if copied >= data.len() {
                break;
            }
            if s.iov_len == 0 || s.iov_base.is_null() {
                continue;
            }
            let n = s.iov_len.min(data.len() - copied);
            unsafe {
                std::ptr::copy_nonoverlapping(data[copied..].as_ptr(), s.iov_base as *mut u8, n)
            };
            copied += n;
        }
        copied
    }

    /// Forward a vectored read at `offset` for a remote handle, scattering the
    /// returned bytes into the iovec.  Returns the byte count or -1/errno.
    unsafe fn remote_readv_at(
        handle: u64,
        offset: u64,
        iov: *const libc::iovec,
        iovcnt: c_int,
    ) -> isize {
        let total = unsafe { iov_total_len(iov, iovcnt) };
        if total == 0 {
            return 0;
        }
        match send_fs_request(FsRequest::read(handle, offset, total)) {
            Ok(FsResponse::Data(d)) => {
                let n = unsafe { scatter_iov(iov, iovcnt, &d.data) };
                n as isize
            }
            Ok(FsResponse::Error(e)) => {
                unsafe { set_errno(fs_error_response_to_errno(&e)) };
                -1
            }
            Ok(_) => {
                unsafe { set_errno(libc::EIO) };
                -1
            }
            Err(err) => {
                log_message(&format!("remote readv transport failure: {}", err));
                unsafe { set_errno(libc::EIO) };
                -1
            }
        }
    }

    /// Forward a vectored write at `offset` for a remote handle, gathering the
    /// iovec first.  Returns the byte count or -1/errno.
    unsafe fn remote_writev_at(
        handle: u64,
        offset: u64,
        iov: *const libc::iovec,
        iovcnt: c_int,
    ) -> isize {
        let data = unsafe { gather_iov(iov, iovcnt) };
        if data.is_empty() {
            return 0;
        }
        match send_fs_request(FsRequest::write(handle, offset, data)) {
            Ok(FsResponse::Written(w)) => w.len as isize,
            Ok(FsResponse::Error(e)) => {
                unsafe { set_errno(fs_error_response_to_errno(&e)) };
                -1
            }
            Ok(_) => {
                unsafe { set_errno(libc::EIO) };
                -1
            }
            Err(err) => {
                log_message(&format!("remote writev transport failure: {}", err));
                unsafe { set_errno(libc::EIO) };
                -1
            }
        }
    }

    stackable_hooks::hook! {
        unsafe fn readv(fd: c_int, iov: *const libc::iovec, iovcnt: c_int) -> isize => my_readv_remote {
            if let Some(h) = remote_handle_for(fd) {
                let n = unsafe { remote_readv_at(h.handle, h.offset, iov, iovcnt) };
                if n > 0 {
                    remote_advance_offset(fd, n as u64);
                }
                return n;
            }
            stackable_hooks::call_next!(fd, iov, iovcnt)
        }
    }

    stackable_hooks::hook! {
        unsafe fn writev(fd: c_int, iov: *const libc::iovec, iovcnt: c_int) -> isize => my_writev_remote {
            if let Some(h) = remote_handle_for(fd) {
                let n = unsafe { remote_writev_at(h.handle, h.offset, iov, iovcnt) };
                if n > 0 {
                    remote_advance_offset(fd, n as u64);
                }
                return n;
            }
            stackable_hooks::call_next!(fd, iov, iovcnt)
        }
    }

    stackable_hooks::hook! {
        unsafe fn preadv(fd: c_int, iov: *const libc::iovec, iovcnt: c_int, offset: libc::off_t) -> isize => my_preadv_remote {
            if let Some(h) = remote_handle_for(fd) {
                return unsafe { remote_readv_at(h.handle, offset as u64, iov, iovcnt) };
            }
            stackable_hooks::call_next!(fd, iov, iovcnt, offset)
        }
    }

    stackable_hooks::hook! {
        unsafe fn pwritev(fd: c_int, iov: *const libc::iovec, iovcnt: c_int, offset: libc::off_t) -> isize => my_pwritev_remote {
            if let Some(h) = remote_handle_for(fd) {
                return unsafe { remote_writev_at(h.handle, offset as u64, iov, iovcnt) };
            }
            stackable_hooks::call_next!(fd, iov, iovcnt, offset)
        }
    }

    // ===== FD-less remote-mode unsupportable ops (SSH-Remote-Sessions M2, Gap B) =====
    //
    // mmap / sendfile / copy_file_range against a remote placeholder fd cannot
    // be forwarded for M2 (no real OS file backs the placeholder; an mmap would
    // map the empty memfd and silently serve zeroes).  The remote-mode
    // invariant forbids any silent success against the placeholder, so we
    // detect a remote fd and fail with an explicit errno (ENODEV) instead.
    // Non-remote fds pass through unchanged.

    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn mmap(addr: *mut c_void, length: size_t, prot: c_int, flags: c_int, fd: c_int, offset: off_t) -> *mut c_void => my_mmap_remote {
            // MAP_ANONYMOUS ignores fd; only a file-backed mapping can target a
            // remote placeholder fd.
            if (flags & libc::MAP_ANONYMOUS) == 0 && remote_handle_for(fd).is_some() {
                log_message(&format!("remote mmap on fd {} is unsupported in remote mode; failing ENODEV", fd));
                unsafe { set_errno(libc::ENODEV) };
                return libc::MAP_FAILED;
            }
            stackable_hooks::call_next!(addr, length, prot, flags, fd, offset)
        }
    }

    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn sendfile(out_fd: c_int, in_fd: c_int, offset: *mut off_t, count: size_t) -> ssize_t => my_sendfile_remote {
            if remote_handle_for(out_fd).is_some() || remote_handle_for(in_fd).is_some() {
                log_message("remote sendfile is unsupported in remote mode; failing ENODEV");
                unsafe { set_errno(libc::ENODEV) };
                return -1;
            }
            stackable_hooks::call_next!(out_fd, in_fd, offset, count)
        }
    }

    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn copy_file_range(fd_in: c_int, off_in: *mut libc::off64_t, fd_out: c_int, off_out: *mut libc::off64_t, len: libc::size_t, flags: libc::c_uint) -> libc::ssize_t => my_copy_file_range_remote {
            if remote_handle_for(fd_in).is_some() || remote_handle_for(fd_out).is_some() {
                log_message("remote copy_file_range is unsupported in remote mode; failing ENODEV");
                unsafe { set_errno(libc::ENODEV) };
                return -1;
            }
            stackable_hooks::call_next!(fd_in, off_in, fd_out, off_out, len, flags)
        }
    }

    /// Interposed close function (for fd tracking)
    stackable_hooks::hook! {
        unsafe fn close(fd: c_int) -> c_int => my_close_fd_tracking {
            if let Some(rc) = unsafe { cleanup_before_close(fd) } {
                return rc;
            }

            stackable_hooks::call_next!(fd)
        }
    }

    unsafe fn cleanup_before_close(fd: c_int) -> Option<c_int> {
        if fd == CONTROL_STREAM_FD.load(std::sync::atomic::Ordering::SeqCst) {
            log_message(&format!(
                "close({}) ignored for AgentHarborFS control socket",
                fd
            ));
            return Some(0);
        }

        // FD-less remote mode (SSH-Remote-Sessions M2): if this fd is a
        // placeholder for a remote daemon handle, forward `FsRequest::Close`
        // and close the local memfd. Done first so the daemon-side handle
        // is always released even if later cleanup paths early-return.
        if let Some(remote) = REMOTE_HANDLE_MAP.lock().unwrap().remove(&fd) {
            let _ = send_fs_request(FsRequest::close(remote.handle));
            let rc = stackable_hooks::call_real!(close, fd);
            log_message(&format!(
                "remote close: fd {} (daemon handle {}) -> rc {}",
                fd, remote.handle, rc
            ));
            return Some(rc);
        }

        // Check if this fd is a kqueue or being watched by kqueue and notify daemon to unregister.
        {
            let is_kqueue = KQUEUE_FDS.lock().unwrap().contains(&fd);

            if is_kqueue {
                // This is a kqueue being closed - clean up all its watches.
                let pid = std::process::id();
                let request = Request::watch_unregister_kqueue(pid, fd as u32);

                if let Err(e) = send_request(request, |response| match response {
                    Response::WatchUnregisterKqueue(_) | Response::Error(_) => Some(()),
                    _ => None,
                }) {
                    log_message(&format!(
                        "failed to send kqueue unregister for fd {}: {}",
                        fd, e
                    ));
                } else {
                    log_message(&format!("sent kqueue unregister for kqueue fd {}", fd));
                }

                KQUEUE_FDS.lock().unwrap().remove(&fd);
                DOORBELL_IDENTS.lock().unwrap().remove(&fd);
                WATCHER_TABLE.lock().unwrap().retain(|(kq_fd, _), _| *kq_fd != fd);
            } else {
                let mut watcher_table = WATCHER_TABLE.lock().unwrap();
                let watching_kqueues: Vec<_> = watcher_table
                    .keys()
                    .filter(|(_, watched_fd)| *watched_fd == fd as u32)
                    .map(|(kq_fd, _)| *kq_fd)
                    .collect();

                watcher_table.retain(|(_, watched_fd), _| *watched_fd != fd as u32);

                for kq_fd in watching_kqueues {
                    let pid = std::process::id();
                    let request = Request::watch_unregister_fd(pid, fd as u32);

                    if let Err(e) = send_request(request, |response| match response {
                        Response::WatchUnregisterFd(_) | Response::Error(_) => Some(()),
                        _ => None,
                    }) {
                        log_message(&format!(
                            "failed to send watch unregister for fd {}: {}",
                            fd, e
                        ));
                    } else {
                        log_message(&format!(
                            "sent watch unregister for fd {} on kqueue {}",
                            fd, kq_fd
                        ));
                    }
                }
            }
        }

        with_dirfd_mapping(|mapping| {
            mapping.remove_path(fd);
            log_message(&format!("removed fd {} from tracking", fd));
        });
        FD_HANDLE_MAP.lock().unwrap().remove(&fd);
        None
    }

    #[cfg(test)]
    pub(super) unsafe fn cleanup_before_close_for_test(fd: c_int) -> Option<c_int> {
        unsafe { cleanup_before_close(fd) }
    }

    #[cfg(target_os = "macos")]
    extern "C" {
        #[link_name = "close$NOCANCEL"]
        fn close_nocancel(fd: c_int) -> c_int;
    }

    #[cfg(target_os = "macos")]
    #[no_mangle]
    pub unsafe extern "C" fn agentharborfs_close_nocancel(fd: c_int) -> c_int {
        log_message(&format!("interposing close$NOCANCEL({})", fd));
        if let Some(rc) = unsafe { cleanup_before_close(fd) } {
            return rc;
        }
        stackable_hooks::call_real!(close, fd)
    }

    #[cfg(target_os = "macos")]
    #[allow(non_upper_case_globals)]
    #[link_section = "__DATA,__interpose"]
    #[used]
    static AGENTHARBORFS_INTERPOSE_CLOSE_NOCANCEL:
        stackable_hooks::dyld_insert_libraries::Interpose =
        stackable_hooks::dyld_insert_libraries::Interpose {
            replacement: agentharborfs_close_nocancel as *const (),
            replacee: close_nocancel as *const (),
        };

    /// Interposed dup function (for fd tracking)
    stackable_hooks::hook! {
        unsafe fn dup(oldfd: c_int) -> c_int => my_dup_fd_tracking {
            let result = stackable_hooks::call_next!(oldfd);
            if result >= 0 {
                // Duplicate the fd mapping
                with_dirfd_mapping(|mapping| {
                    mapping.dup_fd(oldfd, result);
                    log_message(&format!("duplicated fd {} -> {}", oldfd, result));
                });
                dup_fd_handle(oldfd, result);
            }
            result
        }
    }

    /// Interposed dup2 function (for fd tracking)
    stackable_hooks::hook! {
        unsafe fn dup2(oldfd: c_int, newfd: c_int) -> c_int => my_dup2_fd_tracking {
            let result = stackable_hooks::call_next!(oldfd, newfd);
            if result >= 0 {
                // Duplicate the fd mapping
                with_dirfd_mapping(|mapping| {
                    mapping.dup_fd(oldfd, newfd);
                    log_message(&format!("duplicated fd {} -> {} with dup2", oldfd, newfd));
                });
                dup_fd_handle(oldfd, newfd);
            }
            result
        }
    }

    /// Interposed dup3 function (for fd tracking)
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn dup3(oldfd: c_int, newfd: c_int, flags: c_int) -> c_int => my_dup3_fd_tracking {
            let result = stackable_hooks::call_next!(oldfd, newfd, flags);
            if result >= 0 {
                // Duplicate the fd mapping
                with_dirfd_mapping(|mapping| {
                    mapping.dup_fd(oldfd, newfd);
                    log_message(&format!("duplicated fd {} -> {} with dup3", oldfd, newfd));
                });
                dup_fd_handle(oldfd, newfd);
            }
            result
        }
    }

    #[cfg(target_os = "macos")]
    unsafe fn rewrite_f_getpath_result(buffer: *mut libc::c_char) {
        if buffer.is_null() {
            return;
        }

        let native_path = unsafe { CStr::from_ptr(buffer) }.to_string_lossy().into_owned();
        let normalized = normalize_interpose_realpath(Path::new(&native_path));
        let normalized_bytes = normalized.to_string_lossy();
        if normalized_bytes.as_ref() == native_path {
            return;
        }

        let bytes = normalized_bytes.as_bytes();
        if bytes.len() >= libc::PATH_MAX as usize {
            return;
        }

        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast::<u8>(), bytes.len());
            *buffer.add(bytes.len()) = 0;
        }
        log_message(&format!(
            "fcntl(F_GETPATH) normalized native backstore path {} -> {}",
            native_path, normalized_bytes
        ));
    }

    #[cfg(target_os = "macos")]
    unsafe fn rewrite_path_buffer(buffer: *mut libc::c_char, path: PathBuf, context: &str) {
        if buffer.is_null() {
            return;
        }

        let native_path = unsafe { CStr::from_ptr(buffer) }.to_string_lossy().into_owned();
        let normalized_bytes = path.to_string_lossy();
        if normalized_bytes.as_ref() == native_path {
            return;
        }

        let bytes = normalized_bytes.as_bytes();
        if bytes.len() >= libc::PATH_MAX as usize {
            return;
        }

        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer.cast::<u8>(), bytes.len());
            *buffer.add(bytes.len()) = 0;
        }
        log_message(&format!(
            "{} normalized native backstore path {} -> {}",
            context, native_path, normalized_bytes
        ));
    }

    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn _NSGetExecutablePath(buf: *mut libc::c_char, bufsize: *mut u32) -> c_int => my_ns_get_executable_path {
            let result = stackable_hooks::call_next!(buf, bufsize);
            if result == 0 && !buf.is_null() {
                let native_path = unsafe { CStr::from_ptr(buf) }.to_string_lossy().into_owned();
                let normalized = normalize_interpose_executable_path(Path::new(&native_path));
                unsafe { rewrite_path_buffer(buf, normalized, "_NSGetExecutablePath") };
            }
            result
        }
    }

    /// Interposed fcntl function (for F_DUPFD fd tracking and macOS F_GETPATH identity).
    ///
    /// Directory walkers such as GNU find duplicate directory fds through
    /// `fcntl(F_DUPFD*)` before issuing relative `fstatat` calls. Preserve the
    /// AgentHarborFS dirfd mapping for those duplicates just like `dup(2)`.
    ///
    /// On macOS, `fcntl(F_GETPATH)` is also a path-identity API. Daemon-opened
    /// fds point at the HostFs backstore, but callers must see the logical
    /// workspace path or tools with canonical filename tables can treat one
    /// source file as two different modules.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    stackable_hooks::hook! {
        unsafe fn fcntl(fd: c_int, cmd: c_int, arg: libc::c_ulong) -> c_int => my_fcntl_fd_tracking {
            let result = stackable_hooks::call_next!(fd, cmd, arg);

            #[cfg(target_os = "macos")]
            if result >= 0 && cmd == libc::F_GETPATH {
                unsafe { rewrite_f_getpath_result(arg as *mut libc::c_char) };
            }

            if result >= 0 && (cmd == libc::F_DUPFD || cmd == libc::F_DUPFD_CLOEXEC) {
                with_dirfd_mapping(|mapping| {
                    mapping.dup_fd(fd, result);
                    log_message(&format!(
                        "duplicated fd {} -> {} with fcntl({})",
                        fd, result, cmd
                    ));
                });
                dup_fd_handle(fd, result);
            }
            result
        }
    }

    /// Compute the shim's new tracked cwd from the chdir target, without
    /// calling back into the filesystem (which would re-enter the shim's
    /// hooked stat/open and could fail under HookGuard re-entry rules).
    ///
    /// - Absolute target → return it normalized.
    /// - Relative target → join with current tracked cwd, then normalize
    ///   `./..` components.
    ///
    /// We do NOT follow symlinks here. `realpath`-style resolution would
    /// require traversing the filesystem; the kernel has already done its
    /// own resolution in the real `chdir` syscall, so all we need is a
    /// consistent absolute string to use for subsequent
    /// `absolutize_path_for_daemon` calls.
    fn compute_chdir_target(current_cwd: &Path, target: &Path) -> PathBuf {
        let combined = if target.is_absolute() {
            target.to_path_buf()
        } else {
            current_cwd.join(target)
        };
        let mut out = PathBuf::new();
        for component in combined.components() {
            use std::path::Component;
            match component {
                Component::Prefix(p) => out.push(p.as_os_str()),
                Component::RootDir => out.push("/"),
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(c) => out.push(c),
            }
        }
        if out.as_os_str().is_empty() {
            out.push("/");
        }
        out
    }

    /// Interposed chdir function (for cwd tracking)
    stackable_hooks::hook! {
        unsafe fn chdir(path: *const c_char) -> c_int => my_chdir_fd_tracking {
            if path.is_null() {
                return stackable_hooks::call_next!(path);
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let logical_cwd = c_path.to_str().ok().map(|path_str| {
                let target = PathBuf::from(path_str);
                with_dirfd_mapping(|mapping| compute_chdir_target(&mapping.cwd, &target))
            });

            let mut result = stackable_hooks::call_next!(path);
            if result != 0 {
                let errno = unsafe { get_errno() };
                if matches!(errno, libc::ENOENT | libc::ENOTDIR) {
                    if let Some(ref logical) = logical_cwd {
                        let backstore = translate_workspace_path_to_backstore(logical);
                        if backstore != *logical {
                            if let Ok(backstore_cstr) =
                                CString::new(backstore.as_os_str().as_encoded_bytes())
                            {
                                log_message(&format!(
                                    "chdir({}) failed with {}; retrying via backstore {}",
                                    logical.display(),
                                    errno,
                                    backstore.display()
                                ));
                                result = stackable_hooks::call_next!(backstore_cstr.as_ptr());
                            }
                        }
                    }
                }
            }
            // A directory the branch has and the host does not (made in the
            // branch, or the only copy is in a store): the kernel's cwd is
            // the empty, read-only placeholder and the logical cwd is the
            // branch's directory, which every relative path the shim
            // forwards is resolved against. Nothing unhooked reaches the
            // baseline through it.
            if result != 0 && is_socket_configured() {
                if let Some(ref logical) = logical_cwd {
                    if branch_has_directory(logical) {
                        if let Ok(fd) = open_placeholder_directory(libc::O_CLOEXEC) {
                            result = stackable_hooks::call_real!(fchdir, fd);
                            let _ = stackable_hooks::call_real!(close, fd);
                            log_message(&format!(
                                "chdir({}) has no host directory; kernel cwd is the placeholder",
                                logical.display()
                            ));
                        }
                    }
                }
            }

            if result == 0 {
                if let Some(new_cwd) = logical_cwd {
                    with_dirfd_mapping(|mapping| {
                        mapping.set_cwd(new_cwd.clone());
                        log_message(&format!("updated cwd to {}", new_cwd.display()));
                    });
                }
            }
            result
        }
    }

    /// Interposed getcwd function.
    ///
    /// macOS interpose mode starts processes in the logical lower workspace
    /// while overlay-only directories are represented in the AgentHarborFS daemon.
    /// Some tools, notably Git, call `getcwd(3)` after `chdir(2)`. If the
    /// kernel-visible cwd cannot be resolved, return the cwd tracked by the
    /// shim's `chdir`/`fchdir` hooks so those tools keep operating on the
    /// daemon-visible path.
    stackable_hooks::hook! {
        unsafe fn getcwd(buf: *mut c_char, size: size_t) -> *mut c_char => my_getcwd {
            let native = stackable_hooks::call_next!(buf, size);
            if !is_socket_configured() {
                return native;
            }
            // The kernel's cwd is the placeholder for a directory only the
            // branch has (see the `chdir` hook): the cwd is the logical one.
            if !native.is_null() {
                let at_placeholder = {
                    use std::os::unix::ffi::OsStrExt;
                    let kernel = unsafe { CStr::from_ptr(native) };
                    Path::new(OsStr::from_bytes(kernel.to_bytes()))
                        == placeholder_directory_path().as_path()
                };
                if !at_placeholder {
                    return native;
                }
                if buf.is_null() {
                    unsafe { libc::free(native.cast()) };
                }
            }

            let cwd = with_dirfd_mapping(|mapping| mapping.cwd.clone());
            let Ok(cwd_cstring) = CString::new(cwd.as_os_str().as_encoded_bytes()) else {
                unsafe { set_errno(libc::EINVAL) };
                return std::ptr::null_mut();
            };
            let bytes = cwd_cstring.as_bytes_with_nul();

            if buf.is_null() {
                let alloc_size = if size == 0 { bytes.len() } else { size };
                if alloc_size < bytes.len() {
                    unsafe { set_errno(libc::ERANGE) };
                    return std::ptr::null_mut();
                }
                let out = unsafe { libc::malloc(alloc_size) as *mut c_char };
                if out.is_null() {
                    unsafe { set_errno(libc::ENOMEM) };
                    return std::ptr::null_mut();
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
                }
                log_message(&format!("getcwd synthesized {}", cwd.display()));
                return out;
            }

            if size < bytes.len() {
                unsafe { set_errno(libc::ERANGE) };
                return std::ptr::null_mut();
            }

            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
            }
            log_message(&format!("getcwd synthesized {}", cwd.display()));
            buf
        }
    }

    /// Interposed fchdir function (for cwd tracking)
    stackable_hooks::hook! {
        unsafe fn fchdir(fd: c_int) -> c_int => my_fchdir_fd_tracking {
            let result = stackable_hooks::call_next!(fd);
            if result == 0 {
                // Update current working directory from fd
                with_dirfd_mapping(|mapping| {
                    if let Some(path) = mapping.get_path(fd).cloned() {
                        mapping.set_cwd(path.clone());
                        log_message(&format!("updated cwd to {} via fd {}", path.display(), fd));
                    }
                });
            }
            result
        }
    }

    /// Interposed getxattr function
    stackable_hooks::hook! {
        unsafe fn getxattr(path: *const c_char, name: *const c_char, value: *mut c_void, size: size_t) -> ssize_t => my_getxattr {
            if path.is_null() || name.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let c_name = unsafe { CStr::from_ptr(name) };

            log_message(&format!("interposing getxattr({}, {}, {}, {})",
                c_path.to_string_lossy(), c_name.to_string_lossy(), value as usize, size));

            let request = GetxattrRequest {
                path: c_path.to_bytes().to_vec(),
                name: c_name.to_bytes().to_vec(),
            };

            match send_request(Request::Getxattr((b"1".to_vec(), request)), |response| match response {
                Response::Getxattr(resp) => Some(resp),
                _ => None,
            }) {
                Ok(response) => {
                    let value_len = response.value.len();
                    if size == 0 {
                        // Return required buffer size
                        return value_len as ssize_t;
                    } else if value.is_null() {
                        return -1;
                    } else if value_len > size {
                        // Buffer too small
                        unsafe { set_errno(libc::ERANGE) };
                        return -1;
                    } else {
                        // Copy value to buffer
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                response.value.as_ptr(),
                                value as *mut u8,
                                value_len
                            );
                        }
                        return value_len as ssize_t;
                    }
                }
                Err(_) => {
                    // Fallback to original function
                    return stackable_hooks::call_next!(path, name, value, size);
                }
            }
        }
    }

    /// Interposed lgetxattr function
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn lgetxattr(path: *const c_char, name: *const c_char, value: *mut c_void, size: size_t, position: u32, options: c_int) -> ssize_t => my_lgetxattr {
            if path.is_null() || name.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let c_name = unsafe { CStr::from_ptr(name) };

            log_message(&format!("interposing lgetxattr({}, {}, {}, {}, {}, {})",
                c_path.to_string_lossy(), c_name.to_string_lossy(), value as usize, size, position, options));

            let request = LgetxattrRequest {
                path: c_path.to_bytes().to_vec(),
                name: c_name.to_bytes().to_vec(),
            };

            match send_request(Request::Lgetxattr((b"1".to_vec(), request)), |response| match response {
                Response::Lgetxattr(resp) => Some(resp),
                _ => None,
            }) {
                Ok(response) => {
                    let value_len = response.value.len();
                    if size == 0 {
                        return value_len as ssize_t;
                    } else if value.is_null() {
                        return -1;
                    } else if value_len > size {
                        unsafe { set_errno(libc::ERANGE) };
                        return -1;
                    } else {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                response.value.as_ptr(),
                                value as *mut u8,
                                value_len
                            );
                        }
                        return value_len as ssize_t;
                    }
                }
                _ => {
                    return stackable_hooks::call_next!(path, name, value, size, position, options);
                }
            }
        }
    }

    /// Interposed fgetxattr function
    stackable_hooks::hook! {
        unsafe fn fgetxattr(fd: c_int, name: *const c_char, value: *mut c_void, size: size_t, position: u32, options: c_int) -> ssize_t => my_fgetxattr {
            if name.is_null() {
                return -1;
            }

            let c_name = unsafe { CStr::from_ptr(name) };

            log_message(&format!("interposing fgetxattr({}, {}, {}, {}, {}, {})",
                fd, c_name.to_string_lossy(), value as usize, size, position, options));

            let request = FgetxattrRequest {
                handle_id: fd as u64, // For now, assume fd maps directly to handle_id
                name: c_name.to_bytes().to_vec(),
            };

            match send_request(Request::Fgetxattr((b"1".to_vec(), request)), |response| match response {
                Response::Fgetxattr(resp) => Some(resp),
                _ => None,
            }) {
                Ok(response) => {
                    let value_len = response.value.len();
                    if size == 0 {
                        return value_len as ssize_t;
                    } else if value.is_null() {
                        return -1;
                    } else if value_len > size {
                        unsafe { set_errno(libc::ERANGE) };
                        return -1;
                    } else {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                response.value.as_ptr(),
                                value as *mut u8,
                                value_len
                            );
                        }
                        return value_len as ssize_t;
                    }
                }
                _ => {
                    return stackable_hooks::call_next!(fd, name, value, size, position, options);
                }
            }
        }
    }

    /// Interposed setxattr function
    stackable_hooks::hook! {
        unsafe fn setxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: size_t, position: u32, options: c_int) -> c_int => my_setxattr {
            if path.is_null() || name.is_null() || value.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let c_name = unsafe { CStr::from_ptr(name) };
            let value_slice = unsafe { std::slice::from_raw_parts(value as *const u8, size) };

            log_message(&format!("interposing setxattr({}, {}, value[{}])",
                c_path.to_string_lossy(), c_name.to_string_lossy(), size));

            let request = SetxattrRequest {
                path: c_path.to_bytes().to_vec(),
                name: c_name.to_bytes().to_vec(),
                value: value_slice.to_vec(),
                flags: options as u32,
            };

            match send_request(Request::Setxattr((b"1".to_vec(), request)), |response| match response {
                Response::Setxattr(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                _ => {
                    return stackable_hooks::call_next!(path, name, value, size, position, options);
                }
            }
        }
    }

    /// Interposed lsetxattr function
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn lsetxattr(path: *const c_char, name: *const c_char, value: *const c_void, size: size_t, position: u32, options: c_int) -> c_int => my_lsetxattr {
            if path.is_null() || name.is_null() || value.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let c_name = unsafe { CStr::from_ptr(name) };
            let value_slice = unsafe { std::slice::from_raw_parts(value as *const u8, size) };

            log_message(&format!("interposing lsetxattr({}, {}, value[{}])",
                c_path.to_string_lossy(), c_name.to_string_lossy(), size));

            let request = LsetxattrRequest {
                path: c_path.to_bytes().to_vec(),
                name: c_name.to_bytes().to_vec(),
                value: value_slice.to_vec(),
                flags: options as u32,
            };

            match send_request(Request::Lsetxattr((b"1".to_vec(), request)), |response| match response {
                Response::Lsetxattr(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                _ => {
                    return stackable_hooks::call_next!(path, name, value, size, position, options);
                }
            }
        }
    }

    /// Interposed fsetxattr function
    stackable_hooks::hook! {
        unsafe fn fsetxattr(fd: c_int, name: *const c_char, value: *const c_void, size: size_t, position: u32, options: c_int) -> c_int => my_fsetxattr {
            if name.is_null() || value.is_null() {
                return -1;
            }

            let c_name = unsafe { CStr::from_ptr(name) };
            let value_slice = unsafe { std::slice::from_raw_parts(value as *const u8, size) };

            log_message(&format!("interposing fsetxattr({}, {}, value[{}])",
                fd, c_name.to_string_lossy(), size));

            let request = FsetxattrRequest {
                handle_id: fd as u64, // For now, assume fd maps directly to handle_id
                name: c_name.to_bytes().to_vec(),
                value: value_slice.to_vec(),
                flags: options as u32,
            };

            match send_request(Request::Fsetxattr((b"1".to_vec(), request)), |response| match response {
                Response::Fsetxattr(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                _ => {
                    return stackable_hooks::call_next!(fd, name, value, size, position, options);
                }
            }
        }
    }

    /// Interposed listxattr function
    stackable_hooks::hook! {
        unsafe fn listxattr(path: *const c_char, namebuf: *mut c_char, size: size_t, options: c_int) -> ssize_t => my_listxattr {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing listxattr({}, {}, {}, {})",
                c_path.to_string_lossy(), namebuf as usize, size, options));

            let request = ListxattrRequest {
                path: c_path.to_bytes().to_vec(),
            };

            match send_request(Request::Listxattr((b"1".to_vec(), request)), |response| match response {
                Response::Listxattr(resp) => Some(resp),
                _ => None,
            }) {
                Ok(response) => {
                    let names_data: Vec<u8> = response.names.into_iter().flatten().collect();
                    let names_len = names_data.len();
                    if size == 0 {
                        return names_len as ssize_t;
                    } else if namebuf.is_null() {
                        return -1;
                    } else if names_len > size {
                        unsafe { set_errno(libc::ERANGE) };
                        return -1;
                    } else {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                names_data.as_ptr(),
                                namebuf as *mut u8,
                                names_len
                            );
                        }
                        return names_len as ssize_t;
                    }
                }
                _ => {
                    return stackable_hooks::call_next!(path, namebuf, size, options);
                }
            }
        }
    }

    /// Interposed llistxattr function
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn llistxattr(path: *const c_char, namebuf: *mut c_char, size: size_t, options: c_int) -> ssize_t => my_llistxattr {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing llistxattr({}, {}, {}, {})",
                c_path.to_string_lossy(), namebuf as usize, size, options));

            let request = LlistxattrRequest {
                path: c_path.to_bytes().to_vec(),
            };

            match send_request(Request::Llistxattr((b"1".to_vec(), request)), |response| match response {
                Response::Llistxattr(resp) => Some(resp),
                _ => None,
            }) {
                Ok(response) => {
                    let names_data: Vec<u8> = response.names.into_iter().flatten().collect();
                    let names_len = names_data.len();
                    if size == 0 {
                        return names_len as ssize_t;
                    } else if namebuf.is_null() {
                        return -1;
                    } else if names_len > size {
                        unsafe { set_errno(libc::ERANGE) };
                        return -1;
                    } else {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                names_data.as_ptr(),
                                namebuf as *mut u8,
                                names_len
                            );
                        }
                        return names_len as ssize_t;
                    }
                }
                _ => {
                    return stackable_hooks::call_next!(path, namebuf, size, options);
                }
            }
        }
    }

    /// Interposed flistxattr function
    stackable_hooks::hook! {
        unsafe fn flistxattr(fd: c_int, namebuf: *mut c_char, size: size_t, options: c_int) -> ssize_t => my_flistxattr {
            log_message(&format!("interposing flistxattr({}, {}, {}, {})",
                fd, namebuf as usize, size, options));

            let request = FlistxattrRequest {
                handle_id: fd as u64, // For now, assume fd maps directly to handle_id
            };

            match send_request(Request::Flistxattr((b"1".to_vec(), request)), |response| match response {
                Response::Flistxattr(resp) => Some(resp),
                _ => None,
            }) {
                Ok(response) => {
                    let names_data: Vec<u8> = response.names.into_iter().flatten().collect();
                    let names_len = names_data.len();
                    if size == 0 {
                        return names_len as ssize_t;
                    } else if namebuf.is_null() {
                        return -1;
                    } else if names_len > size {
                        unsafe { set_errno(libc::ERANGE) };
                        return -1;
                    } else {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                names_data.as_ptr(),
                                namebuf as *mut u8,
                                names_len
                            );
                        }
                        return names_len as ssize_t;
                    }
                }
                _ => {
                    return stackable_hooks::call_next!(fd, namebuf, size, options);
                }
            }
        }
    }

    /// Interposed removexattr function
    stackable_hooks::hook! {
        unsafe fn removexattr(path: *const c_char, name: *const c_char, options: c_int) -> c_int => my_removexattr {
            if path.is_null() || name.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let c_name = unsafe { CStr::from_ptr(name) };

            log_message(&format!("interposing removexattr({}, {}, {})",
                c_path.to_string_lossy(), c_name.to_string_lossy(), options));

            let request = RemovexattrRequest {
                path: c_path.to_bytes().to_vec(),
                name: c_name.to_bytes().to_vec(),
            };

            match send_request(Request::Removexattr((b"1".to_vec(), request)), |response| match response {
                Response::Removexattr(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                _ => {
                    return stackable_hooks::call_next!(path, name, options);
                }
            }
        }
    }

    /// Interposed lremovexattr function
    #[cfg(target_os = "linux")]
    stackable_hooks::hook! {
        unsafe fn lremovexattr(path: *const c_char, name: *const c_char, options: c_int) -> c_int => my_lremovexattr {
            if path.is_null() || name.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let c_name = unsafe { CStr::from_ptr(name) };

            log_message(&format!("interposing lremovexattr({}, {}, {})",
                c_path.to_string_lossy(), c_name.to_string_lossy(), options));

            let request = LremovexattrRequest {
                path: c_path.to_bytes().to_vec(),
                name: c_name.to_bytes().to_vec(),
            };

            match send_request(Request::Lremovexattr((b"1".to_vec(), request)), |response| match response {
                Response::Lremovexattr(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                _ => {
                    return stackable_hooks::call_next!(path, name, options);
                }
            }
        }
    }

    /// Interposed fremovexattr function
    stackable_hooks::hook! {
        unsafe fn fremovexattr(fd: c_int, name: *const c_char, options: c_int) -> c_int => my_fremovexattr {
            if name.is_null() {
                return -1;
            }

            let c_name = unsafe { CStr::from_ptr(name) };

            log_message(&format!("interposing fremovexattr({}, {}, {})",
                fd, c_name.to_string_lossy(), options));

            let request = FremovexattrRequest {
                handle_id: fd as u64, // For now, assume fd maps directly to handle_id
                name: c_name.to_bytes().to_vec(),
            };

            match send_request(Request::Fremovexattr((b"1".to_vec(), request)), |response| match response {
                Response::Fremovexattr(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(fd, name, options);
                }
            }
        }
    }

    /// Interposed acl_get_file function
    stackable_hooks::hook! {
        unsafe fn acl_get_file(path: *const c_char, acl_type: acl_type_t) -> acl_t => my_acl_get_file {
            if path.is_null() {
                return std::ptr::null_mut();
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing acl_get_file({}, {})",
                c_path.to_string_lossy(), acl_type));

            let request = AclGetFileRequest {
                path: c_path.to_bytes().to_vec(),
                acl_type,
            };

            match send_request(Request::AclGetFile((b"1".to_vec(), request)), |response| match response {
                Response::AclGetFile(resp) => Some(resp.acl_data),
                _ => None,
            }) {
                Ok(acl_data) => {
                    // Convert binary ACL data back to acl_t
                    if !acl_data.is_empty() {
                        1 as acl_t
                    } else {
                        std::ptr::null_mut()
                    }
                }
                Err(_) => {
                    return stackable_hooks::call_next!(path, acl_type);
                }
            }
        }
    }

    /// Interposed acl_set_file function
    stackable_hooks::hook! {
        unsafe fn acl_set_file(path: *const c_char, acl_type: acl_type_t, acl: acl_t) -> c_int => my_acl_set_file {
            if path.is_null() || acl.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing acl_set_file({}, {}, {:p})",
                c_path.to_string_lossy(), acl_type, acl));

            // Convert acl_t to binary data
            let acl_data = if acl == 1 as acl_t {
                vec![1] // Dummy data
            } else {
                Vec::new()
            };

            let request = AclSetFileRequest {
                path: c_path.to_bytes().to_vec(),
                acl_type,
                acl_data,
            };

            match send_request(Request::AclSetFile((b"1".to_vec(), request)), |response| match response {
                Response::AclSetFile(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(path, acl_type, acl);
                }
            }
        }
    }

    /// Interposed acl_get_fd function
    stackable_hooks::hook! {
        unsafe fn acl_get_fd(fd: c_int, acl_type: acl_type_t) -> acl_t => my_acl_get_fd {
            log_message(&format!("interposing acl_get_fd({}, {})", fd, acl_type));

            let request = AclGetFdRequest {
                handle_id: fd as u64,
                acl_type,
            };

            match send_request(Request::AclGetFd((b"1".to_vec(), request)), |response| match response {
                Response::AclGetFd(resp) => Some(resp.acl_data),
                _ => None,
            }) {
                Ok(acl_data) => {
                    // Convert binary ACL data back to acl_t
                    if !acl_data.is_empty() {
                        1 as acl_t
                    } else {
                        std::ptr::null_mut()
                    }
                }
                Err(_) => {
                    return stackable_hooks::call_next!(fd, acl_type);
                }
            }
        }
    }

    /// Interposed acl_set_fd function
    stackable_hooks::hook! {
        unsafe fn acl_set_fd(fd: c_int, acl_type: acl_type_t, acl: acl_t) -> c_int => my_acl_set_fd {
            if acl.is_null() {
                return -1;
            }

            log_message(&format!("interposing acl_set_fd({}, {}, {:p})", fd, acl_type, acl));

            // Convert acl_t to binary data
            let acl_data = if acl == 1 as acl_t {
                vec![1] // Dummy data
            } else {
                Vec::new()
            };

            let request = AclSetFdRequest {
                handle_id: fd as u64,
                acl_type,
                acl_data,
            };

            match send_request(Request::AclSetFd((b"1".to_vec(), request)), |response| match response {
                Response::AclSetFd(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(fd, acl_type, acl);
                }
            }
        }
    }

    /// Interposed acl_delete_def_file function
    stackable_hooks::hook! {
        unsafe fn acl_delete_def_file(path: *const c_char) -> c_int => my_acl_delete_def_file {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing acl_delete_def_file({})",
                c_path.to_string_lossy()));

            let request = AclDeleteDefFileRequest {
                path: c_path.to_bytes().to_vec(),
            };

            match send_request(Request::AclDeleteDefFile((b"1".to_vec(), request)), |response| match response {
                Response::AclDeleteDefFile(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(path);
                }
            }
        }
    }

    /// Interposed chflags function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn chflags(path: *const c_char, flags: libc::c_uint) -> c_int => my_chflags {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing chflags({}, {:#x})",
                c_path.to_string_lossy(), flags));

            let request = ChflagsRequest {
                path: c_path.to_bytes().to_vec(),
                flags,
            };

            match send_request(Request::Chflags((b"1".to_vec(), request)), |response| match response {
                Response::Chflags(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(path, flags);
                }
            }
        }
    }

    /// Interposed lchflags function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn lchflags(path: *const c_char, flags: libc::c_uint) -> c_int => my_lchflags {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing lchflags({}, {:#x})",
                c_path.to_string_lossy(), flags));

            let request = LchflagsRequest {
                path: c_path.to_bytes().to_vec(),
                flags,
            };

            match send_request(Request::Lchflags((b"1".to_vec(), request)), |response| match response {
                Response::Lchflags(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(path, flags);
                }
            }
        }
    }

    /// Interposed fchflags function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn fchflags(fd: c_int, flags: libc::c_uint) -> c_int => my_fchflags {
            log_message(&format!("interposing fchflags({}, {:#x})", fd, flags));

            let request = FchflagsRequest {
                handle_id: fd as u64,
                flags,
            };

            match send_request(Request::Fchflags((b"1".to_vec(), request)), |response| match response {
                Response::Fchflags(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(fd, flags);
                }
            }
        }
    }

    /// Interposed getattrlist function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn getattrlist(path: *const c_char, attr_list: *mut attrlist, attr_buf: *mut c_void, attr_buf_size: size_t, options: u_long) -> c_int => my_getattrlist {
            if path.is_null() || attr_list.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing getattrlist({}, attr_list={:p}, attr_buf={:p}, size={}, options={:#x})",
                c_path.to_string_lossy(), attr_list, attr_buf, attr_buf_size, options));

            let absolute_path = absolutize_path_for_daemon(c_path);
            let absolute = PathBuf::from(&absolute_path);
            if is_agentharborfs_native_metadata_or_system_path(&absolute) {
                log_message("getattrlist: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(path, attr_list, attr_buf, attr_buf_size, options);
            }

            // For now, serialize the attrlist structure as binary data
            let attr_list_data = unsafe {
                std::slice::from_raw_parts(attr_list as *const u8, std::mem::size_of::<attrlist>())
            }.to_vec();

            let request = GetattrlistRequest {
                path: absolute_path.into_bytes(),
                attr_list: attr_list_data,
                options: options as u32,
            };

            match send_request(Request::Getattrlist((b"1".to_vec(), request)), |response| match response {
                Response::Getattrlist(resp) => Some(resp.attr_data),
                _ => None,
            }) {
                Ok(attr_data) => {
                    // Copy the result data back to the caller's buffer
                    if !attr_buf.is_null() && attr_buf_size > 0 && attr_data.len() <= attr_buf_size {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                attr_data.as_ptr(),
                                attr_buf as *mut u8,
                                attr_data.len()
                            );
                        }
                        attr_data.len() as c_int
                    } else if attr_buf_size == 0 {
                        // Size query - return the required size
                        attr_data.len() as c_int
                    } else {
                        -1 // Buffer too small or invalid
                    }
                }
                Err(_) => {
                    return stackable_hooks::call_next!(path, attr_list, attr_buf, attr_buf_size, options);
                }
            }
        }
    }

    /// Interposed setattrlist function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn setattrlist(path: *const c_char, attr_list: *mut attrlist, attr_buf: *mut c_void, attr_buf_size: size_t, options: u_long) -> c_int => my_setattrlist {
            if path.is_null() || attr_list.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing setattrlist({}, attr_list={:p}, attr_buf={:p}, size={}, options={:#x})",
                c_path.to_string_lossy(), attr_list, attr_buf, attr_buf_size, options));

            let absolute_path = absolutize_path_for_daemon(c_path);
            let absolute = PathBuf::from(&absolute_path);
            if is_agentharborfs_native_metadata_or_system_path(&absolute) {
                log_message("setattrlist: passthrough path routed to native syscall");
                return stackable_hooks::call_next!(path, attr_list, attr_buf, attr_buf_size, options);
            }

            // Serialize the attrlist structure
            let attr_list_data = unsafe {
                std::slice::from_raw_parts(attr_list as *const u8, std::mem::size_of::<attrlist>())
            }.to_vec();

            // Serialize the attribute buffer data
            let attr_data = if !attr_buf.is_null() && attr_buf_size > 0 {
                unsafe {
                    std::slice::from_raw_parts(attr_buf as *const u8, attr_buf_size)
                }.to_vec()
            } else {
                Vec::new()
            };

            let request = SetattrlistRequest {
                path: absolute_path.into_bytes(),
                attr_list: attr_list_data,
                attr_data,
                options: options as u32,
            };

            match send_request(Request::Setattrlist((b"1".to_vec(), request)), |response| match response {
                Response::Setattrlist(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(_) => {
                    return stackable_hooks::call_next!(path, attr_list, attr_buf, attr_buf_size, options);
                }
            }
        }
    }

    /// Interposed getattrlistbulk function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn getattrlistbulk(dirfd: c_int, attr_list: *mut attrlist, attr_buf: *mut c_void, attr_buf_size: size_t, options: u_int64_t) -> c_int => my_getattrlistbulk {
            if attr_list.is_null() {
                return -1;
            }

            log_message(&format!("interposing getattrlistbulk({}, attr_list={:p}, attr_buf={:p}, size={}, options={:#x})",
                dirfd, attr_list, attr_buf, attr_buf_size, options));

            // Serialize the attrlist structure
            let attr_list_data = unsafe {
                std::slice::from_raw_parts(attr_list as *const u8, std::mem::size_of::<attrlist>())
            }.to_vec();

            let request = GetattrlistbulkRequest {
                fd: dirfd as u32,
                attr_list: attr_list_data,
                options: options as u32,
            };

            match send_request(Request::Getattrlistbulk((b"1".to_vec(), request)), |response| match response {
                Response::Getattrlistbulk(resp) => Some(resp.entries),
                _ => None,
            }) {
                Ok(entries) => {
                    // For bulk operations, we need to pack multiple entries into the buffer
                    // This is a simplified implementation
                    if entries.is_empty() {
                        0 // No more entries
                    } else {
                        // Copy first entry as an example
                        if let Some(first_entry) = entries.first() {
                            if !attr_buf.is_null() && attr_buf_size >= first_entry.len() {
                                unsafe {
                                    std::ptr::copy_nonoverlapping(
                                        first_entry.as_ptr(),
                                        attr_buf as *mut u8,
                                        first_entry.len()
                                    );
                                }
                                1 // One entry returned
                            } else {
                                -1 // Buffer too small
                            }
                        } else {
                            0
                        }
                    }
                }
                Err(_) => {
                    return stackable_hooks::call_next!(dirfd, attr_list, attr_buf, attr_buf_size, options);
                }
            }
        }
    }

    /// Interposed copyfile function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn copyfile(from: *const c_char, to: *const c_char, state: copyfile_state_t, flags: copyfile_flags_t) -> c_int => my_copyfile {
            if from.is_null() || to.is_null() {
                return -1;
            }

            let c_from = unsafe { CStr::from_ptr(from) };
            let c_to = unsafe { CStr::from_ptr(to) };

            log_message(&format!("interposing copyfile({}, {}, state={:p}, flags={:#x})",
                c_from.to_string_lossy(), c_to.to_string_lossy(), state, flags));

            if !is_socket_configured() {
                return stackable_hooks::call_next!(from, to, state, flags);
            }

            match unsafe { copy_path_contents_via_daemon(c_from, c_to) } {
                Ok(()) => 0,
                Err(errno) => {
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    /// Interposed fcopyfile function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn fcopyfile(from_fd: c_int, to_fd: c_int, state: copyfile_state_t, flags: copyfile_flags_t) -> c_int => my_fcopyfile {
            log_message(&format!("interposing fcopyfile({}, {}, state={:p}, flags={:#x})",
                from_fd, to_fd, state, flags));

            if !is_socket_configured() {
                return stackable_hooks::call_next!(from_fd, to_fd, state, flags);
            }

            match unsafe { copy_fd_contents_preserving_offsets(from_fd, to_fd) } {
                Ok(()) => 0,
                Err(errno) => {
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    /// Interposed clonefile function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn clonefile(from: *const c_char, to: *const c_char, flags: c_int) -> c_int => my_clonefile {
            if from.is_null() || to.is_null() {
                return -1;
            }

            let c_from = unsafe { CStr::from_ptr(from) };
            let c_to = unsafe { CStr::from_ptr(to) };

            log_message(&format!("interposing clonefile({}, {}, flags={})",
                c_from.to_string_lossy(), c_to.to_string_lossy(), flags));

            if !is_socket_configured() {
                return stackable_hooks::call_next!(from, to, flags);
            }

            match unsafe { copy_path_contents_via_daemon(c_from, c_to) } {
                Ok(()) => 0,
                Err(errno) => {
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    unsafe fn copy_fd_contents_preserving_offsets(
        src_fd: c_int,
        dst_fd: c_int,
    ) -> Result<(), c_int> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(src_fd, &mut st) } != 0 {
            return Err(unsafe { get_errno() });
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(libc::EINVAL);
        }

        let mut offset: libc::off_t = 0;
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            let nread = unsafe {
                libc::pread(
                    src_fd,
                    buffer.as_mut_ptr().cast::<c_void>(),
                    buffer.len(),
                    offset,
                )
            };
            if nread < 0 {
                let errno = unsafe { get_errno() };
                if errno == libc::EINTR {
                    continue;
                }
                return Err(errno);
            }
            if nread == 0 {
                break;
            }

            let mut written = 0;
            while written < nread {
                let nwritten = unsafe {
                    libc::pwrite(
                        dst_fd,
                        buffer[written as usize..nread as usize].as_ptr().cast::<c_void>(),
                        (nread - written) as usize,
                        offset + written as libc::off_t,
                    )
                };
                if nwritten < 0 {
                    let errno = unsafe { get_errno() };
                    if errno == libc::EINTR {
                        continue;
                    }
                    return Err(errno);
                }
                written += nwritten;
            }
            offset += nread as libc::off_t;
        }

        if unsafe { libc::ftruncate(dst_fd, st.st_size) } != 0 {
            return Err(unsafe { get_errno() });
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    unsafe fn copy_path_contents_via_daemon(src: &CStr, dst: &CStr) -> Result<(), c_int> {
        let src_abs = absolutize_path_for_daemon(src);
        let dst_abs = absolutize_path_for_daemon(dst);
        let src_cstring = CString::new(src_abs.as_bytes()).map_err(|_| libc::EINVAL)?;
        let dst_cstring = CString::new(dst_abs.as_bytes()).map_err(|_| libc::EINVAL)?;

        let src_fd = unsafe { do_open_via_daemon(src_cstring.as_ptr(), libc::O_RDONLY, 0, || -1) };
        if src_fd < 0 {
            return Err(unsafe { get_errno() });
        }

        let dst_fd = unsafe {
            do_open_via_daemon(
                dst_cstring.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                0o666,
                || -1,
            )
        };
        if dst_fd < 0 {
            let errno = unsafe { get_errno() };
            close_daemon_fd(src_fd);
            return Err(errno);
        }

        let result = unsafe { copy_fd_contents_preserving_offsets(src_fd, dst_fd) };
        close_daemon_fd(dst_fd);
        close_daemon_fd(src_fd);
        result
    }

    /// Interposed fclonefileat function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn fclonefileat(from_fd: c_int, to_fd: c_int, to: *const c_char, flags: c_int) -> c_int => my_fclonefileat {
            if to.is_null() {
                return -1;
            }

            let c_to = unsafe { CStr::from_ptr(to) };

            log_message(&format!("interposing fclonefileat({}, {}, {}, flags={})",
                from_fd, to_fd, c_to.to_string_lossy(), flags));

            if !is_socket_configured() {
                return stackable_hooks::call_next!(from_fd, to_fd, to, flags);
            }

            let dst_path = resolve_at_path(to_fd, c_to);
            let Ok(dst_cstring) = CString::new(dst_path.as_os_str().as_encoded_bytes()) else {
                unsafe { set_errno(libc::EINVAL) };
                return -1;
            };
            let dst_fd = unsafe {
                do_open_via_daemon(
                    dst_cstring.as_ptr(),
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
                    0o666,
                    || -1,
                )
            };
            if dst_fd < 0 {
                return -1;
            }

            let copy_result = unsafe { copy_fd_contents_preserving_offsets(from_fd, dst_fd) };
            let saved_errno = unsafe { get_errno() };
            close_daemon_fd(dst_fd);
            unsafe { set_errno(saved_errno) };

            match copy_result {
                Ok(()) => 0,
                Err(errno) => {
                    unsafe { set_errno(errno) };
                    -1
                }
            }
        }
    }

    /// Interposed FSEventStreamCreate function - translate overlay paths to backstore paths
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn FSEventStreamCreate(allocator: CFAllocatorRef, callback: FSEventStreamCallback, context: *const FSEventStreamContext, paths_to_watch: CFArrayRef, since_when: FSEventStreamEventFlags, latency: CFTimeInterval, flags: FSEventStreamEventFlags) -> FSEventStreamRef => my_fsevent_stream_create {
            log_message(&format!("interposing FSEventStreamCreate(since_when={}, latency={}, flags={:#x})",
                since_when, latency, flags));

            // Generate a unique stream ID
            let stream_id = FSEVENTS_STREAM_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

            // Store the original callback information
            let callback_info = FSEventsCallbackInfo {
                original_callback: callback,
                original_context: context as usize,
                stream_id,
            };

            // For in-memory AgentHarborFS, we don't need path translation since there are no physical paths
            // Just create the stream with original paths and register it with the daemon
            let stream_ref = stackable_hooks::call_next!(allocator, fsevents_replacement_callback, context, paths_to_watch, since_when, latency, flags);

            // Store the callback information keyed by stream reference
            if !stream_ref.is_null() {
                let mut callbacks = FSEVENTS_CALLBACKS.lock().unwrap();
                callbacks.insert(stream_ref as usize, callback_info);
                log_message(&format!("FSEvents: stored callback info for stream {:p}", stream_ref));

                // Register the FSEvents stream with the daemon
                // Extract the root paths from the CFArray
                let mut root_paths = Vec::new();
                if !paths_to_watch.is_null() {
                    // Get the count of paths in the array
                    let count = unsafe { CFArrayGetCount(paths_to_watch) };
                    for i in 0..count {
                        // Get each path string from the array
                        let cf_path = unsafe { CFArrayGetValueAtIndex(paths_to_watch, i) as CFStringRef };
                        if !cf_path.is_null() {
                            // Convert CFString to Rust String
                            let path_str = unsafe {
                                let c_str = CFStringGetCStringPtr(cf_path, KCFSTRINGENCODING_UTF8);
                                if !c_str.is_null() {
                                    std::ffi::CStr::from_ptr(c_str).to_string_lossy().into_owned()
                                } else {
                                    // Fallback: try to get the string as bytes
                                    let length = CFStringGetLength(cf_path);
                                    let mut buffer = vec![0u8; (length * 4) as usize]; // UTF-8 worst case
                                    let success = CFStringGetCString(cf_path, buffer.as_mut_ptr() as *mut c_char, buffer.len() as CFIndex, KCFSTRINGENCODING_UTF8);
                                    if success {
                                        let c_str = std::ffi::CStr::from_ptr(buffer.as_ptr() as *const c_char);
                                        c_str.to_string_lossy().into_owned()
                                    } else {
                                        log_message(&format!("Failed to convert CFString to Rust string for path at index {}", i));
                                        continue;
                                    }
                                }
                            };
                            root_paths.push(path_str.into_bytes());
                        }
                    }
                }

                let register_req = WatchRegisterFSEventsRequest {
                    pid: std::process::id(),
                    stream_id,
                    root_paths,
                    flags,
                    latency: (latency * 1_000_000_000.0) as u64, // Convert seconds to nanoseconds
                };

                match send_request(Request::WatchRegisterFSEvents((b"1".to_vec(), register_req)), |response| match response {
                    Response::WatchRegisterFSEvents(_) => Some(()),
                    _ => None,
                }) {
                    Ok(_) => log_message(&format!("FSEvents: registered stream {} with daemon", stream_id)),
                    Err(e) => log_message(&format!("FSEvents: failed to register stream {} with daemon: {}", stream_id, e)),
                }
            }

            stream_ref
        }
    }

    /// Interposed FSEventStreamCreateRelativeToDevice function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn FSEventStreamCreateRelativeToDevice(allocator: CFAllocatorRef, callback: FSEventStreamCallback, context: *const FSEventStreamContext, device_to_watch: dev_t, paths_to_watch_relative_to_device: CFArrayRef, since_when: FSEventStreamEventFlags, latency: CFTimeInterval, flags: FSEventStreamEventFlags) -> FSEventStreamRef => my_fsevent_stream_create_relative_to_device {
            log_message(&format!("interposing FSEventStreamCreateRelativeToDevice(device={}, since_when={}, latency={}, flags={:#x})",
                device_to_watch, since_when, latency, flags));

            // Generate a unique stream ID
            let stream_id = FSEVENTS_STREAM_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

            // Store the original callback information
            let callback_info = FSEventsCallbackInfo {
                original_callback: callback,
                original_context: context as usize,
                stream_id,
            };

            // Device-relative paths don't need translation as they're already relative to a device
            // Just log and pass through with wrapped callback
            log_message("FSEventStreamCreateRelativeToDevice: device-relative paths, no translation needed");
            let stream_ref = stackable_hooks::call_next!(allocator, fsevents_replacement_callback, context, device_to_watch, paths_to_watch_relative_to_device, since_when, latency, flags);

            // Store the callback information keyed by stream reference
            if !stream_ref.is_null() {
                let mut callbacks = FSEVENTS_CALLBACKS.lock().unwrap();
                callbacks.insert(stream_ref as usize, callback_info);
                log_message(&format!("FSEvents: stored callback info for device-relative stream {:p}", stream_ref));

                // Register the FSEvents stream with the daemon
                let register_req = WatchRegisterFSEventsRequest {
                    pid: std::process::id(),
                    stream_id,
                    root_paths: vec![], // Device-relative, no paths to register
                    flags,
                    latency: (latency * 1_000_000_000.0) as u64, // Convert seconds to nanoseconds
                };

                match send_request(Request::WatchRegisterFSEvents((b"1".to_vec(), register_req)), |response| match response {
                    Response::WatchRegisterFSEvents(_) => Some(()),
                    _ => None,
                }) {
                    Ok(_) => log_message(&format!("FSEvents: registered device-relative stream {} with daemon", stream_id)),
                    Err(e) => log_message(&format!("FSEvents: failed to register device-relative stream {} with daemon: {}", stream_id, e)),
                }
            }

            stream_ref
        }
    }

    /// Interposed FSEventStreamScheduleWithRunLoop function
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn FSEventStreamScheduleWithRunLoop(stream_ref: FSEventStreamRef, run_loop: CFRunLoopRef, run_loop_mode: CFStringRef) -> () => my_fsevent_stream_schedule_with_run_loop {
            log_message(&format!("interposing FSEventStreamScheduleWithRunLoop for stream {:p}", stream_ref));

            // Create the message port if this is the first scheduling
            if let Err(e) = create_fsevents_message_port() {
                log_message(&format!("Failed to create FSEvents message port: {}", e));
            }

            // Add the message port source to this run loop/mode
            if let Err(e) = add_port_to_run_loop(run_loop, run_loop_mode) {
                log_message(&format!("Failed to add message port to run loop: {}", e));
            }

            // Call the original function
            stackable_hooks::call_next!(stream_ref, run_loop, run_loop_mode);
        }
    }

    /// Interposed FSEventStreamStop function - clean up callback information
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn FSEventStreamStop(stream_ref: FSEventStreamRef) -> () => my_fsevent_stream_stop {
            log_message(&format!("interposing FSEventStreamStop for stream {:p}", stream_ref));

            // Call the original function first
            stackable_hooks::call_next!(stream_ref);

            // Clean up our stored callback information
            let mut callbacks = FSEVENTS_CALLBACKS.lock().unwrap();
            callbacks.remove(&(stream_ref as usize));
            log_message(&format!("FSEvents: cleaned up callback info for stopped stream {:p}", stream_ref));
        }
    }

    /// Interposed FSEventStreamInvalidate function - clean up callback information
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn FSEventStreamInvalidate(stream_ref: FSEventStreamRef) -> () => my_fsevent_stream_invalidate {
            log_message(&format!("interposing FSEventStreamInvalidate for stream {:p}", stream_ref));

            // Call the original function first
            stackable_hooks::call_next!(stream_ref);

            // Clean up our stored callback information
            let mut callbacks = FSEVENTS_CALLBACKS.lock().unwrap();
            callbacks.remove(&(stream_ref as usize));
            log_message(&format!("FSEvents: cleaned up callback info for invalidated stream {:p}", stream_ref));
        }
    }

    /// Interposed kevent function - filter and inject vnode events based on AgentHarborFS state
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn kevent(kq: c_int, changelist: *const KeventStruct, nchanges: c_int, eventlist: *mut KeventStruct, nevents: c_int, timeout: *const libc::timespec) -> c_int => my_kevent {
            log_message(&format!("interposing kevent(kq={}, nchanges={}, nevents={})",
                kq, nchanges, nevents));

            // Collision hygiene: Check changelist for EVFILT_USER events that might collide with our doorbell
            if nchanges > 0 && !changelist.is_null() {
                let doorbell_idents = DOORBELL_IDENTS.lock().unwrap();
                let current_doorbell_ident = doorbell_idents.get(&kq).copied().unwrap_or(0);
                if current_doorbell_ident != 0 {
                    for i in 0..nchanges {
                        let change = &*changelist.offset(i as isize);
                        if change.filter == EVFILT_USER && (change.flags & EV_ADD) != 0 {
                            let requested_ident = change.ident;
                            if requested_ident >= 0xAFFE00000000usize && requested_ident as u64 == current_doorbell_ident {
                                log_message(&format!("Detected doorbell collision: app trying to register ident {:#x} which conflicts with our doorbell", requested_ident));

                                // Delete the current doorbell
                                let delete_kev = libc::kevent {
                                    ident: current_doorbell_ident as usize,
                                    filter: EVFILT_USER,
                                    flags: EV_DELETE,
                                    fflags: 0,
                                    data: 0,
                                    udata: std::ptr::null_mut(),
                                };
                                let delete_result = stackable_hooks::call_next!(kq, &delete_kev as *const _, 1, std::ptr::null_mut(), 0, std::ptr::null());
                                if delete_result == -1 {
                                    log_message(&format!("Failed to delete old doorbell ident {:#x}: {}", current_doorbell_ident, std::io::Error::last_os_error()));
                                }

                                // Allocate new doorbell ident
                                let new_doorbell_ident = generate_doorbell_ident();

                                // Register new doorbell
                                let add_kev = libc::kevent {
                                    ident: new_doorbell_ident as usize,
                                    filter: EVFILT_USER,
                                    flags: EV_ADD | EV_ENABLE | EV_CLEAR,
                                    fflags: 0,
                                    data: 0,
                                    udata: std::ptr::null_mut(),
                                };
                                let add_result = stackable_hooks::call_next!(kq, &add_kev as *const _, 1, std::ptr::null_mut(), 0, std::ptr::null());
                                if add_result == -1 {
                                    log_message(&format!("Failed to register new doorbell ident {:#x}: {}", new_doorbell_ident, std::io::Error::last_os_error()));
                                } else {
                                    // Update the doorbell ident for this kqueue
                                    drop(doorbell_idents);
                                    DOORBELL_IDENTS.lock().unwrap().insert(kq, new_doorbell_ident);

                                    // Notify daemon about the ident change
                                    let pid = std::process::id();
                                    let update_request = Request::update_doorbell_ident(pid, current_doorbell_ident, new_doorbell_ident);
                                    if let Err(e) = send_request(update_request, |_| Some(())) {
                                        log_message(&format!("Failed to notify daemon about doorbell ident change: {}", e));
                                    } else {
                                        log_message(&format!("Notified daemon: doorbell ident changed from {:#x} to {:#x}", current_doorbell_ident, new_doorbell_ident));
                                    }
                                }
                                break; // Only handle one collision per call
                            }
                        }
                    }
                }
            }

            // Update watcher table based on changelist (track EVFILT_VNODE registrations)
            if nchanges > 0 && !changelist.is_null() {
                let mut watcher_table = WATCHER_TABLE.lock().unwrap();
                for i in 0..nchanges {
                    let change = &*changelist.offset(i as isize);
                    if change.filter == EVFILT_VNODE && (change.flags & (EV_ADD | EV_DELETE)) != 0 {
                        let key = (kq, change.ident as u32);
                        let ident = change.ident;
                        let flags = change.flags;
                        let fflags = change.fflags;
                        if (flags & EV_DELETE) != 0 {
                            watcher_table.remove(&key);
                            log_message(&format!("Removed vnode watcher: kq={}, fd={}", kq, ident));
                        } else if (flags & EV_ADD) != 0 {
                            watcher_table.insert(key, fflags);
                            log_message(&format!("Added vnode watcher: kq={}, fd={}, fflags={:#x}", kq, ident, fflags));
                        }
                    }
                }
            }

            // Call the real kevent system call to get pending events
            let result = stackable_hooks::call_next!(kq, changelist, nchanges, eventlist, nevents, timeout);

            if result > 0 && !eventlist.is_null() {
                log_message(&format!("kevent returned {} events, checking for doorbell", result));

                // Check if we received our doorbell event
                let mut has_doorbell = false;
                let doorbell_idents = DOORBELL_IDENTS.lock().unwrap();
                let current_doorbell_ident = doorbell_idents.get(&kq).copied().unwrap_or(0);

                for i in 0..result {
                    let event = &*eventlist.offset(i as isize);
                    if event.filter == EVFILT_USER && event.ident == current_doorbell_ident as usize {
                        has_doorbell = true;
                        log_message("Received doorbell event, requesting pending events");
                        break;
                    }
                }

                // If we got a doorbell, request pending events from daemon
                let mut synthesized_events = Vec::new();
                if has_doorbell {
                    synthesized_events = request_pending_events(kq);
                }

                // Inject synthesized events into the result
                if !synthesized_events.is_empty() {
                    log_message(&format!("Injecting {} synthesized events", synthesized_events.len()));

                    // For now, append to the end if there's space
                    // In a full implementation, we'd need to merge properly
                    let available_space = nevents as usize - result as usize;
                    let events_to_inject = synthesized_events.len().min(available_space);

                    for (i, synthesized) in synthesized_events.iter().enumerate().take(events_to_inject) {
                        let target_idx = (result as usize + i) as isize;

                        // Convert SynthesizedKevent to libc::kevent
                        let injected_event = libc::kevent {
                            ident: synthesized.ident as usize, // Convert u64 to usize for libc
                            filter: synthesized.filter as i16, // Convert u16 back to i16 for libc
                            flags: synthesized.flags,
                            fflags: synthesized.fflags,
                            data: synthesized.data as isize, // Convert u64 to isize for libc
                            udata: synthesized.udata as *mut libc::c_void, // Convert u64 to pointer
                        };

                        // Copy to eventlist
                        *eventlist.offset(target_idx) = injected_event;
                    }

                    log_message(&format!("Injected {} events, new total: {}", events_to_inject, result as usize + events_to_inject));
                    return (result as usize + events_to_inject) as c_int;
                }
            }

            result
        }
    }

    /// Interposed kqueue function - setup doorbell channel to daemon
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn kqueue() -> c_int => my_kqueue {
            log_message("interposing kqueue() - setting up doorbell channel");

            // Call the real kqueue system call first
            let kq_fd = stackable_hooks::call_next!();

            if kq_fd == -1 {
                log_message("kqueue() failed");
                return kq_fd;
            }

            // Generate a unique doorbell ident for this kqueue
            let doorbell_ident = generate_doorbell_ident();
            log_message(&format!("kqueue doorbell: fd={}, ident={:#x}", kq_fd, doorbell_ident));

            // Register the doorbell EVFILT_USER event on this kqueue
            let kev = libc::kevent {
                ident: doorbell_ident as usize,
                filter: EVFILT_USER,
                flags: EV_ADD | EV_ENABLE | EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };

            let result = stackable_hooks::call_real!(kevent, kq_fd, &kev as *const _, 1, std::ptr::null_mut(), 0, std::ptr::null());
            if result == -1 {
                log_message(&format!("failed to register doorbell on kqueue fd {}", kq_fd));
                // Continue anyway - the kqueue is still valid
            } else {
                // Store the doorbell ident for this kqueue
                DOORBELL_IDENTS.lock().unwrap().insert(kq_fd, doorbell_ident);
                log_message(&format!("registered doorbell ident {:#x} for kqueue fd {}", doorbell_ident, kq_fd));
            }

            // Track this fd as a kqueue
            KQUEUE_FDS.lock().unwrap().insert(kq_fd);

            // Send WatchDoorbell message to daemon with kqueue FD via SCM_RIGHTS
            let pid = std::process::id();
            let request = Request::watch_doorbell(pid, kq_fd as u32, doorbell_ident);

            // Send the request with FD passing
            if let Err(e) = send_request_with_fd(request, kq_fd) {
                log_message(&format!("failed to send WatchDoorbell to daemon: {}", e));
                // Continue anyway - the app can still use kqueue normally
            } else {
                log_message(&format!("sent WatchDoorbell to daemon: pid={}, kq_fd={}, doorbell_ident={:#x}",
                    pid, kq_fd, doorbell_ident));
            }

            kq_fd
        }
    }

    /// Send a request to daemon with FD passing via SCM_RIGHTS
    #[cfg(target_os = "macos")]
    fn send_request_with_fd(request: Request, fd_to_send: c_int) -> Result<(), String> {
        use std::os::unix::io::AsRawFd;

        let stream_arc = {
            let stream_guard = STREAM.lock().unwrap();
            match stream_guard.as_ref() {
                Some(arc) => Arc::clone(arc),
                None => return Err("not connected to AgentHarborFS control socket".to_string()),
            }
        };

        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        // Prepare message with ancillary data for FD passing
        let len_bytes = ssz_len.to_le_bytes();
        let mut iov = iovec {
            iov_base: len_bytes.as_ptr() as *mut c_void,
            iov_len: 4,
        };

        let mut msg = msghdr {
            msg_name: std::ptr::null_mut(),
            msg_namelen: 0,
            msg_iov: &mut iov,
            msg_iovlen: 1,
            msg_control: std::ptr::null_mut(),
            msg_controllen: 0,
            msg_flags: 0,
        };

        unsafe {
            // Allocate space for ancillary data
            let cmsg_space = CMSG_SPACE(std::mem::size_of::<c_int>() as c_uint) as usize;
            let mut cmsg_buf = vec![0u8; cmsg_space];
            msg.msg_control = cmsg_buf.as_mut_ptr() as *mut c_void;
            msg.msg_controllen = cmsg_buf.len() as u32;

            let cmsg = CMSG_FIRSTHDR(&msg);
            if !cmsg.is_null() {
                (*cmsg).cmsg_level = SOL_SOCKET;
                (*cmsg).cmsg_type = SCM_RIGHTS;
                (*cmsg).cmsg_len = CMSG_LEN(std::mem::size_of::<c_int>() as c_uint);
                *(CMSG_DATA(cmsg) as *mut c_int) = fd_to_send;
                msg.msg_controllen = (*cmsg).cmsg_len;
            }

            // Hold the stream lock for the entire send+receive cycle to prevent
            // interleaving with concurrent send_request calls.
            let mut stream_guard = stream_arc.lock().unwrap();

            // Send the message with ancillary data (length + FD via SCM_RIGHTS)
            let stream_fd = stream_guard.as_raw_fd();
            let send_result = libc::sendmsg(stream_fd, &msg as *const _, 0);

            if send_result == -1 {
                return Err(format!(
                    "sendmsg failed: {}",
                    std::io::Error::last_os_error()
                ));
            }

            // Send the SSZ payload
            stream_guard
                .write_all(&ssz_bytes)
                .map_err(|e| format!("write SSZ payload: {}", e))?;

            // Read and validate the response to keep the protocol in sync.
            let mut len_buf = [0u8; 4];
            read_exact_with_timeout(&mut stream_guard, &mut len_buf, Duration::from_millis(500))
                .map_err(|e| format!("read response length failed: {}", e))?;

            let msg_len = u32::from_le_bytes(len_buf) as usize;
            let mut msg_buf = vec![0u8; msg_len];

            read_exact_with_timeout(&mut stream_guard, &mut msg_buf, Duration::from_millis(1000))
                .map_err(|e| format!("read response failed: {}", e))?;

            match decode_ssz::<Response>(&msg_buf) {
                Ok(Response::WatchDoorbell(_)) => Ok(()),
                Ok(_) => Err("unexpected response type for WatchDoorbell".to_string()),
                Err(e) => Err(format!("decode response failed: {}", e)),
            }
        }
    }

    /// Request pending synthesized events from the daemon for a specific kqueue
    #[cfg(target_os = "macos")]
    fn request_pending_events(kq_fd: c_int) -> Vec<SynthesizedKevent> {
        let pid = std::process::id();

        // Create the request
        let request = Request::watch_drain_events(pid, kq_fd as u32, 64); // Request up to 64 events

        // Send request and get response
        match send_request(request, |response| match response {
            Response::WatchDrainEvents(resp) => Some(resp.events),
            _ => None,
        }) {
            Ok(events) => {
                log_message(&format!(
                    "Received {} pending events from daemon",
                    events.len()
                ));
                events
            }
            Err(e) => {
                log_message(&format!("Failed to request pending events: {}", e));
                Vec::new()
            }
        }
    }

    /// Interposed kevent64 function (64-bit variant)
    #[cfg(target_os = "macos")]
    stackable_hooks::hook! {
        unsafe fn kevent64(kq: c_int, changelist: *const KeventStruct, nchanges: c_int, eventlist: *mut KeventStruct, nevents: c_int, flags: c_uint, timeout: *const libc::timespec) -> c_int => my_kevent64 {
            log_message(&format!("interposing kevent64(kq={}, nchanges={}, nevents={}, flags={:#x})",
                kq, nchanges, nevents, flags));

            // Call the real kevent64 system call
            let result = stackable_hooks::call_next!(kq, changelist, nchanges, eventlist, nevents, flags, timeout);

            if result > 0 && !eventlist.is_null() {
                log_message(&format!("kevent64 returned {} events, filtering EVFILT_VNODE events", result));

                // Same filtering logic as kevent (TODO: implement when ready)
                let mut vnode_events = 0;
                for i in 0..result {
                    let event = &*eventlist.offset(i as isize);
                    if event.filter == EVFILT_VNODE {
                        vnode_events += 1;
                    }
                }

                log_message(&format!("kevent64: found {} EVFILT_VNODE events (filtering/injection not yet implemented)",
                    vnode_events));
            }

            result
        }
    }
}
