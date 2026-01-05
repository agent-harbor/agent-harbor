// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(non_snake_case)] // Allow FFI/macOS symbol-style names for interposed functions
#![allow(clippy::too_many_arguments)] // Many interposed libc symbols exceed clippy's arg threshold
#![allow(unused_doc_comments)] // Macro-generated hooks don't retain doc comments

use libc::{c_int, c_void};
use once_cell::sync::{Lazy, OnceCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::RawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_foundation::{base::TCFType, declare_TCFType, impl_TCFType};
use scopeguard::guard;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use stackable_hooks::sip_rewrite::SipRewriteState;

// SSZ imports
use agentfs_client::{AgentFsClient, AllowlistConfig, ClientConfig, ProcessConfig};
use ssz::{Decode, Encode};

// AgentFS proto imports
use agentfs_proto::messages::{
    AclDeleteDefFileRequest, AclGetFdRequest, AclGetFileRequest, AclSetFdRequest,
    AclSetFileRequest, ChflagsRequest, ClonefileRequest, CopyfileRequest, DirEntry,
    FchflagsRequest, FcopyfileRequest, FgetxattrRequest, FlistxattrRequest, FremovexattrRequest,
    FsEventBroadcastRequest, FsetxattrRequest, GetattrlistRequest, GetattrlistbulkRequest,
    GetxattrRequest, LchflagsRequest, ListxattrRequest, RemovexattrRequest, Request, Response,
    SetattrlistRequest, SetxattrRequest, StatData, StatfsData, SynthesizedKevent, TimespecData,
    WatchRegisterFSEventsRequest,
};

// Error codes for interpose forwarding failures
#[allow(dead_code)]
const FORWARDING_UNAVAILABLE: u32 = 1;

// macOS syscall numbers used for direct fallbacks
const SYS_OPEN: libc::c_int = 5;
const SYS_CLOSE: libc::c_int = 6;
const SYS_OPENAT: libc::c_int = 463;
use std::os::unix::net::UnixStream;

// FSEvents type definitions (CoreFoundation types)
type CFAllocatorRef = *mut libc::c_void;
type CFArrayRef = *mut libc::c_void;
type CFTimeInterval = f64;
type FSEventStreamEventFlags = u32;
type FSEventStreamRef = *mut libc::c_void;

// FSEvents flag constants
#[allow(non_upper_case_globals)]
const kFSEventStreamEventFlagItemCreated: FSEventStreamEventFlags = 0x00000100;
#[allow(non_upper_case_globals)]
const kFSEventStreamEventFlagItemRemoved: FSEventStreamEventFlags = 0x00000200;
#[allow(non_upper_case_globals)]
const kFSEventStreamEventFlagItemModified: FSEventStreamEventFlags = 0x00001000;
#[allow(non_upper_case_globals)]
const kFSEventStreamEventFlagItemRenamed: FSEventStreamEventFlags = 0x00000800;
#[allow(non_upper_case_globals, dead_code)]
const kFSEventStreamEventFlagItemIsFile: FSEventStreamEventFlags = 0x00010000;
#[allow(non_upper_case_globals, dead_code)]
const kFSEventStreamEventFlagItemIsDir: FSEventStreamEventFlags = 0x00020000;
type FSEventStreamCallback = extern "C" fn(
    stream_ref: FSEventStreamRef,
    client_callback_info: *mut libc::c_void,
    num_events: libc::size_t,
    event_paths: *mut libc::c_void, // CFArrayRef
    event_flags: *const FSEventStreamEventFlags,
    event_ids: *const u64,
);
#[repr(C)]
struct FSEventStreamContext {
    version: CFIndex,
    info: *mut libc::c_void,
    retain: Option<extern "C" fn(info: *const libc::c_void) -> *const libc::c_void>,
    release: Option<extern "C" fn(info: *const libc::c_void)>,
    copy_description: Option<extern "C" fn(info: *const libc::c_void) -> CFStringRef>,
}
type CFStringRef = *mut libc::c_void;
type CFMessagePortRef = *mut libc::c_void;
type CFRunLoopRef = *mut libc::c_void;
type CFRunLoopSourceRef = *mut libc::c_void;
type CFDataRef = *mut libc::c_void;
type CFIndex = isize;
type SInt32 = i32;
type Boolean = u8;
#[allow(non_camel_case_types)]
type dev_t = u32; // macOS style typedef

// Wrapper types for thread-safe CF objects
#[allow(dead_code)]
struct CFMessagePortWrapper(CFMessagePortRef);
#[allow(dead_code)]
struct CFRunLoopSourceWrapper(CFRunLoopSourceRef);
#[derive(Hash, Eq, PartialEq)]
struct CFRunLoopSourceKey(CFRunLoopRef, CFStringRef);

// RAII wrapper for CFMessagePort with proper invalidation and release
#[inline]
fn cf_message_port_get_type_id() -> usize {
    unsafe { CFMessagePortGetTypeID() as usize }
}

declare_TCFType!(CFMessagePort, CFMessagePortRef);
impl_TCFType!(CFMessagePort, CFMessagePortRef, cf_message_port_get_type_id);

// RAII wrapper for CF objects with release capability (like auto_ptr.release())
struct OwnedCFRef {
    ptr: Option<*mut libc::c_void>,
}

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

impl Drop for OwnedCFRef {
    fn drop(&mut self) {
        if let Some(ptr) = self.ptr {
            unsafe { CFRelease(ptr) };
        }
    }
}

unsafe impl Send for OwnedCFRef {}
unsafe impl Sync for OwnedCFRef {}

// RAII wrapper for CFString
struct OwnedCFString(CFStringRef);

impl OwnedCFString {
    fn new(ptr: CFStringRef) -> Self {
        Self(ptr)
    }

    fn as_cf_string_ref(&self) -> CFStringRef {
        self.0
    }
}

impl Drop for OwnedCFString {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

unsafe impl Send for OwnedCFString {}
unsafe impl Sync for OwnedCFString {}

// Outer wrapper that ensures invalidation happens before CFRelease
struct OwnedMessagePort {
    inner: CFMessagePort,
}

impl OwnedMessagePort {
    fn new(port: CFMessagePortRef) -> Self {
        Self {
            inner: unsafe { CFMessagePort::wrap_under_create_rule(port) },
        }
    }
}

// CF objects are thread-safe according to Apple's documentation
unsafe impl Send for OwnedMessagePort {}
unsafe impl Sync for OwnedMessagePort {}

impl Drop for OwnedMessagePort {
    fn drop(&mut self) {
        unsafe { CFMessagePortInvalidate(self.inner.as_concrete_TypeRef()) };
        // inner drops automatically and calls CFRelease
    }
}

// CF objects are thread-safe according to Apple's documentation
unsafe impl Send for CFMessagePortWrapper {}
unsafe impl Sync for CFMessagePortWrapper {}
unsafe impl Send for CFRunLoopSourceWrapper {}
unsafe impl Sync for CFRunLoopSourceWrapper {}
unsafe impl Send for CFRunLoopSourceKey {}
unsafe impl Sync for CFRunLoopSourceKey {}

// CoreFoundation extern declarations for CFMessagePort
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

const KCFSTRINGENCODING_UTF8: u32 = 0x0800_0100;

type CFMessagePortCallBack = extern "C" fn(
    local: CFMessagePortRef,
    msgid: SInt32,
    data: CFDataRef,
    info: *mut std::ffi::c_void,
) -> CFDataRef;

#[repr(C)]
struct CFMessagePortContext {
    version: CFIndex,
    info: *mut std::ffi::c_void,
    retain: Option<extern "C" fn(info: *const std::ffi::c_void) -> *const std::ffi::c_void>,
    release: Option<extern "C" fn(info: *const std::ffi::c_void)>,
    copy_description: Option<extern "C" fn(info: *const std::ffi::c_void) -> CFStringRef>,
}

// kqueue/kevent types and constants
type KeventStruct = libc::kevent;
const EVFILT_VNODE: i16 = -4; // vnode events
const EVFILT_USER: i16 = -5; // user events
const EV_ADD: u16 = 0x0001; // add event to kq (implies enable)
const EV_DELETE: u16 = 0x0002; // delete event from kq
const EV_ENABLE: u16 = 0x0004; // enable event
const EV_CLEAR: u16 = 0x0020; // disable event after reporting
#[allow(dead_code)]
const NOTE_TRIGGER: u32 = 0x01000000; // trigger the event

/// Wrapper for storing original FSEvents callback information
struct FSEventsCallbackInfo {
    original_callback: FSEventStreamCallback,
    original_context: usize, // Store context as usize to avoid Send/Sync issues
    stream_id: u64,
}

/// Global storage for FSEvents callback information, keyed by stream reference
static FSEVENTS_CALLBACKS: Lazy<Mutex<HashMap<usize, FSEventsCallbackInfo>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Counter for generating unique FSEvents stream IDs
static FSEVENTS_STREAM_ID_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

const LOG_PREFIX: &str = "[agentfs-interpose]";
const ENV_ENABLED: &str = "AGENTFS_INTERPOSE_ENABLED";
const ENV_SOCKET: &str = "AGENTFS_INTERPOSE_SOCKET";
const ENV_ALLOWLIST: &str = "AGENTFS_INTERPOSE_ALLOWLIST";
const ENV_LOG_LEVEL: &str = "AGENTFS_INTERPOSE_LOG";
const ENV_SPAWN_LOG: &str = "AGENTFS_INTERPOSE_SPAWN_LOG";
const ENV_SPAWN_BIND: &str = "AGENTFS_INTERPOSE_SPAWN_BIND";
const ENV_TRACE_COPYFILE: &str = "AGENTFS_INTERPOSE_TRACE_COPYFILE";
const ENV_FAIL_FAST: &str = "AGENTFS_INTERPOSE_FAIL_FAST";
const ENV_BRANCH_ID: &str = "AGENTFS_BRANCH_ID";
const DEFAULT_BANNER: &str = "AgentFS interpose shim loaded";

/// Per-process directory file descriptor mapping
#[derive(Clone, Debug)]
struct DirfdMapping {
    /// Current working directory for AT_FDCWD resolution
    cwd: PathBuf,
    /// File descriptor to path mappings
    fd_paths: HashMap<RawFd, PathBuf>,
}

impl DirfdMapping {
    fn resolve_initial_cwd() -> PathBuf {
        let dot = match CString::new(".") {
            Ok(dot) => dot,
            Err(_) => return PathBuf::from("/"),
        };

        let fd = unsafe { libc::syscall(SYS_OPEN, dot.as_ptr(), libc::O_RDONLY, 0) } as RawFd;
        if fd < 0 {
            return std::env::var_os("PWD")
                .filter(|val| !val.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| PathBuf::from("/"));
        }

        let mut buf = vec![0u8; libc::PATH_MAX as usize];
        let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr() as *mut libc::c_char) };
        unsafe {
            libc::syscall(SYS_CLOSE, fd);
        }
        if rc != 0 {
            return std::env::var_os("PWD")
                .filter(|val| !val.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| PathBuf::from("/"));
        }

        let cstr = unsafe { CStr::from_ptr(buf.as_ptr() as *const libc::c_char) };
        PathBuf::from(cstr.to_string_lossy().as_ref())
    }

    fn new() -> Self {
        Self {
            cwd: Self::resolve_initial_cwd(),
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
        }
    }
}

/// Generate a random doorbell ident for kqueue
fn generate_doorbell_ident() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    // Use current time as randomness source (good enough for this use case)
    // Reserve high bits to avoid collision with app's ident space
    let timestamp =
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u32;
    0xAFFE00000000u64 | (timestamp as u64)
}

/// Translate FSEvents paths from overlay to backstore paths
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
    // 4. Send FSEventsTranslatePaths request to AgentFS
    // 5. Get back translated paths
    // 6. Return them for creating a new CFArray

    // For now, just return empty vec to indicate "no translation needed"
    // but log that we would translate if we could extract the paths
    log_message("FSEvents path translation: CoreFoundation array extraction not implemented yet");
    Ok(Vec::new())
}

/// Replacement FSEvents callback that intercepts and modifies events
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

        // Get any queued AgentFS events for this stream
        let queued_broadcasts = drain_fsevents_broadcasts(callback_info.stream_id);

        if !queued_broadcasts.is_empty() {
            log_message(&format!(
                "FSEvents: injecting {} queued AgentFS events for stream {}",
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

        // TODO: Implement event filtering based on AgentFS overlay state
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
#[allow(dead_code)]
fn queue_fsevents_broadcast(stream_id: u64, broadcast: FsEventBroadcastRequest) {
    let mut queue = FSEVENTS_QUEUE.lock().unwrap();
    queue.entry(stream_id).or_default().push(broadcast);
}

/// Get and clear queued FSEvents broadcasts for a stream
fn drain_fsevents_broadcasts(stream_id: u64) -> Vec<FsEventBroadcastRequest> {
    let mut queue = FSEVENTS_QUEUE.lock().unwrap();
    queue.remove(&stream_id).unwrap_or_default()
}

/// CFMessagePort callback for receiving FSEvents batches from daemon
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
fn fsevents_message_port_callback_impl(
    _local: CFMessagePortRef,
    msgid: SInt32,
    data: CFDataRef,
    _info: *mut c_void,
) -> CFDataRef {
    // We only handle our specific message ID
    const AGENTFS_MSG_FSEVENTS_BATCH: SInt32 = 0x1001;
    if msgid != AGENTFS_MSG_FSEVENTS_BATCH {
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

    *port_guard = Some(OwnedMessagePort::new(port));

    log_message(&format!("Created FSEvents message port: {}", port_name));
    Ok(())
}

fn ensure_fsevents_port_registered() -> Result<(), String> {
    if FSEVENTS_PORT_REGISTERED
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        return Ok(());
    }

    if let Err(err) = send_port_name_to_daemon(&FSEVENTS_PORT_NAME) {
        FSEVENTS_PORT_REGISTERED.store(false, std::sync::atomic::Ordering::SeqCst);
        return Err(err);
    }

    Ok(())
}

/// Send the message port name to the daemon
fn send_port_name_to_daemon(port_name: &str) -> Result<(), String> {
    use agentfs_proto::messages::{Response, WatchRegisterFSEventsPortRequest};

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
    let mapping = {
        let mut global_map = DIRFD_MAPPING.lock().unwrap();
        global_map
            .entry(pid)
            .or_insert_with(|| Arc::new(Mutex::new(DirfdMapping::new())))
            .clone()
    };

    let mut mapping = mapping.lock().unwrap();
    f(&mut mapping)
}

fn path_from_fd(fd: RawFd) -> Option<PathBuf> {
    if fd < 0 {
        return None;
    }

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr() as *mut libc::c_char) };
    if rc != 0 {
        return None;
    }

    let cstr = unsafe { CStr::from_ptr(buf.as_ptr() as *const libc::c_char) };
    Some(PathBuf::from(cstr.to_string_lossy().as_ref()))
}

fn normalize_tmp_prefix_path(path: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(Path::new("/tmp")).ok()?;
    Some(PathBuf::from("/private/tmp").join(rel))
}

fn normalize_tmp_prefix_cstr(path: &CStr) -> Option<CString> {
    let bytes = path.to_bytes();
    if bytes == b"/tmp" {
        return CString::new("/private/tmp").ok();
    }
    if let Some(rest) = bytes.strip_prefix(b"/tmp/") {
        let mut mapped = Vec::with_capacity(b"/private/tmp/".len() + rest.len());
        mapped.extend_from_slice(b"/private/tmp/");
        mapped.extend_from_slice(rest);
        return CString::new(mapped).ok();
    }
    None
}

fn normalize_tmp_prefix_lossy(path: &CStr) -> String {
    normalize_tmp_prefix_cstr(path)
        .as_deref()
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

/// Resolve a directory file descriptor to its path
fn resolve_dirfd(dirfd: RawFd) -> Option<PathBuf> {
    with_dirfd_mapping(|mapping| match dirfd {
        libc::AT_FDCWD => Some(mapping.cwd.clone()),
        fd if fd >= 0 => mapping.get_path(fd).cloned().or_else(|| {
            let path = path_from_fd(fd)?;
            mapping.set_path(fd, path.clone());
            Some(path)
        }),
        _ => None,
    })
}

/// Resolve a path by combining dirfd + relative path with symlink and .. handling
fn resolve_path_with_dirfd(dirfd: RawFd, path: &CStr) -> Option<PathBuf> {
    let base_path = resolve_dirfd(dirfd)?;
    let relative_path = Path::new(path.to_str().ok()?);

    // Combine base path with relative path
    let mut resolved_path = base_path.clone();
    resolved_path.push(relative_path);

    // Canonicalize the path to resolve . and .. components
    // Note: This follows symlinks, which is the expected behavior for most *at functions
    match resolved_path.canonicalize() {
        Ok(canonical) => Some(canonical),
        Err(_) => {
            // If canonicalization fails (e.g., path doesn't exist), return the non-canonicalized path
            // This allows operations on non-existent files to work correctly
            Some(resolved_path)
        }
    }
}

/// Helper function to resolve path for *at operations
fn resolve_at_path(dirfd: RawFd, path: &CStr) -> PathBuf {
    let resolved = resolve_path_with_dirfd(dirfd, path).unwrap_or_else(|| {
        // Fallback: construct path manually if resolution fails
        resolve_dirfd(dirfd)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(path.to_str().unwrap_or(""))
    });

    normalize_tmp_prefix_path(&resolved).unwrap_or(resolved)
}

fn resolve_realpath_candidate(path: &CStr) -> Option<PathBuf> {
    let path_str = path.to_str().ok()?;
    let path_buf = PathBuf::from(path_str);
    let resolved = if path_buf.is_absolute() {
        path_buf
    } else {
        let base = resolve_dirfd(libc::AT_FDCWD).or_else(|| std::env::current_dir().ok())?;
        base.join(path_buf)
    };
    let resolved = normalize_tmp_prefix_path(&resolved).unwrap_or(resolved);
    Some(normalize_absolute_path(&resolved).unwrap_or(resolved))
}

fn resolve_backstore_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }

    let mut backstore_root = std::env::var_os("AGENTFS_BACKSTORE_ROOT").map(PathBuf::from)?;
    if let Some(branch_id) = std::env::var_os(ENV_BRANCH_ID).filter(|val| !val.is_empty()) {
        if let Some(branch_id) = branch_id.to_str() {
            let is_default_branch =
                branch_id.len() == 32 && branch_id.as_bytes().iter().all(|b| *b == b'0');
            if !is_default_branch {
                backstore_root = backstore_root.join("branches").join(branch_id);
            }
        }
    }
    let repo_root = std::env::var_os("AGENTFS_REPO_ROOT")
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())?;

    let rel = path
        .strip_prefix(&repo_root)
        .map(Path::to_path_buf)
        .or_else(|_| {
            let repo_root_canon = repo_root.canonicalize().unwrap_or(repo_root.clone());
            path.strip_prefix(&repo_root_canon).map(Path::to_path_buf)
        })
        .ok()
        .or_else(|| {
            if path.exists() {
                return None;
            }
            let rel = path.strip_prefix("/").ok()?;
            let candidate = repo_root.join(rel);
            if candidate.exists() {
                return Some(rel.to_path_buf());
            }

            let top_component = rel.components().next().and_then(|component| match component {
                std::path::Component::Normal(name) => Some(name),
                _ => None,
            });
            if top_component.is_some_and(|name| name == OsStr::new("target")) {
                return Some(rel.to_path_buf());
            }

            if top_component.is_some_and(|name| repo_root.join(name).exists()) {
                Some(rel.to_path_buf())
            } else {
                None
            }
        })?;

    Some(backstore_root.join(rel))
}

fn resolve_backstore_exec_path(path: &CStr) -> Option<CString> {
    let path_str = path.to_str().ok()?;
    let path_buf = PathBuf::from(path_str);
    let candidate = resolve_backstore_path(&path_buf)?;
    if candidate.exists() {
        log_message(&format!(
            "redirecting exec path {} -> {}",
            path_str,
            candidate.display()
        ));
        return CString::new(candidate.as_os_str().as_bytes()).ok();
    }

    if let Some(file_name) = path_buf.file_name().and_then(|n| n.to_str()) {
        if file_name == "build-script-build" {
            log_message(&format!(
                "exec path {} missing in backstore (expected {})",
                path_str,
                candidate.display()
            ));
            if let Some(parent) = candidate.parent() {
                if let Ok(entries) = std::fs::read_dir(parent) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        if name.to_string_lossy().starts_with("build_script_build-") {
                            let alt_path = entry.path();
                            log_message(&format!(
                                "redirecting exec path {} -> {}",
                                path_str,
                                alt_path.display()
                            ));
                            return CString::new(alt_path.as_os_str().as_bytes()).ok();
                        }
                    }
                }
            }
        }
    }

    None
}

fn resolve_repo_fallback_path(path: &CStr) -> Option<CString> {
    let path_str = path.to_str().ok()?;
    let path_buf = PathBuf::from(path_str);
    if !path_buf.is_absolute() || path_buf.exists() {
        return None;
    }

    let repo_root = std::env::var_os("AGENTFS_REPO_ROOT").map(PathBuf::from)?;
    let rel = path_buf.strip_prefix("/").ok()?;
    let candidate = repo_root.join(rel);
    if candidate.exists() || candidate.parent().is_some_and(|parent| parent.exists()) {
        CString::new(candidate.as_os_str().as_bytes()).ok()
    } else {
        None
    }
}

fn normalize_absolute_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }

    let mut parts: Vec<&OsStr> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::RootDir => {}
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                parts.pop();
            }
            std::path::Component::Normal(part) => parts.push(part),
            std::path::Component::Prefix(_) => return None,
        }
    }

    let mut normalized = PathBuf::from("/");
    for part in parts {
        normalized.push(part);
    }
    Some(normalized)
}

fn canonicalize_path_via_fd(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let fd = unsafe { libc::syscall(SYS_OPEN, c_path.as_ptr(), libc::O_RDONLY, 0) } as RawFd;
    if fd < 0 {
        return None;
    }

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr() as *mut libc::c_char) };
    unsafe {
        libc::syscall(SYS_CLOSE, fd);
    }
    if rc != 0 {
        return None;
    }

    let cstr = unsafe { CStr::from_ptr(buf.as_ptr() as *const libc::c_char) };
    Some(PathBuf::from(cstr.to_string_lossy().as_ref()))
}

fn resolve_fd_path(fd: c_int) -> Option<PathBuf> {
    if fd < 0 {
        return None;
    }

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr() as *mut libc::c_char) };
    if rc != 0 {
        return None;
    }

    let cstr = unsafe { CStr::from_ptr(buf.as_ptr() as *const libc::c_char) };
    Some(PathBuf::from(cstr.to_string_lossy().as_ref()))
}

static REPO_ROOT_PATHS: OnceCell<Option<(PathBuf, PathBuf)>> = OnceCell::new();
static SELF_DYLD_INSERT_LIBRARIES: OnceCell<Option<OsString>> = OnceCell::new();

fn repo_root_paths() -> Option<(PathBuf, PathBuf)> {
    REPO_ROOT_PATHS
        .get_or_init(|| {
            let repo_root = std::env::var_os("AGENTFS_REPO_ROOT").filter(|val| !val.is_empty())?;
            let mut repo_root = PathBuf::from(repo_root);
            if !repo_root.is_absolute() {
                let base = std::env::var_os("PWD").filter(|val| !val.is_empty())?;
                let base = PathBuf::from(base);
                if !base.is_absolute() {
                    return None;
                }
                repo_root = base.join(repo_root);
            }
            let canonical =
                canonicalize_path_via_fd(&repo_root).unwrap_or_else(|| repo_root.clone());
            Some((repo_root, canonical))
        })
        .clone()
}

fn infer_cargo_target_dir_from_current_exe() -> Option<PathBuf> {
    let exe_path = std::env::current_exe().ok()?;
    let exe_path = canonicalize_path_via_fd(&exe_path).unwrap_or(exe_path);

    for ancestor in exe_path.ancestors() {
        let Some(name) = ancestor.file_name().and_then(|val| val.to_str()) else {
            continue;
        };
        if matches!(name, "debug" | "release") {
            return ancestor.parent().map(PathBuf::from);
        }
    }

    None
}

fn resolve_self_dylib_path() -> Option<OsString> {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    let symbol = agentfs_interpose_force_reconnect as *const () as *const c_void;
    let rc = unsafe { libc::dladdr(symbol, &mut info) };
    if rc == 0 || info.dli_fname.is_null() {
        return None;
    }
    let cstr = unsafe { CStr::from_ptr(info.dli_fname) };
    Some(OsString::from(OsStr::from_bytes(cstr.to_bytes())))
}

fn resolve_cargo_target_dir_alias(path: &CStr) -> Option<CString> {
    let cargo_target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .filter(|val| !val.is_empty())
        .or_else(|| std::env::var_os("AGENTFS_CARGO_TARGET_DIR").filter(|val| !val.is_empty()))
        .or_else(|| infer_cargo_target_dir_from_current_exe().map(|dir| dir.into_os_string()))?;
    let mut cargo_target_dir = PathBuf::from(cargo_target_dir);
    if !cargo_target_dir.is_absolute() {
        cargo_target_dir = std::env::current_dir().ok()?.join(cargo_target_dir);
    }

    if let Some((repo_root, repo_root_canon)) = repo_root_paths() {
        let normalized_target = normalize_absolute_path(&cargo_target_dir)?;
        let repo_target = normalize_absolute_path(&repo_root.join("target"))?;
        let repo_target_canon = normalize_absolute_path(&repo_root_canon.join("target"))?;
        if normalized_target == repo_target || normalized_target == repo_target_canon {
            // If Cargo is already writing to repo_root/target, don't alias those paths to a
            // host-level target dir. This allows AgentFS CoW (branch isolation + priming) to
            // apply to `target/` when requested by the benchmark harness.
            return None;
        }
    }

    let path_str = path.to_str().ok()?;
    let normalized = normalize_absolute_path(Path::new(path_str))?;
    let normalized = normalize_tmp_prefix_path(&normalized).unwrap_or(normalized);

    if let Ok(rel) = normalized.strip_prefix(Path::new("/target")) {
        let mapped = cargo_target_dir.join(rel);
        if rel == Path::new("debug/ah") || rel == Path::new("release/ah") {
            log_cargo_target_alias(&format!(
                "cargo target alias {} -> {} (via /target)",
                normalized.display(),
                mapped.display()
            ));
        }
        return CString::new(mapped.as_os_str().as_bytes()).ok();
    }

    let (repo_root, repo_root_canon) = repo_root_paths()?;
    let roots = [repo_root, repo_root_canon];

    for root in roots {
        let target_root = root.join("target");
        if let Ok(rel) = normalized.strip_prefix(&target_root) {
            let mapped = cargo_target_dir.join(rel);
            if rel == Path::new("debug/ah") || rel == Path::new("release/ah") {
                log_cargo_target_alias(&format!(
                    "cargo target alias {} -> {} (via {})",
                    normalized.display(),
                    mapped.display(),
                    target_root.display()
                ));
            }
            return CString::new(mapped.as_os_str().as_bytes()).ok();
        }
    }

    None
}

fn should_forward_path_to_agentfs(path: &CStr) -> bool {
    let normalized_path = normalize_tmp_prefix_cstr(path);
    let path = normalized_path.as_deref().unwrap_or(path);

    let Ok(path_str) = path.to_str() else {
        return true;
    };

    let path_buf = Path::new(path_str);
    if !path_buf.is_absolute() {
        return true;
    }

    if let Some((repo_root, repo_root_canon)) = repo_root_paths() {
        // Cargo.lock is read frequently and must be stable across concurrent cargo invocations.
        // Forwarding it through AgentFS interpose currently leads to rare TOML parse failures in
        // highly-parallel workspace_bench runs. Treat it as a shared, host-owned input.
        if path_buf == repo_root.join("Cargo.lock")
            || path_buf == repo_root_canon.join("Cargo.lock")
        {
            return false;
        }
        if path_buf.starts_with(&repo_root) || path_buf.starts_with(&repo_root_canon) {
            return true;
        }
    }

    let Some(top_component) = path_buf.components().find_map(|component| match component {
        std::path::Component::Normal(name) => Some(name),
        _ => None,
    }) else {
        return true;
    };

    !matches!(
        top_component.to_str(),
        Some(
            "Users"
                | "System"
                | "Library"
                | "Applications"
                | "private"
                | "tmp"
                | "var"
                | "bin"
                | "sbin"
                | "usr"
                | "opt"
                | "Volumes"
                | "dev"
        )
    )
}

fn agentfs_error_is_not_found(err: &str) -> bool {
    let err_lower = err.to_ascii_lowercase();
    err_lower.contains("code 2")
        || err_lower.contains("os error 2")
        || err_lower.contains("enoent")
        || err_lower.contains("notfound")
        || err_lower.contains("not found")
        || err_lower.contains("no such file")
}

static INIT_GUARD: OnceCell<()> = OnceCell::new();
static STREAM: Mutex<Option<Arc<Mutex<UnixStream>>>> = Mutex::new(None);

// Global directory file descriptor mapping keyed by process ID
static DIRFD_MAPPING: std::sync::LazyLock<Mutex<HashMap<u32, Arc<Mutex<DirfdMapping>>>>> =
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

/// Queue for FSEvents broadcasts received from daemon: stream_id -> Vec<FsEventBroadcastRequest>
static FSEVENTS_QUEUE: std::sync::LazyLock<Mutex<HashMap<u64, Vec<FsEventBroadcastRequest>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per-process CFMessagePort for FSEvents delivery
static FSEVENTS_MESSAGE_PORT: Mutex<Option<OwnedMessagePort>> = Mutex::new(None);

/// Run-loop sources for the message port: (run_loop, mode) -> source
static FSEVENTS_RUN_LOOP_SOURCES: std::sync::LazyLock<
    Mutex<HashMap<CFRunLoopSourceKey, CFRunLoopSourceWrapper>>,
> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Message port name for this process
static FSEVENTS_PORT_NAME: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use std::time::{SystemTime, UNIX_EPOCH};
    let timestamp =
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
    let pid = std::process::id();
    format!("com.agentfs.ipc.fsevents.{}.{:x}", pid, timestamp)
});

/// Tracks whether we've registered the per-process port with the daemon.
static FSEVENTS_PORT_REGISTERED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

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

    let _ = SELF_DYLD_INSERT_LIBRARIES.get_or_init(|| {
        resolve_self_dylib_path()
            .filter(|val| !val.is_empty())
            .or_else(|| std::env::var_os("DYLD_INSERT_LIBRARIES").filter(|val| !val.is_empty()))
    });

    if !is_enabled() {
        stackable_hooks::disable_auto_propagation();
        return;
    }

    log_message(DEFAULT_BANNER);

    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(err) => {
            log_message(&format!("failed to resolve current executable: {err}"));
            PathBuf::from("<unknown>")
        }
    };

    if let Some(basename) = exe.file_name().and_then(OsStr::to_str) {
        if basename.eq_ignore_ascii_case("agentfs-daemon") {
            log_message("agentfs-daemon detected; skipping interpose initialization");
            stackable_hooks::disable_auto_propagation();
            return;
        }
    }

    let allow = AllowDecision::from_env(&exe);
    if !allow.allowed {
        let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
        if fail_fast {
            log_message(&format!(
                "process '{}' not present in allowlist but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program",
                exe.display()
            ));
            std::process::exit(1);
        } else {
            log_message(&format!(
                "process '{}' not present in allowlist; skipping handshake",
                exe.display()
            ));
            stackable_hooks::disable_auto_propagation();
            return;
        }
    }

    let socket_env = std::env::var_os(ENV_SOCKET);
    log_message(&format!("{ENV_SOCKET} = {:?}", socket_env));
    let Some(socket_path) = socket_env.map(PathBuf::from) else {
        let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
        if fail_fast {
            log_message(&format!(
                "{ENV_SOCKET} not set but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program"
            ));
            std::process::exit(1);
        } else {
            log_message(&format!("{ENV_SOCKET} not set; skipping handshake"));
            stackable_hooks::disable_auto_propagation();
            return;
        }
    };

    match attempt_handshake(&socket_path, &exe, &allow) {
        Ok(stream) => {
            let stream_arc = Arc::new(Mutex::new(stream));
            let mut stream_guard = STREAM.lock().unwrap();
            if stream_guard.is_none() {
                *stream_guard = Some(Arc::clone(&stream_arc));
                log_message("STREAM set successfully in ctor");
            } else {
                log_message("STREAM already set in ctor");
            }

            stackable_hooks::enable_auto_propagation();
            stackable_hooks::enable_hooks();
        }
        Err(err) => {
            log_message(&format!("handshake failed: {err}"));
            // Check if we should fail fast
            let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
            if fail_fast {
                log_message(
                    "AGENTFS_INTERPOSE_FAIL_FAST=1 set, terminating program due to handshake failure",
                );
                std::process::exit(1);
            }
            stackable_hooks::disable_auto_propagation();
        }
    }
}

#[cfg(not(target_os = "macos"))]
#[ctor::ctor]
fn initialize() {}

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

fn log_message(message: &str) {
    if std::env::var_os(ENV_LOG_LEVEL)
        .as_deref()
        .is_some_and(|v| matches!(v.to_str(), Some("0" | "false" | "FALSE" | "False")))
    {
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

fn log_message_force(message: &str) {
    let pid = std::process::id();
    // Avoid clippy::disallowed_methods (eprintln). Write directly to stderr.
    {
        use std::io::Write;
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "{LOG_PREFIX} [pid={pid}] {message}");
    }
}

fn spawn_log_enabled() -> bool {
    std::env::var_os(ENV_SPAWN_LOG)
        .as_deref()
        .is_some_and(|v| matches!(v.to_str(), Some("1" | "true" | "TRUE" | "True")))
        || trace_copyfile_enabled()
}

fn spawn_bind_enabled() -> bool {
    std::env::var_os(ENV_SPAWN_BIND)
        .as_deref()
        .is_some_and(|v| matches!(v.to_str(), Some("1" | "true" | "TRUE" | "True")))
}

fn trace_copyfile_enabled() -> bool {
    std::env::var_os(ENV_TRACE_COPYFILE)
        .as_deref()
        .is_some_and(|v| matches!(v.to_str(), Some("1" | "true" | "TRUE" | "True")))
}

const BUILD_SCRIPT_TAGS: [&[u8]; 4] = [
    b"build-script-build",
    b"build_script_build",
    b"build-script-main",
    b"build_script_main",
];
const TRACE_BUILD_ARTIFACT_TAGS: [&[u8]; 6] = [
    b"bindgen.rs",
    b"build-script-build",
    b"build_script_build",
    b"build-script-main",
    b"build_script_main",
    b".rustc_info.json",
];
const TRACE_BUILD_OUTPUT_TAGS: [&[u8]; 2] = [b"/root-output", b"/output"];
const TRACE_TARGET_DIR_TAG: &[u8] = b"/target";

fn should_trace_build_artifact(bytes: &[u8]) -> bool {
    if TRACE_BUILD_ARTIFACT_TAGS
        .iter()
        .any(|tag| bytes.windows(tag.len()).any(|window| window == *tag))
    {
        return true;
    }

    if !should_trace_target_dir(bytes) {
        return false;
    }

    TRACE_BUILD_OUTPUT_TAGS
        .iter()
        .any(|tag| bytes.windows(tag.len()).any(|window| window == *tag))
}

fn should_trace_target_dir(bytes: &[u8]) -> bool {
    bytes
        .windows(TRACE_TARGET_DIR_TAG.len())
        .any(|window| window == TRACE_TARGET_DIR_TAG)
}

fn is_build_script_basename(file_name: &[u8]) -> bool {
    BUILD_SCRIPT_TAGS.iter().any(|tag| file_name.starts_with(tag))
}

fn contains_build_script(bytes: &[u8]) -> bool {
    BUILD_SCRIPT_TAGS
        .iter()
        .any(|tag| bytes.windows(tag.len()).any(|window| window == *tag))
}

fn spawn_log(message: &str) {
    if !spawn_log_enabled() {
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

fn log_cargo_target_alias(message: &str) {
    if std::env::var_os("AGENTFS_INTERPOSE_LOG_CARGO_TARGET_ALIAS").is_none() {
        return;
    }
    let pid = std::process::id();
    {
        use std::io::Write;
        let mut stderr = std::io::stderr();
        let _ = writeln!(stderr, "{LOG_PREFIX} [pid={pid}] {message}");
    }
}

#[no_mangle]
pub extern "C" fn agentfs_interpose_force_reconnect() {
    if let Err(err) = try_reconnect_to_daemon() {
        log_message(&format!(
            "agentfs_interpose_force_reconnect failed: {}",
            err
        ));
    }
}

#[derive(Debug)]
struct AllowDecision {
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

fn send_request<F, T>(request: Request, extract_response: F) -> Result<T, String>
where
    F: Fn(Response) -> Option<T>,
{
    let stream_arc = match STREAM.lock().unwrap().as_ref().map(Arc::clone) {
        Some(arc) => arc,
        None => {
            let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
            if fail_fast {
                log_message(
                    "STREAM not set but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program",
                );
                std::process::exit(1);
            } else {
                log_message("STREAM not set, falling back to original function");
                return Err("not connected to AgentFS control socket".to_string());
            }
        }
    };

    let ssz_bytes = encode_ssz(&request);
    let ssz_len = ssz_bytes.len() as u32;

    // Send request + read response with a single lock to keep request/response pairs aligned.
    let mut len_buf = [0u8; 4];
    let mut msg_buf: Vec<u8>;
    let mut stream_guard = stream_arc.lock().unwrap();
    // Blocking IO respects the read/write timeouts configured during handshake.
    stream_guard
        .write_all(&ssz_len.to_le_bytes())
        .map_err(|e| format!("send request failed: {}", e))?;
    stream_guard
        .write_all(&ssz_bytes)
        .map_err(|e| format!("send request failed: {}", e))?;

    stream_guard
        .read_exact(&mut len_buf)
        .map_err(|e| format!("read response length failed: {}", e))?;

    let msg_len = u32::from_le_bytes(len_buf) as usize;
    msg_buf = vec![0u8; msg_len];

    stream_guard
        .read_exact(&mut msg_buf)
        .map_err(|e| format!("read response failed: {}", e))?;

    // Decode the response
    match decode_ssz::<Response>(&msg_buf) {
        Ok(Response::Error(err)) => {
            let error_text = String::from_utf8_lossy(&err.error);
            match err.code {
                Some(code) => Err(format!("AgentFS daemon error (code {code}): {error_text}")),
                None => Err(format!("AgentFS daemon error: {error_text}")),
            }
        }
        Ok(response) => match extract_response(response) {
            Some(result) => Ok(result),
            None => Err("unexpected response type".to_string()),
        },
        Err(e) => Err(format!("decode response failed: {}", e)),
    }
}

fn send_branch_bind_request(branch_id: &str, pid: u32) -> Result<(), String> {
    let request = Request::branch_bind(branch_id.to_string(), Some(pid));
    send_request(request, |response| match response {
        Response::BranchBind(_) => Some(()),
        _ => None,
    })
}

/// Try to reconnect to the daemon and re-register all watches
fn try_reconnect_to_daemon() -> Result<(), String> {
    log_message("Attempting to reconnect to AgentFS daemon");

    // Clear existing stream
    {
        let mut stream_guard = STREAM.lock().unwrap();
        *stream_guard = None;
    }

    // Try to connect using environment variables
    let socket_path_env = std::env::var_os("AGENTFS_INTERPOSE_SOCKET");
    let exe_env = std::env::var_os("AGENTFS_INTERPOSE_EXE");

    match (socket_path_env, exe_env) {
        (Some(socket_path_str), Some(exe_str)) => {
            let socket_path = PathBuf::from(socket_path_str);
            let exe = PathBuf::from(exe_str);

            // Attempt handshake
            let allow = AllowDecision::from_env(&exe); // Assume we were previously allowed
            match attempt_handshake(&socket_path, &exe, &allow) {
                Ok(stream) => {
                    let stream_arc = Arc::new(Mutex::new(stream));
                    {
                        let mut stream_guard = STREAM.lock().unwrap();
                        *stream_guard = Some(Arc::clone(&stream_arc));
                    }

                    log_message("Successfully reconnected to daemon");

                    // Re-register all active watches
                    re_register_all_watches()?;

                    Ok(())
                }
                Err(e) => Err(format!("handshake failed: {}", e)),
            }
        }
        _ => Err(
            "missing AGENTFS_INTERPOSE_SOCKET or AGENTFS_INTERPOSE_EXE environment variables"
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

            send_request(request, |_| None)?;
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
            send_request(request, |_| None)?;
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
    let uid = unsafe { libc::geteuid() as u32 };
    let gid = unsafe { libc::getegid() as u32 };
    let exe_name = exe.file_name().and_then(OsStr::to_str).unwrap_or("<unknown>");
    let exe_path_owned = exe.to_string_lossy().into_owned();
    let exe_name_owned = exe_name.to_string();

    let process_config = ProcessConfig::new(
        pid,
        ppid,
        uid,
        gid,
        exe_path_owned.clone(),
        exe_name_owned.clone(),
    );

    let handshake_timeout = Duration::from_secs(10);
    let mut builder = ClientConfig::builder("agentfs-interpose-shim", env!("CARGO_PKG_VERSION"))
        .feature("handshake")
        .feature("allowlist")
        .process(process_config)
        .read_timeout(handshake_timeout)
        .write_timeout(handshake_timeout);

    if allow.matched_entry.is_some() || allow.raw_entries.is_some() {
        builder = builder.allowlist(AllowlistConfig::new(
            allow.matched_entry.clone(),
            allow.raw_entries.clone(),
        ));
    }

    let config = builder
        .build()
        .map_err(|err| format!("failed to build AgentFS client configuration: {err}"))?;

    // When launching alongside a freshly spawned daemon (e.g. in integration tests), the control
    // socket may appear slightly after the process begins. Retry briefly to avoid flaky startup.
    let connect_start = Instant::now();
    let mut attempts = 0u32;
    let mut client = loop {
        attempts += 1;
        match AgentFsClient::connect(socket_path, &config) {
            Ok(client) => break client,
            Err(err) => {
                if connect_start.elapsed() >= Duration::from_secs(3) {
                    return Err(format!(
                        "failed to connect to AgentFS control socket '{}' after {} attempts: {}",
                        socket_display, attempts, err
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    };

    let acknowledgement = String::from_utf8_lossy(client.handshake_ack()).into_owned();
    log_message(&format!(
        "handshake acknowledged by {socket_display}: {acknowledgement}"
    ));
    if spawn_log_enabled() {
        spawn_log(&format!(
            "handshake ok exe={} pid={} socket={} branch_env={:?}",
            exe_name_owned,
            pid,
            socket_display,
            std::env::var_os(ENV_BRANCH_ID)
        ));
    }

    // Bind the current process to the branch specified in the environment
    if let Some(branch_id_str) = std::env::var_os(ENV_BRANCH_ID) {
        if let Some(branch_id_str) = branch_id_str.to_str() {
            match client.branch_bind(branch_id_str, Some(std::process::id())) {
                Ok(()) => {
                    log_message(&format!(
                        "bound current process to branch {} via AgentFS control socket: {}",
                        branch_id_str, socket_display
                    ));
                    if spawn_log_enabled() {
                        spawn_log(&format!(
                            "branch_bind ok exe={} pid={} branch={} socket={}",
                            exe_name_owned, pid, branch_id_str, socket_display
                        ));
                    }
                }
                Err(err) => {
                    log_message(&format!(
                        "failed to bind current process to branch {}: {}",
                        branch_id_str, err
                    ));
                    if spawn_log_enabled() {
                        spawn_log(&format!(
                            "branch_bind failed exe={} pid={} branch={} socket={} err={}",
                            exe_name_owned, pid, branch_id_str, socket_display, err
                        ));
                    }
                    // Don't fail the handshake if branch binding fails
                }
            }
        }
    }

    log_message(&format!(
        "handshake completed with AgentFS control socket: {}",
        socket_display
    ));

    let stream = client.into_stream();
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(None);

    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_allows_when_not_set() {
        let _lock = ENV_GUARD.lock().unwrap();
        remove_env_var(ENV_ALLOWLIST);
        let exe = Path::new("/Applications/MyApp.app/Contents/MacOS/MyApp");
        let decision = AllowDecision::from_env(exe);
        assert!(decision.allowed);
        assert!(decision.matched_entry.is_none());
    }

    #[test]
    fn allowlist_matches_basename() {
        let _lock = ENV_GUARD.lock().unwrap();
        set_env_var(ENV_ALLOWLIST, "MyApp,OtherApp");
        let exe = Path::new("/Applications/MyApp.app/Contents/MacOS/MyApp");
        let decision = AllowDecision::from_env(exe);
        assert!(decision.allowed);
        assert_eq!(decision.matched_entry.as_deref(), Some("MyApp"));
    }

    #[test]
    fn allowlist_rejects_non_match() {
        let _lock = ENV_GUARD.lock().unwrap();
        set_env_var(ENV_ALLOWLIST, "OtherApp");
        let exe = Path::new("/Applications/MyApp.app/Contents/MacOS/MyApp");
        let decision = AllowDecision::from_env(exe);
        assert!(!decision.allowed);
        assert!(decision.matched_entry.is_none());
    }

    #[test]

    fn fsevents_translate_paths_stub_implementation() {
        // Test that the translate_fsevent_paths function returns an empty vec
        // indicating that CoreFoundation array manipulation is not yet implemented
        let dummy_cfarray = std::ptr::null_mut();
        let result = translate_fsevent_paths(dummy_cfarray);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    #[test]

    fn fsevents_hooks_are_defined() {
        // Test that the FSEvents hooks are compiled and available
        // This is a compile-time test - if the hooks don't exist, this won't compile

        // Note: We can't easily test the actual hook behavior without mocking
        // the CoreFoundation APIs, but we can verify the hook functions are defined
        // by checking that the module compiles successfully with the hooks present.
        // Placeholder removed (clippy::assertions_on_constants). The compile-time presence of hooks is validated by successful compilation of this test.
    }
}

// Interposition implementation for file operations
mod interpose {
    use super::*;
    use libc::{
        CMSG_DATA, CMSG_FIRSTHDR, CMSG_LEN, CMSG_SPACE, SCM_RIGHTS, SOL_SOCKET, c_char, c_int,
        c_uint, c_void, gid_t, iovec, mode_t, msghdr, off_t, size_t, ssize_t, timespec, uid_t,
    };
    // Re-export kqueue types from parent scope for use in this module
    use super::EVFILT_VNODE;

    // ACL types - these may need to be defined manually for macOS
    #[allow(non_camel_case_types)]
    type acl_type_t = u32;
    #[allow(non_camel_case_types)]
    type acl_t = *mut c_void;

    // attrlist types for getattrlist operations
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

    // copyfile types for copyfile operations
    #[allow(non_camel_case_types)]
    type copyfile_state_t = *mut c_void;
    #[allow(non_camel_case_types)]
    type copyfile_flags_t = u32;

    // Additional type aliases for macOS
    #[allow(non_camel_case_types)]
    type u_long = usize;
    #[allow(non_camel_case_types)]
    type u_int64_t = u64;
    use std::io::Read;
    use std::mem;
    use std::ptr;

    static FSCODE_DIR_HANDLES: Lazy<Mutex<HashSet<u64>>> = Lazy::new(|| Mutex::new(HashSet::new()));
    static FSCODE_DIR_ENTRIES: Lazy<Mutex<HashMap<u64, VecDeque<DirEntry>>>> =
        Lazy::new(|| Mutex::new(HashMap::new()));

    fn is_fscore_dir_handle(handle: u64) -> bool {
        FSCODE_DIR_HANDLES.lock().unwrap().contains(&handle)
    }

    fn cache_take_next_dir_entry(handle: u64) -> Option<DirEntry> {
        let mut cache = FSCODE_DIR_ENTRIES.lock().unwrap();
        cache.get_mut(&handle).and_then(|entries| entries.pop_front())
    }

    fn cache_extend_dir_entries(handle: u64, entries: Vec<DirEntry>) {
        if entries.is_empty() {
            return;
        }
        let mut cache = FSCODE_DIR_ENTRIES.lock().unwrap();
        let queue = cache.entry(handle).or_default();
        queue.extend(entries);
    }

    fn clear_cached_dir_entries(handle: u64) {
        let mut cache = FSCODE_DIR_ENTRIES.lock().unwrap();
        cache.remove(&handle);
    }

    fn next_dir_entry(handle: u64) -> Result<Option<DirEntry>, String> {
        if let Some(entry) = cache_take_next_dir_entry(handle) {
            return Ok(Some(entry));
        }

        let entries = send_dir_read_request(handle)?;
        if entries.is_empty() {
            return Ok(None);
        }

        cache_extend_dir_entries(handle, entries);
        Ok(cache_take_next_dir_entry(handle))
    }

    fn dirent_type_from_kind(kind: u8) -> u8 {
        match kind {
            1 => libc::DT_DIR,
            2 => libc::DT_LNK,
            _ => libc::DT_REG,
        }
    }

    unsafe fn write_dirent(entry: *mut libc::dirent, dir_entry: &DirEntry) -> Result<(), String> {
        if entry.is_null() {
            return Err("readdir_r entry is null".to_string());
        }

        ptr::write_bytes(entry, 0, 1);

        let name_len_max = (*entry).d_name.len().saturating_sub(1);
        let name_len = dir_entry.name.len().min(name_len_max);
        ptr::copy_nonoverlapping(
            dir_entry.name.as_ptr() as *const c_char,
            (*entry).d_name.as_mut_ptr(),
            name_len,
        );
        (*entry).d_name[name_len] = 0;
        (*entry).d_namlen = name_len as u16;
        (*entry).d_type = dirent_type_from_kind(dir_entry.kind);
        (*entry).d_reclen = mem::size_of::<libc::dirent>() as u16;

        Ok(())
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
                            "STREAM not set but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message("STREAM not set, falling back to original opendir");
                        return Err("not connected to AgentFS control socket".to_string());
                    }
                }
            }
        };

        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::dir_open(path_str);

        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        let mut stream_guard = stream_arc.lock().unwrap();
        stream_guard
            .write_all(&ssz_len.to_le_bytes())
            .and_then(|_| stream_guard.write_all(&ssz_bytes))
            .map_err(|e| format!("send dir_open request: {e}"))?;

        stream_guard
            .read_exact(&mut len_buf)
            .map_err(|e| format!("read response length: {e}"))?;
        let msg_len = u32::from_le_bytes(len_buf) as usize;
        msg_buf = vec![0u8; msg_len];
        stream_guard
            .read_exact(&mut msg_buf)
            .map_err(|e| format!("read response: {e}"))?;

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
                            "STREAM not set but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message("STREAM not set, falling back to original readdir");
                        return Err("not connected to AgentFS control socket".to_string());
                    }
                }
            }
        };

        let request = Request::dir_read(handle);
        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        let mut stream_guard = stream_arc.lock().unwrap();
        stream_guard
            .write_all(&ssz_len.to_le_bytes())
            .and_then(|_| stream_guard.write_all(&ssz_bytes))
            .map_err(|e| format!("send dir_read request: {e}"))?;

        stream_guard
            .read_exact(&mut len_buf)
            .map_err(|e| format!("read dir_read response length: {e}"))?;
        let msg_len = u32::from_le_bytes(len_buf) as usize;
        msg_buf = vec![0u8; msg_len];
        stream_guard
            .read_exact(&mut msg_buf)
            .map_err(|e| format!("read dir_read response: {e}"))?;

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
                            "STREAM not set but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message("STREAM not set, falling back to original closedir");
                        return Err("not connected to AgentFS control socket".to_string());
                    }
                }
            }
        };

        let request = Request::dir_close(handle);
        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        let mut stream_guard = stream_arc.lock().unwrap();
        stream_guard
            .write_all(&ssz_len.to_le_bytes())
            .and_then(|_| stream_guard.write_all(&ssz_bytes))
            .map_err(|e| format!("send dir_close request: {e}"))?;

        stream_guard
            .read_exact(&mut len_buf)
            .map_err(|e| format!("read dir_close response length: {e}"))?;
        let msg_len = u32::from_le_bytes(len_buf) as usize;
        msg_buf = vec![0u8; msg_len];
        stream_guard
            .read_exact(&mut msg_buf)
            .map_err(|e| format!("read dir_close response: {e}"))?;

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
                            "STREAM not set but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message("STREAM not set, falling back to original readlink");
                        return Err("not connected to AgentFS control socket".to_string());
                    }
                }
            }
        };

        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::readlink(path_str);

        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        let mut stream_guard = stream_arc.lock().unwrap();
        stream_guard
            .write_all(&ssz_len.to_le_bytes())
            .and_then(|_| stream_guard.write_all(&ssz_bytes))
            .map_err(|e| format!("send readlink request: {e}"))?;

        stream_guard
            .read_exact(&mut len_buf)
            .map_err(|e| format!("read response length: {e}"))?;
        let msg_len = u32::from_le_bytes(len_buf) as usize;
        msg_buf = vec![0u8; msg_len];
        stream_guard
            .read_exact(&mut msg_buf)
            .map_err(|e| format!("read response: {e}"))?;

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

    fn recv_fd_open_response(stream: &mut UnixStream) -> Result<(Response, Option<RawFd>), String> {
        use libc::{
            CMSG_DATA, CMSG_FIRSTHDR, CMSG_SPACE, SCM_RIGHTS, SOL_SOCKET, c_uint, iovec, msghdr,
        };

        let previous_timeout =
            stream.read_timeout().map_err(|e| format!("read timeout query failed: {e}"))?;
        stream
            .set_read_timeout(None)
            .map_err(|e| format!("read timeout clear failed: {e}"))?;
        let result = (|| -> Result<(Response, Option<RawFd>), String> {
            let mut len_buf = [0u8; 4];
            let mut iov = iovec {
                iov_base: len_buf.as_mut_ptr() as *mut c_void,
                iov_len: len_buf.len(),
            };

            let mut msg: msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;

            let cmsg_space = unsafe { CMSG_SPACE(std::mem::size_of::<RawFd>() as c_uint) } as usize;
            let mut cmsg_buf = vec![0u8; cmsg_space];
            msg.msg_control = cmsg_buf.as_mut_ptr() as *mut c_void;
            msg.msg_controllen = cmsg_buf.len() as c_uint;

            let received = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg as *mut _, 0) };
            if received < 0 {
                return Err(format!(
                    "recvmsg failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if received == 0 {
                return Err("recvmsg returned 0 bytes".to_string());
            }

            let mut received_fd: Option<RawFd> = None;
            unsafe {
                let cmsg = CMSG_FIRSTHDR(&msg);
                if !cmsg.is_null()
                    && (*cmsg).cmsg_level == SOL_SOCKET
                    && (*cmsg).cmsg_type == SCM_RIGHTS
                {
                    received_fd = Some(*(CMSG_DATA(cmsg) as *mut RawFd));
                }
            }

            let received_len = received as usize;
            if received_len < len_buf.len() {
                stream
                    .read_exact(&mut len_buf[received_len..])
                    .map_err(|e| format!("read response length: {e}"))?;
            }

            let msg_len = u32::from_le_bytes(len_buf) as usize;
            let mut msg_buf = vec![0u8; msg_len];
            stream.read_exact(&mut msg_buf).map_err(|e| format!("read response: {e}"))?;

            let response = decode_ssz::<Response>(&msg_buf)
                .map_err(|e| format!("decode response failed: {:?}", e))?;

            Ok((response, received_fd))
        })();

        let _ = stream.set_read_timeout(previous_timeout);
        result
    }

    #[derive(Debug)]
    struct DaemonOpError {
        message: String,
        code: Option<i32>,
    }

    impl DaemonOpError {
        fn errno_or(&self, fallback: i32) -> i32 {
            self.code.filter(|code| *code > 0).unwrap_or(fallback)
        }
    }

    impl std::fmt::Display for DaemonOpError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self.code {
                Some(code) => write!(f, "AgentFS daemon error (code {code}): {}", self.message),
                None => write!(f, "AgentFS daemon error: {}", self.message),
            }
        }
    }

    /// Send fd_open request and receive file descriptor via SCM_RIGHTS
    fn send_fd_open_request(
        path: &CStr,
        flags: c_int,
        mode: mode_t,
    ) -> Result<RawFd, DaemonOpError> {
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
                            "STREAM not set but AGENTFS_INTERPOSE_FAIL_FAST=1; terminating program",
                        );
                        std::process::exit(1);
                    } else {
                        log_message("STREAM not set, falling back to original open");
                        return Err(DaemonOpError {
                            message: "not connected to AgentFS control socket".to_string(),
                            code: Some(libc::EIO),
                        });
                    }
                }
            }
        };

        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::fd_open(path_str, flags as u32, mode as u32);

        let ssz_bytes = encode_ssz(&request);
        let ssz_len = ssz_bytes.len() as u32;

        let mut stream_guard = stream_arc.lock().unwrap();
        stream_guard
            .write_all(&ssz_len.to_le_bytes())
            .and_then(|_| stream_guard.write_all(&ssz_bytes))
            .map_err(|e| DaemonOpError {
                message: format!("send fd_open request: {e}"),
                code: Some(libc::EIO),
            })?;

        let (response, received_fd) =
            recv_fd_open_response(&mut stream_guard).map_err(|err| DaemonOpError {
                message: err,
                code: Some(libc::EIO),
            })?;

        match response {
            Response::FdOpen(fd_response) => {
                if let Some(fd) = received_fd {
                    log_message(&format!("received fd {} from daemon via SCM_RIGHTS", fd));
                    return Ok(fd);
                }

                let fd = fd_response.fd as RawFd;
                log_message(&format!("received fd {} from daemon", fd));

                if fd < 0 {
                    return Err(DaemonOpError {
                        message: "invalid file descriptor received".to_string(),
                        code: Some(libc::EIO),
                    });
                }

                // Duplicate the file descriptor to avoid issues with the received fd
                let dup_fd = unsafe { libc::dup(fd) };
                if dup_fd < 0 {
                    return Err(DaemonOpError {
                        message: format!("dup failed: {}", std::io::Error::last_os_error()),
                        code: Some(libc::EIO),
                    });
                }

                Ok(dup_fd as RawFd)
            }
            Response::Error(err) => Err(DaemonOpError {
                message: String::from_utf8_lossy(&err.error).into_owned(),
                code: err.code.map(|code| code as i32),
            }),
            _ => Err(DaemonOpError {
                message: "unexpected response type".to_string(),
                code: Some(libc::EIO),
            }),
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
        msg.msg_controllen = cmsg_space as libc::c_uint;

        let cmsg = unsafe { CMSG_FIRSTHDR(&msg) };
        if cmsg.is_null() {
            return Err("failed to get control message header".to_string());
        }

        unsafe {
            (*cmsg).cmsg_len = CMSG_LEN(mem::size_of::<RawFd>() as libc::c_uint);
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

    fn sanitize_open_mode(flags: c_int, mode: mode_t) -> mode_t {
        if (flags & libc::O_CREAT) == 0 {
            return mode;
        }

        let mut perm_bits = if mode == 0 { 0o644 } else { mode as u32 };
        // Strip any non-permission bits (file type, etc.).
        perm_bits &= 0o777;
        if perm_bits == 0 {
            perm_bits = 0o644;
        }
        // Ensure owner can read/write files created via fallback open.
        perm_bits |= 0o600;
        // If any execute bit is requested, ensure the owner execute bit is set so the creating
        // process can run build scripts and other helper binaries.
        if (perm_bits & 0o111) != 0 {
            perm_bits |= 0o100;
        }

        perm_bits as mode_t
    }

    fn maybe_namespace_agentfs_e2e_socket(
        address: *const libc::sockaddr,
        address_len: libc::socklen_t,
    ) -> Option<(libc::sockaddr_un, libc::socklen_t)> {
        if address.is_null() {
            return None;
        }

        let dummy: libc::sockaddr_un =
            unsafe { std::mem::MaybeUninit::<libc::sockaddr_un>::zeroed().assume_init() };
        let sun_path_offset =
            (&dummy.sun_path as *const _ as usize).saturating_sub(&dummy as *const _ as usize);
        if (address_len as usize) < sun_path_offset.saturating_add(1) {
            return None;
        }

        let addr_un = unsafe { &*(address as *const libc::sockaddr_un) };
        if addr_un.sun_family as libc::c_int != libc::AF_UNIX {
            return None;
        }

        let max_bytes = std::cmp::min(
            addr_un.sun_path.len(),
            (address_len as usize).saturating_sub(sun_path_offset),
        );
        let raw_path = &addr_un.sun_path[..max_bytes];
        let nul_pos = raw_path.iter().position(|&c| c == 0).unwrap_or(raw_path.len());
        let mut path_bytes: Vec<u8> = raw_path[..nul_pos].iter().map(|&c| c as u8).collect();

        if path_bytes.starts_with(b"./") {
            path_bytes.drain(..2);
        }
        if path_bytes != b"agentfs.sock" {
            return None;
        }

        let branch_id = std::env::var_os(ENV_BRANCH_ID).filter(|val| !val.is_empty())?;
        let runtime_dir = std::env::var_os("AGENTFS_INTERPOSE_RUNTIME_DIR")
            .filter(|val| !val.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os(ENV_SOCKET)
                    .filter(|val| !val.is_empty())
                    .and_then(|sock| PathBuf::from(sock).parent().map(PathBuf::from))
            })?;

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        branch_id.as_bytes().hash(&mut hasher);
        let hash = hasher.finish();
        let file_name = format!("e2e-{hash:016x}.sock");

        let socket_path = runtime_dir.join(&file_name);
        let mut socket_bytes = socket_path.as_os_str().as_bytes().to_vec();
        if socket_bytes.len() >= dummy.sun_path.len() {
            let tmp_path = PathBuf::from("/tmp").join(&file_name);
            socket_bytes = tmp_path.as_os_str().as_bytes().to_vec();
            if socket_bytes.len() >= dummy.sun_path.len() {
                socket_bytes = file_name.into_bytes();
            }
        }
        if socket_bytes.len() >= dummy.sun_path.len() {
            return None;
        }

        let mut mapped: libc::sockaddr_un =
            unsafe { std::mem::MaybeUninit::<libc::sockaddr_un>::zeroed().assume_init() };
        mapped.sun_family = libc::AF_UNIX as _;
        for (idx, byte) in socket_bytes.iter().enumerate() {
            mapped.sun_path[idx] = *byte as libc::c_char;
        }
        mapped.sun_path[socket_bytes.len()] = 0;

        let mapped_len = sun_path_offset.saturating_add(socket_bytes.len() + 1) as libc::socklen_t;
        mapped.sun_len = mapped_len as u8;

        Some((mapped, mapped_len))
    }

    stackable_hooks::hook! {
        unsafe fn bind(
            sockfd: libc::c_int,
            address: *const libc::sockaddr,
            address_len: libc::socklen_t
        ) -> libc::c_int => agentfs_bind {
            if let Some((mapped, mapped_len)) =
                maybe_namespace_agentfs_e2e_socket(address, address_len)
            {
                return stackable_hooks::call_next!(
                    sockfd,
                    &mapped as *const _ as *const libc::sockaddr,
                    mapped_len,
                );
            }
            stackable_hooks::call_next!(sockfd, address, address_len)
        }
    }

    stackable_hooks::hook! {
        unsafe fn connect(
            sockfd: libc::c_int,
            address: *const libc::sockaddr,
            address_len: libc::socklen_t
        ) -> libc::c_int => agentfs_connect {
            if let Some((mapped, mapped_len)) =
                maybe_namespace_agentfs_e2e_socket(address, address_len)
            {
                return stackable_hooks::call_next!(
                    sockfd,
                    &mapped as *const _ as *const libc::sockaddr,
                    mapped_len,
                );
            }
            stackable_hooks::call_next!(sockfd, address, address_len)
        }
    }

    unsafe fn agentfs_open_impl(path: *const c_char, flags: c_int, mode: mode_t) -> c_int {
        if path.is_null() {
            return -1;
        }

        let c_path = unsafe { CStr::from_ptr(path) };
        // Some callers omit the mode argument when O_CREAT isn't set; when interposed we may still
        // receive a zeroed or malformed mode. Sanitize to keep fallback creates readable.
        let mode = sanitize_open_mode(flags, mode);

        log_message(&format!(
            "interposing open({}, {:#x}, {:#o})",
            c_path.to_string_lossy(),
            flags,
            mode
        ));

        let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
            .then(|| {
                let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                CString::new(resolved.as_os_str().as_bytes()).ok()
            })
            .flatten();
        let daemon_path = resolved_path.as_deref().unwrap_or(c_path);

        let should_forward = should_forward_path_to_agentfs(daemon_path);
        if trace_copyfile_enabled() && should_trace_build_artifact(daemon_path.to_bytes()) {
            spawn_log(&format!(
                "open trace path={} daemon_path={} should_forward={} repo_root={:?}",
                c_path.to_string_lossy(),
                daemon_path.to_string_lossy(),
                should_forward,
                std::env::var_os("AGENTFS_REPO_ROOT")
            ));
        }
        if trace_copyfile_enabled()
            && (flags & libc::O_CREAT) != 0
            && should_trace_target_dir(daemon_path.to_bytes())
        {
            log_message_force(&format!(
                "open create trace path={} daemon_path={} flags={:#x} mode={:#o} should_forward={}",
                c_path.to_string_lossy(),
                daemon_path.to_string_lossy(),
                flags,
                mode,
                should_forward
            ));
        }

        if !should_forward {
            // Bypass AgentFS for system paths (e.g. toolchains, /tmp, cargo registry).
            let mut fallback_path = daemon_path;
            let mut _fallback_storage: Option<CString> = None;
            let mut result = libc::syscall(
                SYS_OPEN,
                fallback_path.as_ptr(),
                flags,
                mode as libc::c_uint,
            ) as c_int;
            if result < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::ENOENT) {
                    if let Some(mapped) = resolve_repo_fallback_path(fallback_path) {
                        _fallback_storage = Some(mapped);
                        fallback_path = _fallback_storage
                            .as_ref()
                            .expect("fallback path storage set")
                            .as_c_str();
                        result = libc::syscall(
                            SYS_OPEN,
                            fallback_path.as_ptr(),
                            flags,
                            mode as libc::c_uint,
                        ) as c_int;
                    }
                }
            }
            return result;
        }

        if let Some(mapped) = resolve_cargo_target_dir_alias(daemon_path) {
            let result =
                libc::syscall(SYS_OPEN, mapped.as_ptr(), flags, mode as libc::c_uint) as c_int;
            if result >= 0 && (flags & libc::O_DIRECTORY) != 0 {
                if let Ok(path_str) = mapped.to_str() {
                    let path_buf = PathBuf::from(path_str);
                    let canonical_path = path_buf.canonicalize().unwrap_or(path_buf);
                    with_dirfd_mapping(|mapping| mapping.set_path(result, canonical_path));
                }
            }
            return result;
        }

        // First try fd_open request
        match send_fd_open_request(daemon_path, flags, mode) {
            Ok(fd) => {
                // Track directory fd if needed
                if (flags & libc::O_DIRECTORY) != 0 {
                    if let Ok(path_str) = daemon_path.to_str() {
                        let path_buf = PathBuf::from(path_str);
                        let canonical_path = path_buf.canonicalize().unwrap_or(path_buf);
                        with_dirfd_mapping(|mapping| mapping.set_path(fd, canonical_path));
                    }
                }
                log_message(&format!("fd_open succeeded, returning fd {}", fd));
                fd as c_int
            }
            Err(err) => {
                let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                let message = format!(
                    "fd_open failed for open({}, {:#x}, {:#o}): {}; no syscall fallback",
                    daemon_path.to_string_lossy(),
                    flags,
                    mode,
                    err
                );
                if trace_copyfile_enabled() || fail_fast {
                    log_message_force(&message);
                } else {
                    log_message(&message);
                }
                unsafe { *libc::__error() = err.errno_or(libc::EIO) };
                -1
            }
        }
    }

    unsafe fn agentfs_openat_impl(
        dirfd: c_int,
        path: *const c_char,
        flags: c_int,
        mode: mode_t,
    ) -> c_int {
        if path.is_null() {
            return -1;
        }

        let c_path = unsafe { CStr::from_ptr(path) };
        let mode = sanitize_open_mode(flags, mode);
        log_message(&format!(
            "interposing openat({}, {}, {:#x}, {:#o})",
            dirfd,
            c_path.to_string_lossy(),
            flags,
            mode
        ));

        let resolved_path = resolve_at_path(dirfd, c_path);
        let resolved_cstring = match CString::new(resolved_path.as_os_str().as_bytes()) {
            Ok(path) => path,
            Err(_) => {
                return libc::syscall(SYS_OPENAT, dirfd, path, flags, mode as libc::c_uint)
                    as c_int;
            }
        };

        if let Some(mapped) = resolve_cargo_target_dir_alias(resolved_cstring.as_c_str()) {
            let result =
                libc::syscall(SYS_OPEN, mapped.as_ptr(), flags, mode as libc::c_uint) as c_int;
            if result >= 0 && (flags & libc::O_DIRECTORY) != 0 {
                if let Ok(path_str) = mapped.to_str() {
                    let path_buf = PathBuf::from(path_str);
                    let canonical_path = path_buf.canonicalize().unwrap_or(path_buf);
                    with_dirfd_mapping(|mapping| mapping.set_path(result, canonical_path));
                }
            }
            return result;
        }
        let should_forward = should_forward_path_to_agentfs(resolved_cstring.as_c_str());
        if trace_copyfile_enabled() && should_trace_build_artifact(resolved_cstring.as_bytes()) {
            spawn_log(&format!(
                "openat trace dirfd={} path={} resolved_path={} should_forward={} repo_root={:?}",
                dirfd,
                c_path.to_string_lossy(),
                resolved_cstring.to_string_lossy(),
                should_forward,
                std::env::var_os("AGENTFS_REPO_ROOT")
            ));
        }
        if trace_copyfile_enabled()
            && (flags & libc::O_CREAT) != 0
            && should_trace_target_dir(resolved_cstring.as_bytes())
        {
            log_message_force(&format!(
                "openat create trace dirfd={} path={} resolved_path={} flags={:#x} mode={:#o} should_forward={}",
                dirfd,
                c_path.to_string_lossy(),
                resolved_cstring.to_string_lossy(),
                flags,
                mode,
                should_forward
            ));
        }

        if !should_forward {
            return libc::syscall(SYS_OPENAT, dirfd, path, flags, mode as libc::c_uint) as c_int;
        }

        match send_fd_open_request(resolved_cstring.as_c_str(), flags, mode) {
            Ok(fd) => {
                if (flags & libc::O_DIRECTORY) != 0 {
                    let canonical_path =
                        resolved_path.canonicalize().unwrap_or(resolved_path.clone());
                    with_dirfd_mapping(|mapping| {
                        mapping.set_path(fd, canonical_path);
                    });
                }
                log_message(&format!(
                    "fd_open succeeded for openat, returning fd {}",
                    fd
                ));
                fd as c_int
            }
            Err(err) => {
                let fail_fast = std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                let message = format!(
                    "fd_open failed for openat(dirfd={}, path={}, {:#x}, {:#o}): {}; no syscall fallback",
                    dirfd,
                    resolved_cstring.to_string_lossy(),
                    flags,
                    mode,
                    err
                );
                if trace_copyfile_enabled() || fail_fast {
                    log_message_force(&message);
                } else {
                    log_message(&message);
                }
                unsafe { *libc::__error() = err.errno_or(libc::EIO) };
                -1
            }
        }
    }

    /// Interposed open function (fd_open + fd tracking)
    stackable_hooks::hook! {
        unsafe fn open(path: *const c_char, flags: c_int, mode: mode_t) -> c_int => my_open {
            agentfs_open_impl(path, flags, mode)
        }
    }

    /// Interposed __open_nocancel (libsystem_kernel entrypoint).
    /// Some libc/std callers use the nocancel variant directly; treat it identically to `open`.
    stackable_hooks::hook! {
        unsafe fn __open_nocancel(path: *const c_char, flags: c_int, mode: mode_t) -> c_int => my___open_nocancel {
            if !path.is_null()
                && trace_copyfile_enabled()
                && should_trace_build_artifact(CStr::from_ptr(path).to_bytes())
            {
                spawn_log(&format!(
                    "__open_nocancel trace path={} flags={:#x}",
                    CStr::from_ptr(path).to_string_lossy(),
                    flags
                ));
            }

            agentfs_open_impl(path, flags, mode)
        }
    }

    /// Interposed openat function
    stackable_hooks::hook! {
        unsafe fn openat(dirfd: c_int, path: *const c_char, flags: c_int, mode: mode_t) -> c_int => my_openat {
            agentfs_openat_impl(dirfd, path, flags, mode)
        }
    }

    /// Interposed __openat_nocancel (libsystem_kernel entrypoint).
    /// Some libc/std callers use the nocancel variant directly; treat it identically to `openat`.
    stackable_hooks::hook! {
        unsafe fn __openat_nocancel(dirfd: c_int, path: *const c_char, flags: c_int, mode: mode_t) -> c_int => my___openat_nocancel {
            if !path.is_null()
                && trace_copyfile_enabled()
                && should_trace_build_artifact(CStr::from_ptr(path).to_bytes())
            {
                spawn_log(&format!(
                    "__openat_nocancel trace dirfd={} path={} flags={:#x}",
                    dirfd,
                    CStr::from_ptr(path).to_string_lossy(),
                    flags
                ));
            }

            agentfs_openat_impl(dirfd, path, flags, mode)
        }
    }

    unsafe fn agentfs_execve_impl<F>(
        call_next: &F,
        path: *const c_char,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int
    where
        F: Fn(*const c_char, *const *const c_char, *const *const c_char) -> c_int,
    {
        if path.is_null() {
            return call_next(path, argv, envp);
        }

        let c_path = unsafe { CStr::from_ptr(path) };
        let path_bytes = c_path.to_bytes();
        let file_name = path_bytes.rsplit(|byte| *byte == b'/').next().unwrap_or(path_bytes);
        let spawn_logging = spawn_log_enabled();
        let build_script_arg =
            spawn_logging.then(|| unsafe { find_build_script_arg(argv) }).flatten();
        let argv0 = spawn_logging.then(|| unsafe { find_argv0(argv) }).flatten();
        let output_arg = spawn_logging.then(|| unsafe { find_output_arg(argv) }).flatten();
        let trace_spawn_arg = trace_copyfile_enabled()
            .then(|| unsafe { find_trace_spawn_arg(argv) })
            .flatten();
        let emit_arg = spawn_logging.then(|| unsafe { find_flag_value(argv, b"--emit") }).flatten();
        let out_dir_arg =
            spawn_logging.then(|| unsafe { find_flag_value(argv, b"--out-dir") }).flatten();
        let crate_name_arg = spawn_logging
            .then(|| unsafe { find_flag_value(argv, b"--crate-name") })
            .flatten();
        let linker_arg = spawn_logging
            .then(|| unsafe { find_rustc_codegen_arg(argv, b"linker") })
            .flatten();
        let link_arg = spawn_logging
            .then(|| unsafe { find_rustc_codegen_arg(argv, b"link-arg") })
            .flatten();
        let is_spawn_target = is_spawn_log_target(c_path);
        let build_script_match = is_build_script_basename(file_name);
        if build_script_match {
            log_message(&format!("interposing execve({})", c_path.to_string_lossy()));
        }
        log_linker_spawn("execve", c_path, envp);
        let mut rewritten_argv = None;
        let argv_ptr = if is_ranlib_exec_path(c_path) {
            if let Some(rewrite) = unsafe { rewrite_ranlib_argv(argv) } {
                let argv_ptr = rewrite.argv.as_ptr();
                rewritten_argv = Some(rewrite);
                argv_ptr
            } else {
                argv
            }
        } else {
            argv
        };
        let mut rewritten_envp = None;
        let envp_ptr = if should_inject_dyld_insert_libraries(c_path) {
            if let Some(rewrite) = unsafe { rewrite_envp_with_dyld_insert_libraries(envp) } {
                let envp_ptr = rewrite.envp.as_ptr();
                rewritten_envp = Some(rewrite);
                envp_ptr
            } else {
                envp
            }
        } else {
            envp
        };
        if spawn_logging && (build_script_match || build_script_arg.is_some()) {
            let arg_display = build_script_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let argv0_display = argv0
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let output_display = output_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let emit_display = emit_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let out_dir_display = out_dir_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let crate_name_display = crate_name_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let linker_display = linker_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let link_arg_display = link_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "execve build-script path={} path_match={} argv0={} argv_match={} output={} emit={} out_dir={} crate_name={} linker={} link_arg={} envp_rewritten={}",
                c_path.to_string_lossy(),
                build_script_match,
                argv0_display,
                arg_display,
                output_display,
                emit_display,
                out_dir_display,
                crate_name_display,
                linker_display,
                link_arg_display,
                rewritten_envp.is_some()
            ));
        }
        if let Some(trace_arg) = trace_spawn_arg.as_ref() {
            let argv0_display = argv0
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let arg_display = String::from_utf8_lossy(trace_arg).into_owned();
            let output_display = output_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let emit_display = emit_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let out_dir_display = out_dir_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let crate_name_display = crate_name_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let linker_display = linker_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let link_arg_display = link_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "execve trace-spawn path={} argv0={} arg_match={} output={} emit={} out_dir={} crate_name={} linker={} link_arg={} envp_rewritten={}",
                c_path.to_string_lossy(),
                argv0_display,
                arg_display,
                output_display,
                emit_display,
                out_dir_display,
                crate_name_display,
                linker_display,
                link_arg_display,
                rewritten_envp.is_some()
            ));
        }
        if trace_copyfile_enabled() && !is_spawn_target {
            let argv0_display = argv0
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "execve trace-unknown path={} argv0={} envp_rewritten={}",
                c_path.to_string_lossy(),
                argv0_display,
                rewritten_envp.is_some()
            ));
        }
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let sip_state = if should_inject_dyld_insert_libraries(c_path) {
            SipRewriteState::from_c_path(path)
        } else {
            SipRewriteState {
                rewritten_path: None,
            }
        };
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let sip_state = ();
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if spawn_log_enabled() && sip_state.rewritten_path.is_some() {
            let rewritten = sip_state
                .rewritten_path
                .as_ref()
                .map(|val| val.to_string_lossy().into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "execve sip_rewrite {} -> {}",
                c_path.to_string_lossy(),
                rewritten
            ));
        }

        if is_spawn_log_target(c_path) {
            let dyld_self = SELF_DYLD_INSERT_LIBRARIES
                .get()
                .and_then(|val| val.as_ref())
                .map(|val| val.to_string_lossy().into_owned());
            spawn_log(&format!(
                "execve {} envp_rewritten={} dyld_self={:?} socket={:?} branch={:?}",
                c_path.to_string_lossy(),
                rewritten_envp.is_some(),
                dyld_self,
                std::env::var_os(ENV_SOCKET),
                std::env::var_os(ENV_BRANCH_ID)
            ));
        }
        if let Some(mapped) = resolve_backstore_exec_path(c_path) {
            return call_next(mapped.as_ptr(), argv_ptr, envp_ptr);
        }
        if let Some(mapped) = resolve_cargo_target_dir_alias(c_path) {
            return call_next(mapped.as_ptr(), argv_ptr, envp_ptr);
        }

        let _ = rewritten_argv;
        let _ = rewritten_envp;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let exec_path = sip_state.path_ptr().unwrap_or(path);
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let exec_path = path;
        call_next(exec_path, argv_ptr, envp_ptr)
    }

    /// Interposed execve function
    stackable_hooks::hook! {
        unsafe fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> c_int => my_execve {
            let call_next = |path, argv, envp| stackable_hooks::call_next!(path, argv, envp);
            agentfs_execve_impl(&call_next, path, argv, envp)
        }
    }

    /// Interposed __execve (libsystem_kernel entrypoint).
    stackable_hooks::hook! {
        unsafe fn __execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> c_int => my___execve {
            let call_next = |path, argv, envp| stackable_hooks::call_next!(path, argv, envp);
            agentfs_execve_impl(&call_next, path, argv, envp)
        }
    }

    /// Interposed __mac_execve (libsystem_kernel entrypoint).
    stackable_hooks::hook! {
        unsafe fn __mac_execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char) -> c_int => my___mac_execve {
            let call_next = |path, argv, envp| stackable_hooks::call_next!(path, argv, envp);
            agentfs_execve_impl(&call_next, path, argv, envp)
        }
    }

    fn is_ranlib_exec_path(path: &CStr) -> bool {
        let bytes = path.to_bytes();
        let file_name = bytes.rsplit(|byte| *byte == b'/').next().unwrap_or(bytes);
        file_name == b"ranlib" || file_name == b"llvm-ranlib"
    }

    fn is_spawn_log_target(path: &CStr) -> bool {
        if !spawn_log_enabled() {
            return false;
        }

        let bytes = path.to_bytes();
        let file_name = bytes.rsplit(|byte| *byte == b'/').next().unwrap_or(bytes);
        if is_build_script_basename(file_name) {
            return true;
        }
        matches!(
            file_name,
            b"rustc"
                | b"rustdoc"
                | b"rustup"
                | b"cc"
                | b"clang"
                | b"clang++"
                | b"ld"
                | b"ld64"
                | b"ld_classic"
                | b"ld.lld"
                | b"rust-lld"
                | b"collect2"
                | b"xcrun"
        )
    }

    fn is_linker_log_target(path: &CStr) -> bool {
        let bytes = path.to_bytes();
        let file_name = bytes.rsplit(|byte| *byte == b'/').next().unwrap_or(bytes);
        matches!(
            file_name,
            b"cc"
                | b"clang"
                | b"clang++"
                | b"ld"
                | b"ld64"
                | b"ld_classic"
                | b"ld.lld"
                | b"rust-lld"
                | b"collect2"
        )
    }

    unsafe fn envp_lookup_value(envp: *const *const c_char, key: &[u8]) -> Option<Vec<u8>> {
        const MAX_ENV: usize = 8192;

        if envp.is_null() {
            return None;
        }

        for index in 0..MAX_ENV {
            let entry_ptr = unsafe { *envp.add(index) };
            if entry_ptr.is_null() {
                break;
            }

            let entry = unsafe { CStr::from_ptr(entry_ptr) };
            let bytes = entry.to_bytes();
            if bytes.starts_with(key) {
                return Some(bytes[key.len()..].to_vec());
            }
        }

        None
    }

    unsafe fn find_build_script_arg(argv: *const *const c_char) -> Option<Vec<u8>> {
        const MAX_ARGV: usize = 256;

        if argv.is_null() {
            return None;
        }

        for index in 0..MAX_ARGV {
            let entry_ptr = unsafe { *argv.add(index) };
            if entry_ptr.is_null() {
                break;
            }

            let entry = unsafe { CStr::from_ptr(entry_ptr) };
            let bytes = entry.to_bytes();
            if contains_build_script(bytes) {
                return Some(bytes.to_vec());
            }
        }

        None
    }

    unsafe fn find_output_arg(argv: *const *const c_char) -> Option<Vec<u8>> {
        const MAX_ARGV: usize = 256;

        if argv.is_null() {
            return None;
        }

        let mut saw_output_flag = false;
        for index in 0..MAX_ARGV {
            let entry_ptr = unsafe { *argv.add(index) };
            if entry_ptr.is_null() {
                break;
            }

            let entry = unsafe { CStr::from_ptr(entry_ptr) };
            let bytes = entry.to_bytes();
            if saw_output_flag {
                return Some(bytes.to_vec());
            }
            if bytes == b"-o" {
                saw_output_flag = true;
                continue;
            }
            if bytes.starts_with(b"-o") && bytes.len() > 2 {
                return Some(bytes[2..].to_vec());
            }
        }

        None
    }

    unsafe fn find_flag_value(argv: *const *const c_char, flag: &[u8]) -> Option<Vec<u8>> {
        const MAX_ARGV: usize = 256;

        if argv.is_null() {
            return None;
        }

        let mut saw_flag = false;
        for index in 0..MAX_ARGV {
            let entry_ptr = unsafe { *argv.add(index) };
            if entry_ptr.is_null() {
                break;
            }

            let entry = unsafe { CStr::from_ptr(entry_ptr) };
            let bytes = entry.to_bytes();
            if saw_flag {
                return Some(bytes.to_vec());
            }
            if bytes == flag {
                saw_flag = true;
                continue;
            }
            if bytes.starts_with(flag) && bytes.get(flag.len()) == Some(&b'=') {
                return Some(bytes[flag.len() + 1..].to_vec());
            }
        }

        None
    }

    unsafe fn find_rustc_codegen_arg(argv: *const *const c_char, key: &[u8]) -> Option<Vec<u8>> {
        const MAX_ARGV: usize = 256;

        if argv.is_null() {
            return None;
        }

        let mut saw_codegen = false;
        for index in 0..MAX_ARGV {
            let entry_ptr = unsafe { *argv.add(index) };
            if entry_ptr.is_null() {
                break;
            }

            let entry = unsafe { CStr::from_ptr(entry_ptr) };
            let bytes = entry.to_bytes();
            if saw_codegen {
                saw_codegen = false;
                if bytes.starts_with(key) && bytes.get(key.len()) == Some(&b'=') {
                    return Some(bytes[key.len() + 1..].to_vec());
                }
                continue;
            }
            if bytes == b"-C" {
                saw_codegen = true;
                continue;
            }
            if bytes.starts_with(b"-C") {
                let rest = &bytes[2..];
                if rest.starts_with(key) && rest.get(key.len()) == Some(&b'=') {
                    return Some(rest[key.len() + 1..].to_vec());
                }
            }
        }

        None
    }

    unsafe fn find_trace_spawn_arg(argv: *const *const c_char) -> Option<Vec<u8>> {
        const MAX_ARGV: usize = 256;

        if argv.is_null() {
            return None;
        }

        for index in 0..MAX_ARGV {
            let entry_ptr = unsafe { *argv.add(index) };
            if entry_ptr.is_null() {
                break;
            }

            let entry = unsafe { CStr::from_ptr(entry_ptr) };
            let bytes = entry.to_bytes();
            if should_trace_build_artifact(bytes) || should_trace_target_dir(bytes) {
                return Some(bytes.to_vec());
            }
        }

        None
    }

    unsafe fn find_argv0(argv: *const *const c_char) -> Option<Vec<u8>> {
        if argv.is_null() {
            return None;
        }

        let entry_ptr = unsafe { *argv };
        if entry_ptr.is_null() {
            return None;
        }

        let entry = unsafe { CStr::from_ptr(entry_ptr) };
        Some(entry.to_bytes().to_vec())
    }

    fn log_linker_spawn(event: &str, path: &CStr, envp: *const *const c_char) {
        if !spawn_log_enabled() || !is_linker_log_target(path) {
            return;
        }

        let resolved = resolve_backstore_exec_path(path)
            .or_else(|| resolve_cargo_target_dir_alias(path))
            .map(|mapped| mapped.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let repo_root = std::env::var_os("AGENTFS_REPO_ROOT");
        let dyld_value = unsafe {
            envp_lookup_value(envp, b"DYLD_INSERT_LIBRARIES=")
                .map(|val| String::from_utf8_lossy(&val).into_owned())
        };
        let socket_value = unsafe {
            envp_lookup_value(envp, b"AGENTFS_INTERPOSE_SOCKET=")
                .map(|val| String::from_utf8_lossy(&val).into_owned())
        };
        let repo_value = unsafe {
            envp_lookup_value(envp, b"AGENTFS_REPO_ROOT=")
                .map(|val| String::from_utf8_lossy(&val).into_owned())
        };
        let dyld_has_self = dyld_value.as_ref().map(|val| {
            SELF_DYLD_INSERT_LIBRARIES
                .get()
                .and_then(|inner| inner.as_ref())
                .map(|needle| {
                    let needle_str = needle.to_string_lossy();
                    val.contains(needle_str.as_ref())
                })
                .unwrap_or(false)
        });
        spawn_log(&format!(
            "{event} linker path={} resolved={} repo_root_set={} repo_root={:?} envp_null={} dyld_has_self={:?} dyld={:?} socket={:?} repo={:?}",
            path.to_string_lossy(),
            resolved,
            repo_root.is_some(),
            repo_root,
            envp.is_null(),
            dyld_has_self,
            dyld_value,
            socket_value,
            repo_value
        ));
    }

    fn should_inject_dyld_insert_libraries(path: &CStr) -> bool {
        if std::env::var_os(ENV_SOCKET).filter(|val| !val.is_empty()).is_none() {
            return false;
        }

        // Cargo (and some build scripts) sanitize DYLD_* vars for certain subprocesses (notably rustc).
        // Once we are running under AgentFS interpose, ensure the shim is re-injected for all spawned
        // processes so they observe overlay-only build artifacts (e.g. OUT_DIR/bindgen.rs).
        let _ = path;
        true
    }

    fn resolve_sandbox_tools_spawnp_path(path: &CStr) -> Option<CString> {
        let bytes = path.to_bytes();
        if bytes.is_empty() || bytes.contains(&b'/') {
            return None;
        }

        let tools_dir = std::env::var_os("AH_SANDBOX_TOOLS_DIR")?;
        let candidate = Path::new(&tools_dir).join("bin").join(OsStr::from_bytes(bytes));
        if candidate.exists() {
            CString::new(candidate.as_os_str().as_bytes()).ok()
        } else {
            None
        }
    }

    struct RewrittenArgv {
        _strings: Vec<CString>,
        argv: Vec<*const c_char>,
    }

    struct RewrittenEnvp {
        _strings: Vec<CString>,
        envp: Vec<*const c_char>,
    }

    extern "C" {
        static mut environ: *mut *mut c_char;
    }

    unsafe fn rewrite_envp_with_dyld_insert_libraries(
        envp: *const *const c_char,
    ) -> Option<RewrittenEnvp> {
        const MAX_ENV: usize = 8192;

        let injected = SELF_DYLD_INSERT_LIBRARIES
            .get()
            .and_then(|val| val.as_ref())
            .filter(|val| !val.is_empty())?;

        let socket_value = std::env::var_os(ENV_SOCKET).filter(|val| !val.is_empty());
        let branch_id_value = std::env::var_os(ENV_BRANCH_ID).filter(|val| !val.is_empty());
        let repo_root_value = std::env::var_os("AGENTFS_REPO_ROOT").filter(|val| !val.is_empty());
        let spawn_log_value = std::env::var_os(ENV_SPAWN_LOG).filter(|val| !val.is_empty());
        let spawn_bind_value = std::env::var_os(ENV_SPAWN_BIND).filter(|val| !val.is_empty());
        let trace_copyfile_value =
            std::env::var_os(ENV_TRACE_COPYFILE).filter(|val| !val.is_empty());
        let fail_fast_value = std::env::var_os(ENV_FAIL_FAST).filter(|val| !val.is_empty());
        let interpose_exe_value =
            std::env::var_os("AGENTFS_INTERPOSE_EXE").filter(|val| !val.is_empty());
        let runtime_dir_value =
            std::env::var_os("AGENTFS_INTERPOSE_RUNTIME_DIR").filter(|val| !val.is_empty());
        let backstore_root_value =
            std::env::var_os("AGENTFS_BACKSTORE_ROOT").filter(|val| !val.is_empty());
        let backstore_mode_value =
            std::env::var_os("AGENTFS_BACKSTORE_MODE").filter(|val| !val.is_empty());
        let backstore_native_value = std::env::var_os("AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS")
            .filter(|val| !val.is_empty());
        let cargo_target_dir_value =
            std::env::var_os("AGENTFS_CARGO_TARGET_DIR").filter(|val| !val.is_empty());

        let mut envp = envp;
        if envp.is_null() {
            envp = unsafe { environ as *const *const c_char };
        }
        if envp.is_null() {
            return None;
        }

        let injected_str = injected.to_string_lossy();
        let mut changed = false;
        let mut saw_dyld = false;
        let mut saw_socket = false;
        let mut saw_branch = false;
        let mut saw_repo_root = false;
        let mut saw_spawn_log = false;
        let mut saw_spawn_bind = false;
        let mut saw_trace_copyfile = false;
        let mut saw_fail_fast = false;
        let mut saw_interpose_exe = false;
        let mut saw_runtime_dir = false;
        let mut saw_backstore_root = false;
        let mut saw_backstore_mode = false;
        let mut saw_backstore_prefer = false;
        let mut saw_cargo_target_dir = false;
        let mut strings = Vec::new();
        let mut env_out: Vec<*const c_char> = Vec::new();

        for index in 0..MAX_ENV {
            let entry_ptr = unsafe { *envp.add(index) };
            if entry_ptr.is_null() {
                break;
            }

            let entry = unsafe { CStr::from_ptr(entry_ptr) };
            let bytes = entry.to_bytes();
            if bytes.starts_with(b"DYLD_INSERT_LIBRARIES=") {
                saw_dyld = true;
                let existing = &bytes[b"DYLD_INSERT_LIBRARIES=".len()..];
                let existing_str = String::from_utf8_lossy(existing);
                let already_present = existing_str.split(':').any(|part| part == injected_str);
                if already_present {
                    env_out.push(entry_ptr);
                    continue;
                }

                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"DYLD_INSERT_LIBRARIES=");
                new_val.extend_from_slice(injected.as_os_str().as_bytes());
                if !existing.is_empty() {
                    new_val.extend_from_slice(b":");
                    new_val.extend_from_slice(existing);
                }
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                } else {
                    env_out.push(entry_ptr);
                }
                continue;
            }

            if bytes.starts_with(b"AGENTFS_INTERPOSE_SOCKET=") {
                saw_socket = true;
                if let Some(socket_value) = socket_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_INTERPOSE_SOCKET=".len()..];
                    let want = socket_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_INTERPOSE_SOCKET=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_BRANCH_ID=") {
                saw_branch = true;
                if let Some(branch_id_value) = branch_id_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_BRANCH_ID=".len()..];
                    let want = branch_id_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_BRANCH_ID=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_REPO_ROOT=") {
                saw_repo_root = true;
                if let Some(repo_root_value) = repo_root_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_REPO_ROOT=".len()..];
                    let want = repo_root_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_REPO_ROOT=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_INTERPOSE_EXE=") {
                saw_interpose_exe = true;
                if let Some(interpose_exe_value) = interpose_exe_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_INTERPOSE_EXE=".len()..];
                    let want = interpose_exe_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_INTERPOSE_EXE=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_INTERPOSE_RUNTIME_DIR=") {
                saw_runtime_dir = true;
                if let Some(runtime_dir_value) = runtime_dir_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_INTERPOSE_RUNTIME_DIR=".len()..];
                    let want = runtime_dir_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_INTERPOSE_RUNTIME_DIR=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_INTERPOSE_SPAWN_LOG=") {
                saw_spawn_log = true;
                if let Some(spawn_log_value) = spawn_log_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_INTERPOSE_SPAWN_LOG=".len()..];
                    let want = spawn_log_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_INTERPOSE_SPAWN_LOG=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_INTERPOSE_SPAWN_BIND=") {
                saw_spawn_bind = true;
                if let Some(spawn_bind_value) = spawn_bind_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_INTERPOSE_SPAWN_BIND=".len()..];
                    let want = spawn_bind_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_INTERPOSE_SPAWN_BIND=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_INTERPOSE_TRACE_COPYFILE=") {
                saw_trace_copyfile = true;
                if let Some(trace_copyfile_value) = trace_copyfile_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_INTERPOSE_TRACE_COPYFILE=".len()..];
                    let want = trace_copyfile_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_INTERPOSE_TRACE_COPYFILE=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_BACKSTORE_ROOT=") {
                saw_backstore_root = true;
                if let Some(backstore_root_value) = backstore_root_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_BACKSTORE_ROOT=".len()..];
                    let want = backstore_root_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_BACKSTORE_ROOT=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_BACKSTORE_MODE=") {
                saw_backstore_mode = true;
                if let Some(backstore_mode_value) = backstore_mode_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_BACKSTORE_MODE=".len()..];
                    let want = backstore_mode_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_BACKSTORE_MODE=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS=") {
                saw_backstore_prefer = true;
                if let Some(backstore_native_value) = backstore_native_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS=".len()..];
                    let want = backstore_native_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_CARGO_TARGET_DIR=") {
                saw_cargo_target_dir = true;
                if let Some(cargo_target_dir_value) = cargo_target_dir_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_CARGO_TARGET_DIR=".len()..];
                    let want = cargo_target_dir_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_CARGO_TARGET_DIR=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            if bytes.starts_with(b"AGENTFS_INTERPOSE_FAIL_FAST=") {
                saw_fail_fast = true;
                if let Some(fail_fast_value) = fail_fast_value.as_ref() {
                    let existing = &bytes[b"AGENTFS_INTERPOSE_FAIL_FAST=".len()..];
                    let want = fail_fast_value.as_os_str().as_bytes();
                    if existing != want {
                        let mut new_val = Vec::new();
                        new_val.extend_from_slice(b"AGENTFS_INTERPOSE_FAIL_FAST=");
                        new_val.extend_from_slice(want);
                        if let Ok(cstring) = CString::new(new_val) {
                            strings.push(cstring);
                            env_out.push(strings.last().expect("just pushed").as_ptr());
                            changed = true;
                            continue;
                        }
                    }
                }
                env_out.push(entry_ptr);
                continue;
            }

            env_out.push(entry_ptr);
        }

        if !saw_dyld {
            let mut new_val = Vec::new();
            new_val.extend_from_slice(b"DYLD_INSERT_LIBRARIES=");
            new_val.extend_from_slice(injected.as_os_str().as_bytes());
            if let Ok(cstring) = CString::new(new_val) {
                strings.push(cstring);
                env_out.push(strings.last().expect("just pushed").as_ptr());
                changed = true;
            }
        }

        if !saw_socket {
            if let Some(socket_value) = socket_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_INTERPOSE_SOCKET=");
                new_val.extend_from_slice(socket_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_branch {
            if let Some(branch_id_value) = branch_id_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_BRANCH_ID=");
                new_val.extend_from_slice(branch_id_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_repo_root {
            if let Some(repo_root_value) = repo_root_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_REPO_ROOT=");
                new_val.extend_from_slice(repo_root_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_interpose_exe {
            if let Some(interpose_exe_value) = interpose_exe_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_INTERPOSE_EXE=");
                new_val.extend_from_slice(interpose_exe_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_runtime_dir {
            if let Some(runtime_dir_value) = runtime_dir_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_INTERPOSE_RUNTIME_DIR=");
                new_val.extend_from_slice(runtime_dir_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_spawn_log {
            if let Some(spawn_log_value) = spawn_log_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_INTERPOSE_SPAWN_LOG=");
                new_val.extend_from_slice(spawn_log_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_spawn_bind {
            if let Some(spawn_bind_value) = spawn_bind_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_INTERPOSE_SPAWN_BIND=");
                new_val.extend_from_slice(spawn_bind_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_trace_copyfile {
            if let Some(trace_copyfile_value) = trace_copyfile_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_INTERPOSE_TRACE_COPYFILE=");
                new_val.extend_from_slice(trace_copyfile_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_backstore_root {
            if let Some(backstore_root_value) = backstore_root_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_BACKSTORE_ROOT=");
                new_val.extend_from_slice(backstore_root_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_backstore_mode {
            if let Some(backstore_mode_value) = backstore_mode_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_BACKSTORE_MODE=");
                new_val.extend_from_slice(backstore_mode_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_backstore_prefer {
            if let Some(backstore_native_value) = backstore_native_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_BACKSTORE_PREFER_NATIVE_SNAPSHOTS=");
                new_val.extend_from_slice(backstore_native_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_cargo_target_dir {
            if let Some(cargo_target_dir_value) = cargo_target_dir_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_CARGO_TARGET_DIR=");
                new_val.extend_from_slice(cargo_target_dir_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !saw_fail_fast {
            if let Some(fail_fast_value) = fail_fast_value.as_ref() {
                let mut new_val = Vec::new();
                new_val.extend_from_slice(b"AGENTFS_INTERPOSE_FAIL_FAST=");
                new_val.extend_from_slice(fail_fast_value.as_os_str().as_bytes());
                if let Ok(cstring) = CString::new(new_val) {
                    strings.push(cstring);
                    env_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                }
            }
        }

        if !changed {
            return None;
        }

        env_out.push(ptr::null());
        Some(RewrittenEnvp {
            _strings: strings,
            envp: env_out,
        })
    }

    unsafe fn rewrite_ranlib_argv(argv: *const *const c_char) -> Option<RewrittenArgv> {
        const MAX_ARGS: usize = 4096;

        if argv.is_null() {
            return None;
        }

        let mut changed = false;
        let mut strings = Vec::new();
        let mut argv_out: Vec<*const c_char> = Vec::new();

        for index in 0..MAX_ARGS {
            let arg_ptr = unsafe { *argv.add(index) };
            if arg_ptr.is_null() {
                break;
            }

            let arg = unsafe { CStr::from_ptr(arg_ptr) };
            if index > 0 {
                if let Some(mapped) = map_arg_to_backstore_path(arg) {
                    strings.push(mapped);
                    argv_out.push(strings.last().expect("just pushed").as_ptr());
                    changed = true;
                    continue;
                }
            }

            argv_out.push(arg_ptr);
        }

        argv_out.push(ptr::null());

        if changed {
            Some(RewrittenArgv {
                _strings: strings,
                argv: argv_out,
            })
        } else {
            None
        }
    }

    fn map_arg_to_backstore_path(arg: &CStr) -> Option<CString> {
        let bytes = arg.to_bytes();
        if bytes.starts_with(b"-") || !bytes.starts_with(b"/") {
            return None;
        }

        let path_buf = PathBuf::from(OsStr::from_bytes(bytes));
        let normalized = normalize_tmp_prefix_path(&path_buf).unwrap_or_else(|| path_buf.clone());

        let candidate = resolve_backstore_path(&normalized)?;
        if !candidate.exists() {
            return None;
        }

        log_message(&format!(
            "spawn arg mapped {} -> {}",
            normalized.display(),
            candidate.display()
        ));
        CString::new(candidate.as_os_str().as_bytes()).ok()
    }

    unsafe fn agentfs_posix_spawn_impl<F>(
        call_next: &F,
        event: &str,
        pid: *mut libc::pid_t,
        path: *const c_char,
        file_actions: *const libc::posix_spawn_file_actions_t,
        attrp: *const libc::posix_spawnattr_t,
        argv: *const *const c_char,
        envp: *const *const c_char,
    ) -> c_int
    where
        F: Fn(
            *mut libc::pid_t,
            *const c_char,
            *const libc::posix_spawn_file_actions_t,
            *const libc::posix_spawnattr_t,
            *const *const c_char,
            *const *const c_char,
        ) -> c_int,
    {
        if path.is_null() {
            return call_next(pid, path, file_actions, attrp, argv, envp);
        }

        let c_path = unsafe { CStr::from_ptr(path) };
        let path_bytes = c_path.to_bytes();
        let file_name = path_bytes.rsplit(|byte| *byte == b'/').next().unwrap_or(path_bytes);
        let spawn_logging = spawn_log_enabled();
        let build_script_arg =
            spawn_logging.then(|| unsafe { find_build_script_arg(argv) }).flatten();
        let argv0 = spawn_logging.then(|| unsafe { find_argv0(argv) }).flatten();
        let output_arg = spawn_logging.then(|| unsafe { find_output_arg(argv) }).flatten();
        let trace_spawn_arg = trace_copyfile_enabled()
            .then(|| unsafe { find_trace_spawn_arg(argv) })
            .flatten();
        let emit_arg = spawn_logging.then(|| unsafe { find_flag_value(argv, b"--emit") }).flatten();
        let out_dir_arg =
            spawn_logging.then(|| unsafe { find_flag_value(argv, b"--out-dir") }).flatten();
        let crate_name_arg = spawn_logging
            .then(|| unsafe { find_flag_value(argv, b"--crate-name") })
            .flatten();
        let linker_arg = spawn_logging
            .then(|| unsafe { find_rustc_codegen_arg(argv, b"linker") })
            .flatten();
        let link_arg = spawn_logging
            .then(|| unsafe { find_rustc_codegen_arg(argv, b"link-arg") })
            .flatten();
        let is_spawn_target = is_spawn_log_target(c_path);
        let build_script_match = is_build_script_basename(file_name);
        if build_script_match {
            log_message(&format!(
                "interposing {event}({})",
                c_path.to_string_lossy()
            ));
        }
        log_linker_spawn(event, c_path, envp);
        let mut rewritten_argv = None;
        let argv_ptr = if is_ranlib_exec_path(c_path) {
            if let Some(rewrite) = unsafe { rewrite_ranlib_argv(argv) } {
                let argv_ptr = rewrite.argv.as_ptr();
                rewritten_argv = Some(rewrite);
                argv_ptr
            } else {
                argv
            }
        } else {
            argv
        };
        let mut rewritten_envp = None;
        let envp_ptr = if should_inject_dyld_insert_libraries(c_path) {
            if let Some(rewrite) = unsafe { rewrite_envp_with_dyld_insert_libraries(envp) } {
                let envp_ptr = rewrite.envp.as_ptr();
                rewritten_envp = Some(rewrite);
                envp_ptr
            } else {
                envp
            }
        } else {
            envp
        };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let sip_state = if should_inject_dyld_insert_libraries(c_path) {
            SipRewriteState::from_c_path(path)
        } else {
            SipRewriteState {
                rewritten_path: None,
            }
        };
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let sip_state = ();
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        if spawn_log_enabled() && sip_state.rewritten_path.is_some() {
            let rewritten = sip_state
                .rewritten_path
                .as_ref()
                .map(|val| val.to_string_lossy().into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "{event} sip_rewrite {} -> {}",
                c_path.to_string_lossy(),
                rewritten
            ));
        }
        if spawn_logging && (build_script_match || build_script_arg.is_some()) {
            let arg_display = build_script_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let argv0_display = argv0
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let output_display = output_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let emit_display = emit_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let out_dir_display = out_dir_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let crate_name_display = crate_name_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let linker_display = linker_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let link_arg_display = link_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "{event} build-script path={} path_match={} argv0={} argv_match={} output={} emit={} out_dir={} crate_name={} linker={} link_arg={} envp_rewritten={}",
                c_path.to_string_lossy(),
                build_script_match,
                argv0_display,
                arg_display,
                output_display,
                emit_display,
                out_dir_display,
                crate_name_display,
                linker_display,
                link_arg_display,
                rewritten_envp.is_some()
            ));
        }
        if let Some(trace_arg) = trace_spawn_arg.as_ref() {
            let argv0_display = argv0
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let arg_display = String::from_utf8_lossy(trace_arg).into_owned();
            let output_display = output_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let emit_display = emit_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let out_dir_display = out_dir_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let crate_name_display = crate_name_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let linker_display = linker_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            let link_arg_display = link_arg
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "{event} trace-spawn path={} argv0={} arg_match={} output={} emit={} out_dir={} crate_name={} linker={} link_arg={} envp_rewritten={}",
                c_path.to_string_lossy(),
                argv0_display,
                arg_display,
                output_display,
                emit_display,
                out_dir_display,
                crate_name_display,
                linker_display,
                link_arg_display,
                rewritten_envp.is_some()
            ));
        }
        if trace_copyfile_enabled() && !is_spawn_target {
            let argv0_display = argv0
                .as_ref()
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .unwrap_or_else(|| "<none>".to_string());
            spawn_log(&format!(
                "{event} trace-unknown path={} argv0={} envp_rewritten={}",
                c_path.to_string_lossy(),
                argv0_display,
                rewritten_envp.is_some()
            ));
        }

        let spawn_bind_branch = if spawn_bind_enabled() && !pid.is_null() {
            std::env::var_os(ENV_BRANCH_ID)
                .filter(|val| !val.is_empty())
                .and_then(|val| val.to_str().map(|s| s.to_owned()))
        } else {
            None
        };
        let spawn_bind_allowed = spawn_bind_branch.is_some()
            && std::env::var_os(ENV_SOCKET).filter(|val| !val.is_empty()).is_some()
            && c_path
                .to_bytes()
                .rsplit(|byte| *byte == b'/')
                .next()
                .and_then(|name| std::str::from_utf8(name).ok())
                .is_some_and(|name| !name.eq_ignore_ascii_case("agentfs-daemon"));

        let mut existing_flags: libc::c_short = 0;
        let mut caller_start_suspended = false;
        if spawn_bind_allowed
            && !attrp.is_null()
            && unsafe { libc::posix_spawnattr_getflags(attrp, &mut existing_flags) } == 0
        {
            caller_start_suspended =
                (existing_flags & (libc::POSIX_SPAWN_START_SUSPENDED as libc::c_short)) != 0;
        }

        let mut spawn_attr = unsafe { std::mem::zeroed::<libc::posix_spawnattr_t>() };
        let mut spawn_attr_inited = false;
        let mut should_sigcont = false;
        let attr_ptr = if spawn_bind_allowed && !caller_start_suspended {
            let init_rc = unsafe { libc::posix_spawnattr_init(&mut spawn_attr) };
            if init_rc == 0 {
                spawn_attr_inited = true;

                if !attrp.is_null() {
                    let mut pgroup: libc::pid_t = 0;
                    if unsafe { libc::posix_spawnattr_getpgroup(attrp, &mut pgroup) } == 0 {
                        let _ = unsafe { libc::posix_spawnattr_setpgroup(&mut spawn_attr, pgroup) };
                    }

                    let mut sigdefault: libc::sigset_t = unsafe { std::mem::zeroed() };
                    if unsafe { libc::posix_spawnattr_getsigdefault(attrp, &mut sigdefault) } == 0 {
                        let _ = unsafe {
                            libc::posix_spawnattr_setsigdefault(&mut spawn_attr, &sigdefault)
                        };
                    }

                    let mut sigmask: libc::sigset_t = unsafe { std::mem::zeroed() };
                    if unsafe { libc::posix_spawnattr_getsigmask(attrp, &mut sigmask) } == 0 {
                        let _ =
                            unsafe { libc::posix_spawnattr_setsigmask(&mut spawn_attr, &sigmask) };
                    }
                }

                let flags = existing_flags | (libc::POSIX_SPAWN_START_SUSPENDED as libc::c_short);
                let set_rc = unsafe { libc::posix_spawnattr_setflags(&mut spawn_attr, flags) };
                if set_rc == 0 {
                    should_sigcont = true;
                    &spawn_attr as *const _
                } else {
                    attrp
                }
            } else {
                attrp
            }
        } else {
            attrp
        };
        if is_spawn_log_target(c_path) {
            let dyld_self = SELF_DYLD_INSERT_LIBRARIES
                .get()
                .and_then(|val| val.as_ref())
                .map(|val| val.to_string_lossy().into_owned());
            spawn_log(&format!(
                "{event} {} envp_rewritten={} dyld_self={:?} socket={:?} branch={:?}",
                c_path.to_string_lossy(),
                rewritten_envp.is_some(),
                dyld_self,
                std::env::var_os(ENV_SOCKET),
                std::env::var_os(ENV_BRANCH_ID)
            ));
        }
        if let Some(mapped) = resolve_backstore_exec_path(c_path) {
            let rc = call_next(
                pid,
                mapped.as_ptr(),
                file_actions,
                attr_ptr,
                argv_ptr,
                envp_ptr,
            );
            if spawn_attr_inited {
                unsafe { libc::posix_spawnattr_destroy(&mut spawn_attr) };
            }
            if rc == 0 && spawn_bind_allowed {
                let child_pid = unsafe { *pid } as u32;
                if let Some(branch_id) = spawn_bind_branch.as_deref() {
                    if let Err(err) = send_branch_bind_request(branch_id, child_pid) {
                        log_message(&format!(
                            "branch_bind failed for {event} pid={} child_pid={} exe={} branch={}: {}",
                            std::process::id(),
                            child_pid,
                            c_path.to_string_lossy(),
                            branch_id,
                            err
                        ));
                        if spawn_log_enabled() && is_spawn_log_target(c_path) {
                            spawn_log(&format!(
                                "spawn branch_bind failed child_pid={} branch={} err={}",
                                child_pid, branch_id, err
                            ));
                        }
                    } else if spawn_log_enabled() && is_spawn_log_target(c_path) {
                        spawn_log(&format!(
                            "spawn branch_bind ok child_pid={} branch={}",
                            child_pid, branch_id
                        ));
                    }
                }

                if should_sigcont {
                    let _ = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGCONT) };
                }
            }
            return rc;
        }
        if let Some(mapped) = resolve_cargo_target_dir_alias(c_path) {
            let rc = call_next(
                pid,
                mapped.as_ptr(),
                file_actions,
                attr_ptr,
                argv_ptr,
                envp_ptr,
            );
            if spawn_attr_inited {
                unsafe { libc::posix_spawnattr_destroy(&mut spawn_attr) };
            }
            if rc == 0 && spawn_bind_allowed {
                let child_pid = unsafe { *pid } as u32;
                if let Some(branch_id) = spawn_bind_branch.as_deref() {
                    if let Err(err) = send_branch_bind_request(branch_id, child_pid) {
                        log_message(&format!(
                            "branch_bind failed for {event} pid={} child_pid={} exe={} branch={}: {}",
                            std::process::id(),
                            child_pid,
                            c_path.to_string_lossy(),
                            branch_id,
                            err
                        ));
                        if spawn_log_enabled() && is_spawn_log_target(c_path) {
                            spawn_log(&format!(
                                "spawn branch_bind failed child_pid={} branch={} err={}",
                                child_pid, branch_id, err
                            ));
                        }
                    } else if spawn_log_enabled() && is_spawn_log_target(c_path) {
                        spawn_log(&format!(
                            "spawn branch_bind ok child_pid={} branch={}",
                            child_pid, branch_id
                        ));
                    }
                }

                if should_sigcont {
                    let _ = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGCONT) };
                }
            }
            return rc;
        }

        let _ = rewritten_argv;
        let _ = rewritten_envp;
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let spawn_path = sip_state.path_ptr().unwrap_or(path);
        #[cfg(not(any(target_os = "macos", target_os = "ios")))]
        let spawn_path = path;
        let rc = call_next(pid, spawn_path, file_actions, attr_ptr, argv_ptr, envp_ptr);
        if spawn_attr_inited {
            unsafe { libc::posix_spawnattr_destroy(&mut spawn_attr) };
        }
        if rc == 0 && spawn_bind_allowed {
            let child_pid = unsafe { *pid } as u32;
            if let Some(branch_id) = spawn_bind_branch.as_deref() {
                if let Err(err) = send_branch_bind_request(branch_id, child_pid) {
                    log_message(&format!(
                        "branch_bind failed for {event} pid={} child_pid={} exe={} branch={}: {}",
                        std::process::id(),
                        child_pid,
                        c_path.to_string_lossy(),
                        branch_id,
                        err
                    ));
                    if spawn_log_enabled() && is_spawn_log_target(c_path) {
                        spawn_log(&format!(
                            "spawn branch_bind failed child_pid={} branch={} err={}",
                            child_pid, branch_id, err
                        ));
                    }
                } else if spawn_log_enabled() && is_spawn_log_target(c_path) {
                    spawn_log(&format!(
                        "spawn branch_bind ok child_pid={} branch={}",
                        child_pid, branch_id
                    ));
                }
            }

            if should_sigcont {
                let _ = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGCONT) };
            }
        }
        rc
    }

    /// Interposed posix_spawn function
    stackable_hooks::hook! {
        unsafe fn posix_spawn(
            pid: *mut libc::pid_t,
            path: *const c_char,
            file_actions: *const libc::posix_spawn_file_actions_t,
            attrp: *const libc::posix_spawnattr_t,
            argv: *const *const c_char,
            envp: *const *const c_char
        ) -> c_int => my_posix_spawn {
            let call_next = |pid, path, file_actions, attrp, argv, envp| {
                stackable_hooks::call_next!(pid, path, file_actions, attrp, argv, envp)
            };
            agentfs_posix_spawn_impl(
                &call_next,
                "posix_spawn",
                pid,
                path,
                file_actions,
                attrp,
                argv,
                envp,
            )
        }
    }

    /// Interposed __posix_spawn function
    stackable_hooks::hook! {
        unsafe fn __posix_spawn(
            pid: *mut libc::pid_t,
            path: *const c_char,
            file_actions: *const libc::posix_spawn_file_actions_t,
            attrp: *const libc::posix_spawnattr_t,
            argv: *const *const c_char,
            envp: *const *const c_char
        ) -> c_int => my___posix_spawn {
            let call_next = |pid, path, file_actions, attrp, argv, envp| {
                stackable_hooks::call_next!(pid, path, file_actions, attrp, argv, envp)
            };
            agentfs_posix_spawn_impl(
                &call_next,
                "__posix_spawn",
                pid,
                path,
                file_actions,
                attrp,
                argv,
                envp,
            )
        }
    }

    /// Interposed posix_spawnp function
    stackable_hooks::hook! {
        unsafe fn posix_spawnp(
            pid: *mut libc::pid_t,
            path: *const c_char,
            file_actions: *const libc::posix_spawn_file_actions_t,
            attrp: *const libc::posix_spawnattr_t,
            argv: *const *const c_char,
            envp: *const *const c_char
        ) -> c_int => my_posix_spawnp {
            if path.is_null() {
                return stackable_hooks::call_next!(pid, path, file_actions, attrp, argv, envp);
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let path_bytes = c_path.to_bytes();
            let file_name = path_bytes
                .rsplit(|byte| *byte == b'/')
                .next()
                .unwrap_or(path_bytes);
            let spawn_logging = spawn_log_enabled();
            let build_script_arg =
                spawn_logging.then(|| unsafe { find_build_script_arg(argv) }).flatten();
            let argv0 = spawn_logging.then(|| unsafe { find_argv0(argv) }).flatten();
            let output_arg = spawn_logging.then(|| unsafe { find_output_arg(argv) }).flatten();
            let emit_arg =
                spawn_logging.then(|| unsafe { find_flag_value(argv, b"--emit") }).flatten();
            let out_dir_arg =
                spawn_logging.then(|| unsafe { find_flag_value(argv, b"--out-dir") }).flatten();
            let crate_name_arg =
                spawn_logging.then(|| unsafe { find_flag_value(argv, b"--crate-name") }).flatten();
            let linker_arg = spawn_logging
                .then(|| unsafe { find_rustc_codegen_arg(argv, b"linker") })
                .flatten();
            let link_arg = spawn_logging
                .then(|| unsafe { find_rustc_codegen_arg(argv, b"link-arg") })
                .flatten();
            let trace_spawn_arg =
                trace_copyfile_enabled().then(|| unsafe { find_trace_spawn_arg(argv) }).flatten();
            let is_spawn_target = is_spawn_log_target(c_path);
            let build_script_match = is_build_script_basename(file_name);
            if build_script_match {
                log_message(&format!("interposing posix_spawnp({})", c_path.to_string_lossy()));
            }
            let sandbox_spawnp_path = if should_inject_dyld_insert_libraries(c_path) {
                resolve_sandbox_tools_spawnp_path(c_path)
            } else {
                None
            };
            if spawn_log_enabled() && sandbox_spawnp_path.is_some() {
                let rewritten = sandbox_spawnp_path
                    .as_ref()
                    .map(|val| val.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                spawn_log(&format!(
                    "posix_spawnp sandbox_tools_rewrite {} -> {}",
                    c_path.to_string_lossy(),
                    rewritten
                ));
            }
            let log_path = sandbox_spawnp_path.as_deref().unwrap_or(c_path);
            log_linker_spawn("posix_spawnp", log_path, envp);
            let mut rewritten_argv = None;
            let argv_ptr = if is_ranlib_exec_path(c_path) {
                if let Some(rewrite) = unsafe { rewrite_ranlib_argv(argv) } {
                    let argv_ptr = rewrite.argv.as_ptr();
                    rewritten_argv = Some(rewrite);
                    argv_ptr
                } else {
                    argv
                }
            } else {
                argv
            };
            let mut rewritten_envp = None;
            let envp_ptr = if should_inject_dyld_insert_libraries(c_path) {
                if let Some(rewrite) = unsafe { rewrite_envp_with_dyld_insert_libraries(envp) } {
                    let envp_ptr = rewrite.envp.as_ptr();
                    rewritten_envp = Some(rewrite);
                    envp_ptr
                } else {
                    envp
                }
            } else {
                envp
            };
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            let sip_state = if should_inject_dyld_insert_libraries(c_path) {
                SipRewriteState::from_c_path(path)
            } else {
                SipRewriteState { rewritten_path: None }
            };
            #[cfg(not(any(target_os = "macos", target_os = "ios")))]
            let sip_state = ();
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            if spawn_log_enabled() && sip_state.rewritten_path.is_some() {
                let rewritten = sip_state
                    .rewritten_path
                    .as_ref()
                    .map(|val| val.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                spawn_log(&format!(
                    "posix_spawnp sip_rewrite {} -> {}",
                    c_path.to_string_lossy(),
                    rewritten
                ));
            }
            if spawn_logging && (build_script_match || build_script_arg.is_some()) {
                let arg_display = build_script_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let argv0_display = argv0
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let output_display = output_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let emit_display = emit_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let out_dir_display = out_dir_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let crate_name_display = crate_name_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let linker_display = linker_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let link_arg_display = link_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                spawn_log(&format!(
                    "posix_spawnp build-script path={} path_match={} argv0={} argv_match={} output={} emit={} out_dir={} crate_name={} linker={} link_arg={} envp_rewritten={}",
                    c_path.to_string_lossy(),
                    build_script_match,
                    argv0_display,
                    arg_display,
                    output_display,
                    emit_display,
                    out_dir_display,
                    crate_name_display,
                    linker_display,
                    link_arg_display,
                    rewritten_envp.is_some()
                ));
            }
            if let Some(trace_arg) = trace_spawn_arg.as_ref() {
                let argv0_display = argv0
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let arg_display = String::from_utf8_lossy(trace_arg).into_owned();
                let output_display = output_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let emit_display = emit_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let out_dir_display = out_dir_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let crate_name_display = crate_name_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let linker_display = linker_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                let link_arg_display = link_arg
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                spawn_log(&format!(
                    "posix_spawnp trace-spawn path={} argv0={} arg_match={} output={} emit={} out_dir={} crate_name={} linker={} link_arg={} envp_rewritten={}",
                    c_path.to_string_lossy(),
                    argv0_display,
                    arg_display,
                    output_display,
                    emit_display,
                    out_dir_display,
                    crate_name_display,
                    linker_display,
                    link_arg_display,
                    rewritten_envp.is_some()
                ));
            }
            if trace_copyfile_enabled() && !is_spawn_target {
                let argv0_display = argv0
                    .as_ref()
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .unwrap_or_else(|| "<none>".to_string());
                spawn_log(&format!(
                    "posix_spawnp trace-unknown path={} argv0={} envp_rewritten={}",
                    c_path.to_string_lossy(),
                    argv0_display,
                    rewritten_envp.is_some()
                ));
            }

            let spawn_bind_branch = if spawn_bind_enabled() && !pid.is_null() {
                std::env::var_os(ENV_BRANCH_ID)
                    .filter(|val| !val.is_empty())
                    .and_then(|val| val.to_str().map(|s| s.to_owned()))
            } else {
                None
            };
            let spawn_bind_allowed = spawn_bind_branch.is_some()
                && std::env::var_os(ENV_SOCKET)
                    .filter(|val| !val.is_empty())
                    .is_some()
                && c_path
                    .to_bytes()
                    .rsplit(|byte| *byte == b'/')
                    .next()
                    .and_then(|name| std::str::from_utf8(name).ok())
                    .is_some_and(|name| !name.eq_ignore_ascii_case("agentfs-daemon"));

            let mut existing_flags: libc::c_short = 0;
            let mut caller_start_suspended = false;
            if spawn_bind_allowed
                && !attrp.is_null()
                && unsafe { libc::posix_spawnattr_getflags(attrp, &mut existing_flags) } == 0
            {
                caller_start_suspended = (existing_flags
                    & (libc::POSIX_SPAWN_START_SUSPENDED as libc::c_short))
                    != 0;
            }

            let mut spawn_attr = unsafe { std::mem::zeroed::<libc::posix_spawnattr_t>() };
            let mut spawn_attr_inited = false;
            let mut should_sigcont = false;
            let attr_ptr = if spawn_bind_allowed && !caller_start_suspended {
                let init_rc = unsafe { libc::posix_spawnattr_init(&mut spawn_attr) };
                if init_rc == 0 {
                    spawn_attr_inited = true;

                    if !attrp.is_null() {
                        let mut pgroup: libc::pid_t = 0;
                        if unsafe { libc::posix_spawnattr_getpgroup(attrp, &mut pgroup) } == 0 {
                            let _ = unsafe { libc::posix_spawnattr_setpgroup(&mut spawn_attr, pgroup) };
                        }

                        let mut sigdefault: libc::sigset_t = unsafe { std::mem::zeroed() };
                        if unsafe { libc::posix_spawnattr_getsigdefault(attrp, &mut sigdefault) } == 0 {
                            let _ = unsafe { libc::posix_spawnattr_setsigdefault(&mut spawn_attr, &sigdefault) };
                        }

                        let mut sigmask: libc::sigset_t = unsafe { std::mem::zeroed() };
                        if unsafe { libc::posix_spawnattr_getsigmask(attrp, &mut sigmask) } == 0 {
                            let _ = unsafe { libc::posix_spawnattr_setsigmask(&mut spawn_attr, &sigmask) };
                        }
                    }

                    let flags = existing_flags | (libc::POSIX_SPAWN_START_SUSPENDED as libc::c_short);
                    let set_rc = unsafe { libc::posix_spawnattr_setflags(&mut spawn_attr, flags) };
                    if set_rc == 0 {
                        should_sigcont = true;
                        &spawn_attr as *const _
                    } else {
                        attrp
                    }
                } else {
                    attrp
                }
            } else {
                attrp
            };
            if is_spawn_log_target(c_path) {
                let dyld_self = SELF_DYLD_INSERT_LIBRARIES
                    .get()
                    .and_then(|val| val.as_ref())
                    .map(|val| val.to_string_lossy().into_owned());
                spawn_log(&format!(
                    "posix_spawnp {} envp_rewritten={} dyld_self={:?} socket={:?} branch={:?}",
                    c_path.to_string_lossy(),
                    rewritten_envp.is_some(),
                    dyld_self,
                    std::env::var_os(ENV_SOCKET),
                    std::env::var_os(ENV_BRANCH_ID)
                ));
            }
            if let Some(mapped) = resolve_backstore_exec_path(c_path) {
                let rc = stackable_hooks::call_next!(pid, mapped.as_ptr(), file_actions, attr_ptr, argv_ptr, envp_ptr);
                if spawn_attr_inited {
                    unsafe { libc::posix_spawnattr_destroy(&mut spawn_attr) };
                }
                if rc == 0 && spawn_bind_allowed {
                    let child_pid = unsafe { *pid } as u32;
                    if let Some(branch_id) = spawn_bind_branch.as_deref() {
                        if let Err(err) = send_branch_bind_request(branch_id, child_pid) {
                            log_message(&format!(
                                "branch_bind failed for posix_spawnp pid={} child_pid={} exe={} branch={}: {}",
                                std::process::id(),
                                child_pid,
                                c_path.to_string_lossy(),
                                branch_id,
                                err
                            ));
                            if spawn_log_enabled() && is_spawn_log_target(c_path) {
                                spawn_log(&format!(
                                    "spawnp branch_bind failed child_pid={} branch={} err={}",
                                    child_pid, branch_id, err
                                ));
                            }
                        } else if spawn_log_enabled() && is_spawn_log_target(c_path) {
                            spawn_log(&format!(
                                "spawnp branch_bind ok child_pid={} branch={}",
                                child_pid, branch_id
                            ));
                        }
                    }

                    if should_sigcont {
                        let _ = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGCONT) };
                    }
                }
                return rc;
            }
            if let Some(mapped) = resolve_cargo_target_dir_alias(c_path) {
                let rc = stackable_hooks::call_next!(pid, mapped.as_ptr(), file_actions, attr_ptr, argv_ptr, envp_ptr);
                if spawn_attr_inited {
                    unsafe { libc::posix_spawnattr_destroy(&mut spawn_attr) };
                }
                if rc == 0 && spawn_bind_allowed {
                    let child_pid = unsafe { *pid } as u32;
                    if let Some(branch_id) = spawn_bind_branch.as_deref() {
                        if let Err(err) = send_branch_bind_request(branch_id, child_pid) {
                            log_message(&format!(
                                "branch_bind failed for posix_spawnp pid={} child_pid={} exe={} branch={}: {}",
                                std::process::id(),
                                child_pid,
                                c_path.to_string_lossy(),
                                branch_id,
                                err
                            ));
                            if spawn_log_enabled() && is_spawn_log_target(c_path) {
                                spawn_log(&format!(
                                    "spawnp branch_bind failed child_pid={} branch={} err={}",
                                    child_pid, branch_id, err
                                ));
                            }
                        } else if spawn_log_enabled() && is_spawn_log_target(c_path) {
                            spawn_log(&format!(
                                "spawnp branch_bind ok child_pid={} branch={}",
                                child_pid, branch_id
                            ));
                        }
                    }

                    if should_sigcont {
                        let _ = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGCONT) };
                    }
                }
                return rc;
            }

            let _ = rewritten_argv;
            let _ = rewritten_envp;
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            let mut spawn_path = sip_state.path_ptr().unwrap_or(path);
            #[cfg(not(any(target_os = "macos", target_os = "ios")))]
            let mut spawn_path = path;
            if let Some(rewrite) = sandbox_spawnp_path.as_ref() {
                spawn_path = rewrite.as_ptr();
            }
            let rc = stackable_hooks::call_next!(pid, spawn_path, file_actions, attr_ptr, argv_ptr, envp_ptr);
            if spawn_attr_inited {
                unsafe { libc::posix_spawnattr_destroy(&mut spawn_attr) };
            }
            if rc == 0 && spawn_bind_allowed {
                let child_pid = unsafe { *pid } as u32;
                if let Some(branch_id) = spawn_bind_branch.as_deref() {
                    if let Err(err) = send_branch_bind_request(branch_id, child_pid) {
                        log_message(&format!(
                            "branch_bind failed for posix_spawnp pid={} child_pid={} exe={} branch={}: {}",
                            std::process::id(),
                            child_pid,
                            c_path.to_string_lossy(),
                            branch_id,
                            err
                        ));
                        if spawn_log_enabled() && is_spawn_log_target(c_path) {
                            spawn_log(&format!(
                                "spawnp branch_bind failed child_pid={} branch={} err={}",
                                child_pid, branch_id, err
                            ));
                        }
                    } else if spawn_log_enabled() && is_spawn_log_target(c_path) {
                        spawn_log(&format!(
                            "spawnp branch_bind ok child_pid={} branch={}",
                            child_pid, branch_id
                        ));
                    }
                }

                if should_sigcont {
                    let _ = unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGCONT) };
                }
            }
            rc
        }
    }

    /// Interposed posix_spawn_file_actions_addchdir_np function
    stackable_hooks::hook! {
        unsafe fn posix_spawn_file_actions_addchdir_np(
            file_actions: *mut libc::posix_spawn_file_actions_t,
            path: *const c_char
        ) -> c_int => my_posix_spawn_file_actions_addchdir_np {
            if file_actions.is_null() || path.is_null() {
                return stackable_hooks::call_next!(file_actions, path);
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if let Some(mapped) = resolve_repo_fallback_path(c_path) {
                log_message(&format!(
                    "posix_spawn_file_actions_addchdir_np mapped {} -> {}",
                    c_path.to_string_lossy(),
                    mapped.to_string_lossy()
                ));
                return stackable_hooks::call_next!(file_actions, mapped.as_ptr());
            }

            stackable_hooks::call_next!(file_actions, path)
        }
    }

    stackable_hooks::hook! {
        unsafe fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void => my_dlopen {
            if path.is_null() {
                return stackable_hooks::call_next!(path, mode);
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            if c_path.to_bytes().starts_with(b"@") {
                return stackable_hooks::call_next!(path, mode);
            }

            let path_buf = PathBuf::from(OsStr::from_bytes(c_path.to_bytes()));
            let normalized = normalize_tmp_prefix_path(&path_buf).unwrap_or_else(|| path_buf.clone());

            // If the path exists on the host filesystem, dyld can resolve it directly.
            if normalized.exists() {
                return stackable_hooks::call_next!(path, mode);
            }

            // When Cargo writes to a host-owned `CARGO_TARGET_DIR`, map /target and repo_root/target
            // paths to the backing directory so dyld can load proc-macro dylibs.
            if let Some(mapped) = resolve_cargo_target_dir_alias(c_path) {
                let mapped_path = PathBuf::from(OsStr::from_bytes(mapped.as_bytes()));
                if mapped_path.exists() {
                    log_message(&format!(
                        "dlopen mapped {} -> {}",
                        c_path.to_string_lossy(),
                        mapped_path.display()
                    ));
                    return stackable_hooks::call_next!(mapped.as_ptr(), mode);
                }
            }

            // When AgentFS interpose stores build outputs inside the branch backstore (e.g. repo_root/target),
            // dyld bypasses file operation hooks. Redirect dlopen to the real backstore path.
            if let Some(candidate) = resolve_backstore_path(&normalized) {
                if candidate.exists() {
                    log_message(&format!(
                        "dlopen redirecting {} -> {}",
                        c_path.to_string_lossy(),
                        candidate.display()
                    ));
                    if let Ok(mapped) = CString::new(candidate.as_os_str().as_bytes()) {
                        return stackable_hooks::call_next!(mapped.as_ptr(), mode);
                    }
                }
            }

            stackable_hooks::call_next!(path, mode)
        }
    }

    /// Interposed creat function
    stackable_hooks::hook! {
        unsafe fn creat(path: *const c_char, mode: mode_t) -> c_int => my_creat {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let flags = libc::O_CREAT | libc::O_TRUNC | libc::O_WRONLY;

            log_message(&format!("interposing creat({}, {:#o})", c_path.to_string_lossy(), mode));

            if !should_forward_path_to_agentfs(c_path) {
                return stackable_hooks::call_next!(path, mode);
            }

            match send_fd_open_request(c_path, flags, mode) {
                Ok(fd) => {
                    log_message(&format!("fd_open succeeded, returning fd {}", fd));
                    fd as c_int
                }
                Err(err) => {
                    let fail_fast =
                        std::env::var_os(ENV_FAIL_FAST).map(|s| s == "1").unwrap_or(false);
                    let message = format!(
                        "fd_open failed for creat({}, {:#o}): {}; no syscall fallback",
                        c_path.to_string_lossy(),
                        mode,
                        err
                    );
                    if trace_copyfile_enabled() || fail_fast {
                        log_message_force(&message);
                    } else {
                        log_message(&message);
                    }
                    unsafe { *libc::__error() = err.errno_or(libc::EIO) };
                    -1
                }
            }
        }
    }

    /// Interposed fopen function
    stackable_hooks::hook! {
        unsafe fn fopen(filename: *const c_char, mode: *const c_char) -> *mut libc::FILE => my_fopen {
            log_message("interposing fopen() - not yet implemented, falling back to original");

            // For now, fall back to original
            stackable_hooks::call_next!(filename, mode)
        }
    }

    /// Interposed freopen function
    stackable_hooks::hook! {
        unsafe fn freopen(filename: *const c_char, mode: *const c_char, stream: *mut libc::FILE) -> *mut libc::FILE => my_freopen {
            log_message("interposing freopen() - not yet implemented, falling back to original");

            // For now, fall back to original
            stackable_hooks::call_next!(filename, mode, stream)
        }
    }

    /// Interposed opendir function
    stackable_hooks::hook! {
        unsafe fn opendir(dirname: *const c_char) -> *mut libc::DIR => my_opendir {
            if dirname.is_null() {
                return std::ptr::null_mut();
            }

            let c_path = unsafe { CStr::from_ptr(dirname) };
            log_message(&format!("interposing opendir({})", c_path.to_string_lossy()));

            let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_path = resolved_path.as_deref().unwrap_or(c_path);

            if !should_forward_path_to_agentfs(daemon_path) {
                return stackable_hooks::call_next!(dirname);
            }

            // Try to create directory handle with AgentFS entries
            match send_dir_open_request(daemon_path) {
                Ok(fscore_handle) => {
                    log_message(&format!("FsCore returned directory handle {}", fscore_handle));
                    {
                        FSCODE_DIR_HANDLES.lock().unwrap().insert(fscore_handle);
                        FSCODE_DIR_ENTRIES.lock().unwrap().entry(fscore_handle).or_default();
                    }
                    // Return the FsCore handle directly as a DIR pointer
                    // This is safe because we're intercepting all directory operations
                    let dir_ptr = fscore_handle as *mut libc::DIR;
                    log_message(&format!("returning FsCore DIR pointer: {:?}", dir_ptr));
                    dir_ptr
                }
                Err(err) => {
                    if agentfs_error_is_not_found(&err) {
                        log_message(&format!(
                            "failed to create AgentFS directory handle: {}, returning ENOENT",
                            err
                        ));
                        unsafe { *libc::__error() = libc::ENOENT };
                        return std::ptr::null_mut();
                    }
                    log_message(&format!(
                        "failed to create AgentFS directory handle: {}, falling back to original",
                        err
                    ));
                    // Fall back to original function
                    stackable_hooks::call_next!(dirname)
                }
            }
        }
    }

    /// Interposed fdopendir function
    stackable_hooks::hook! {
        unsafe fn fdopendir(fd: c_int) -> *mut libc::DIR => my_fdopendir {
            log_message(&format!("interposing fdopendir({}) - not yet implemented, falling back to original", fd));

            // For now, fall back to original
            stackable_hooks::call_next!(fd)
        }
    }

    /// Interposed dirfd function
    stackable_hooks::hook! {
        unsafe fn dirfd(dirp: *mut libc::DIR) -> c_int => my_dirfd {
            log_message(&format!("interposing dirfd({:?})", dirp));

            let fscore_handle = dirp as u64;
            if !is_fscore_dir_handle(fscore_handle) {
                return stackable_hooks::call_next!(dirp);
            }

            unsafe { *libc::__error() = libc::EBADF };
            -1
        }
    }

    /// Interposed readdir function
    stackable_hooks::hook! {
        unsafe fn readdir(dirp: *mut libc::DIR) -> *mut libc::dirent => my_readdir {
            log_message(&format!("interposing readdir({:?})", dirp));

            let fscore_handle = dirp as u64;
            if !is_fscore_dir_handle(fscore_handle) {
                return stackable_hooks::call_next!(dirp);
            }

            thread_local! {
                static READDIR_ENTRY: std::cell::UnsafeCell<libc::dirent> =
                    const { std::cell::UnsafeCell::new(unsafe { mem::zeroed() }) };
            }

            READDIR_ENTRY.with(|slot| {
                let entry_ptr = slot.get();
                match next_dir_entry(fscore_handle) {
                    Ok(Some(entry)) => {
                        match write_dirent(entry_ptr, &entry) {
                            Ok(()) => entry_ptr,
                            Err(err) => {
                                log_message(&format!("readdir: failed to populate dirent: {}", err));
                                unsafe { *libc::__error() = libc::EIO };
                                std::ptr::null_mut()
                            }
                        }
                    }
                    Ok(None) => {
                        log_message("readdir: reached end of directory");
                        std::ptr::null_mut()
                    }
                    Err(err) => {
                        log_message(&format!("dir_read failed: {}", err));
                        unsafe { *libc::__error() = libc::EIO };
                        std::ptr::null_mut()
                    }
                }
            })
        }
    }

    /// Interposed readdir_r function
    stackable_hooks::hook! {
        unsafe fn readdir_r(dirp: *mut libc::DIR, entry: *mut libc::dirent, result: *mut *mut libc::dirent) -> c_int => my_readdir_r {
            log_message(&format!("interposing readdir_r({:?})", dirp));

            let fscore_handle = dirp as u64;
            if !is_fscore_dir_handle(fscore_handle) {
                return stackable_hooks::call_next!(dirp, entry, result);
            }

            if result.is_null() {
                return libc::EINVAL;
            }

            match next_dir_entry(fscore_handle) {
                Ok(Some(next_entry)) => {
                    if let Err(err) = write_dirent(entry, &next_entry) {
                        log_message(&format!("readdir_r: failed to populate dirent: {}", err));
                        unsafe { *result = std::ptr::null_mut(); }
                        return libc::EIO;
                    }
                    unsafe { *result = entry; }
                    0
                }
                Ok(None) => {
                    unsafe { *result = std::ptr::null_mut(); }
                    0
                }
                Err(err) => {
                    log_message(&format!("dir_read failed: {}", err));
                    unsafe { *result = std::ptr::null_mut(); }
                    libc::EIO
                }
            }
        }
    }

    /// Interposed closedir function
    stackable_hooks::hook! {
        unsafe fn closedir(dirp: *mut libc::DIR) -> c_int => my_closedir {
            log_message(&format!("interposing closedir({:?})", dirp));

            let fscore_handle = dirp as u64;
            if !is_fscore_dir_handle(fscore_handle) {
                return stackable_hooks::call_next!(dirp);
            }

            // Send DirClose request to FsCore
            match send_dir_close_request(fscore_handle) {
                Ok(()) => {
                    log_message(&format!("FsCore closedir succeeded for handle {}", fscore_handle));
                    FSCODE_DIR_HANDLES.lock().unwrap().remove(&fscore_handle);
                    clear_cached_dir_entries(fscore_handle);
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("dir_close failed: {}", err));
                    FSCODE_DIR_HANDLES.lock().unwrap().remove(&fscore_handle);
                    clear_cached_dir_entries(fscore_handle);
                    unsafe { *libc::__error() = libc::EIO };
                    -1
                }
            }
        }
    }

    /// Interposed readlink function
    stackable_hooks::hook! {
        unsafe fn readlink(pathname: *const c_char, buf: *mut c_char, bufsiz: libc::size_t) -> libc::ssize_t => my_readlink {
            if pathname.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(pathname) };
            log_message(&format!("interposing readlink({}, bufsiz={})", c_path.to_string_lossy(), bufsiz));

            if !should_forward_path_to_agentfs(c_path) {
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
                    log_message(&format!("readlink failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(pathname, buf, bufsiz)
                }
            }
        }
    }

    /// Interposed readlinkat function
    stackable_hooks::hook! {
        unsafe fn readlinkat(dirfd: c_int, pathname: *const c_char, buf: *mut c_char, bufsiz: libc::size_t) -> libc::ssize_t => my_readlinkat {
            if pathname.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(pathname) };
            log_message(&format!("interposing readlinkat({}, {}, bufsiz={}) - not yet implemented, falling back to original", dirfd, c_path.to_string_lossy(), bufsiz));

            // For now, fall back to original
            stackable_hooks::call_next!(dirfd, pathname, buf, bufsiz)
        }
    }

    // Note: _INODE64 variants are not implemented as they require symbol names with '$'
    // which is not valid in Rust function names. The base functions handle the common case.

    /// Send stat request and receive file status
    fn send_stat_request(path: &CStr) -> Result<StatData, String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::stat(path_str);

        send_request(request, |response| match response {
            Response::Stat(stat_response) => {
                log_message("received stat response");
                Some(stat_response.stat)
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send lstat request and receive file status (without following symlinks)
    fn send_lstat_request(path: &CStr) -> Result<StatData, String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::lstat(path_str);

        send_request(request, |response| match response {
            Response::Lstat(lstat_response) => {
                log_message("received lstat response");
                Some(lstat_response.stat)
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send fstat request and receive file status for open file descriptor
    fn send_fstat_request(fd: c_int) -> Result<StatData, String> {
        let request = Request::fstat(fd as u32);

        send_request(request, |response| match response {
            Response::Fstat(fstat_response) => {
                log_message(&format!("received fstat response for fd {}", fd));
                Some(fstat_response.stat)
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send fstatat request and receive file status relative to directory fd
    fn send_fstatat_request(dirfd: c_int, path: &CStr, flags: c_int) -> Result<StatData, String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let request = Request::fstatat(path_str.clone(), flags as u32);

        send_request(request, |response| match response {
            Response::Fstatat(fstatat_response) => {
                log_message(&format!(
                    "received fstatat response for resolved path {}",
                    path_str
                ));
                Some(fstatat_response.stat)
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send chown request to change file owner and group
    fn send_chown_request(path: &CStr, uid: uid_t, gid: gid_t) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::chown(path_str, uid, gid);

        send_request(request, |response| match response {
            Response::Chown(_) => {
                log_message("received chown response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send lchown request to change file owner and group (without following symlinks)
    fn send_lchown_request(path: &CStr, uid: uid_t, gid: gid_t) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::lchown(path_str, uid, gid);

        send_request(request, |response| match response {
            Response::Lchown(_) => {
                log_message("received lchown response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send fchown request to change file owner and group by file descriptor
    fn send_fchown_request(fd: c_int, uid: uid_t, gid: gid_t) -> Result<(), String> {
        let request = Request::fchown(fd as u32, uid, gid);

        send_request(request, |response| match response {
            Response::Fchown(_) => {
                log_message(&format!("received fchown response for fd {}", fd));
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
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
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send chmod request to change file mode
    fn send_chmod_request(path: &CStr, mode: mode_t) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::chmod(path_str, mode as u32);

        send_request(request, |response| match response {
            Response::Chmod(_) => {
                log_message("received chmod response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send fchmod request to change file mode by file descriptor
    fn send_fchmod_request(fd: c_int, mode: mode_t) -> Result<(), String> {
        let request = Request::fchmod(fd as u32, mode as u32);

        send_request(request, |response| match response {
            Response::Fchmod(_) => {
                log_message(&format!("received fchmod response for fd {}", fd));
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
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
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send statfs request to get filesystem statistics
    fn send_statfs_request(path: &CStr) -> Result<StatfsData, String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::statfs(path_str);

        send_request(request, |response| match response {
            Response::Statfs(statfs_response) => {
                log_message("received statfs response");
                Some(statfs_response.statfs)
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send fstatfs request to get filesystem statistics by file descriptor
    fn send_fstatfs_request(fd: c_int) -> Result<StatfsData, String> {
        let request = Request::fstatfs(fd as u32);

        send_request(request, |response| match response {
            Response::Fstatfs(fstatfs_response) => {
                log_message(&format!("received fstatfs response for fd {}", fd));
                Some(fstatfs_response.statfs)
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send truncate request to change file size
    fn send_truncate_request(path: &CStr, length: off_t) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::truncate(path_str, length as u64);

        send_request(request, |response| match response {
            Response::Truncate(_) => {
                log_message("received truncate response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send ftruncate request to change file size by file descriptor
    fn send_ftruncate_request(fd: c_int, length: off_t) -> Result<(), String> {
        let request = Request::ftruncate(fd as u32, length as u64);

        send_request(request, |response| match response {
            Response::Ftruncate(_) => {
                log_message(&format!("received ftruncate response for fd {}", fd));
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send utimes request to change file access and modification times
    fn send_utimes_request(path: &CStr, times: Option<&[timespec; 2]>) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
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
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send futimes request to change file access and modification times by file descriptor
    fn send_futimes_request(fd: c_int, times: Option<&[timespec; 2]>) -> Result<(), String> {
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
        let request = Request::futimes(fd as u32, times_data);

        send_request(request, |response| match response {
            Response::Futimes(_) => {
                log_message(&format!("received futimes response for fd {}", fd));
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send utimensat request to change file access and modification times relative to directory fd
    fn send_utimensat_request(
        dirfd: c_int,
        path: &CStr,
        times: Option<&[timespec; 2]>,
        flags: c_int,
    ) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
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
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send futimens request to change file access and modification times by file descriptor (nanosecond precision)
    fn send_futimens_request(fd: c_int, times: Option<&[timespec; 2]>) -> Result<(), String> {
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
        let request = Request::futimens(fd as u32, times_data);

        send_request(request, |response| match response {
            Response::Futimens(_) => {
                log_message(&format!("received futimens response for fd {}", fd));
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Interposed stat function
    stackable_hooks::hook! {
        unsafe fn stat(path: *const c_char, buf: *mut libc::stat) -> c_int => my_stat {
            if path.is_null() || buf.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_path = resolved_path.as_deref().unwrap_or(c_path);
            log_message(&format!("interposing stat({})", c_path.to_string_lossy()));

            if let Some(mapped) = resolve_cargo_target_dir_alias(daemon_path) {
                return stackable_hooks::call_next!(mapped.as_ptr(), buf);
            }
            if !should_forward_path_to_agentfs(daemon_path) {
                return stackable_hooks::call_next!(path, buf);
            }

            match send_stat_request(daemon_path) {
                Ok(stat_data) => {
                    // Convert StatData to libc::stat
                    let libc_stat = libc::stat {
                        st_dev: stat_data.st_dev as i32,
                        st_ino: stat_data.st_ino,
                        st_mode: stat_data.st_mode as u16,
                        st_nlink: stat_data.st_nlink as u16,
                        st_uid: stat_data.st_uid,
                        st_gid: stat_data.st_gid,
                        st_rdev: stat_data.st_rdev as i32,
                        st_size: stat_data.st_size as i64,
                        st_blksize: stat_data.st_blksize as i32,
                        st_blocks: stat_data.st_blocks as i64,
                        st_atime: stat_data.st_atime as i64,
                        st_atime_nsec: stat_data.st_atime_nsec as i64,
                        st_mtime: stat_data.st_mtime as i64,
                        st_mtime_nsec: stat_data.st_mtime_nsec as i64,
                        st_ctime: stat_data.st_ctime as i64,
                        st_ctime_nsec: stat_data.st_ctime_nsec as i64,

                        st_birthtime: 0, // Not provided by AgentFS yet

                        st_birthtime_nsec: 0,

                        st_flags: 0,

                        st_gen: 0,

                        st_lspare: 0,

                        st_qspare: [0; 2],
                    };

                    unsafe { *buf = libc_stat };
                    log_message("stat succeeded");
                    0 // Success
                }
                Err(err) => {
                    let is_not_found = agentfs_error_is_not_found(&err);
                    if is_not_found {
                        log_message(&format!("stat failed: {}, returning ENOENT", err));
                        unsafe { *libc::__error() = libc::ENOENT };
                        return -1;
                    }
                    log_message(&format!("stat failed: {}, falling back to original", err));
                    // Fall back to original function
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
            let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_path = resolved_path.as_deref().unwrap_or(c_path);
            log_message(&format!("interposing lstat({})", c_path.to_string_lossy()));

            if let Some(mapped) = resolve_cargo_target_dir_alias(daemon_path) {
                return stackable_hooks::call_next!(mapped.as_ptr(), buf);
            }
            if !should_forward_path_to_agentfs(daemon_path) {
                return stackable_hooks::call_next!(path, buf);
            }

            match send_lstat_request(daemon_path) {
                Ok(stat_data) => {
                    // Convert StatData to libc::stat
                    let libc_stat = libc::stat {
                        st_dev: stat_data.st_dev as i32,
                        st_ino: stat_data.st_ino,
                        st_mode: stat_data.st_mode as u16,
                        st_nlink: stat_data.st_nlink as u16,
                        st_uid: stat_data.st_uid,
                        st_gid: stat_data.st_gid,
                        st_rdev: stat_data.st_rdev as i32,
                        st_size: stat_data.st_size as i64,
                        st_blksize: stat_data.st_blksize as i32,
                        st_blocks: stat_data.st_blocks as i64,
                        st_atime: stat_data.st_atime as i64,
                        st_atime_nsec: stat_data.st_atime_nsec as i64,
                        st_mtime: stat_data.st_mtime as i64,
                        st_mtime_nsec: stat_data.st_mtime_nsec as i64,
                        st_ctime: stat_data.st_ctime as i64,
                        st_ctime_nsec: stat_data.st_ctime_nsec as i64,

                        st_birthtime: 0, // Not provided by AgentFS yet

                        st_birthtime_nsec: 0,

                        st_flags: 0,

                        st_gen: 0,

                        st_lspare: 0,

                        st_qspare: [0; 2],
                    };

                    unsafe { *buf = libc_stat };
                    log_message("lstat succeeded");
                    0 // Success
                }
                Err(err) => {
                    let is_not_found = agentfs_error_is_not_found(&err);
                    if is_not_found {
                        log_message(&format!("lstat failed: {}, returning ENOENT", err));
                        unsafe { *libc::__error() = libc::ENOENT };
                        return -1;
                    }
                    log_message(&format!("lstat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path, buf)
                }
            }
        }
    }

    unsafe fn agentfs_realpath_impl(
        path: *const libc::c_char,
        resolved: *mut libc::c_char,
    ) -> Option<*mut libc::c_char> {
        if path.is_null() {
            unsafe { *libc::__error() = libc::EINVAL };
            return Some(std::ptr::null_mut());
        }

        let raw_path = unsafe { CStr::from_ptr(path) };
        let candidate = resolve_realpath_candidate(raw_path)?;
        let Ok(candidate_cstring) = CString::new(candidate.as_os_str().as_bytes()) else {
            return None;
        };

        if !should_forward_path_to_agentfs(candidate_cstring.as_c_str()) {
            return None;
        }

        match send_stat_request(candidate_cstring.as_c_str()) {
            Ok(_) => {
                let bytes = candidate_cstring.as_bytes_with_nul();
                if bytes.len() > libc::PATH_MAX as usize {
                    unsafe { *libc::__error() = libc::ENAMETOOLONG };
                    return Some(std::ptr::null_mut());
                }
                let out_ptr = if resolved.is_null() {
                    unsafe { libc::malloc(bytes.len()) as *mut libc::c_char }
                } else {
                    resolved
                };
                if out_ptr.is_null() {
                    unsafe { *libc::__error() = libc::ENOMEM };
                    return Some(std::ptr::null_mut());
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr() as *const libc::c_char,
                        out_ptr,
                        bytes.len(),
                    );
                }
                Some(out_ptr)
            }
            Err(err) => {
                if agentfs_error_is_not_found(&err) {
                    unsafe { *libc::__error() = libc::ENOENT };
                    return Some(std::ptr::null_mut());
                }
                unsafe { *libc::__error() = libc::EIO };
                Some(std::ptr::null_mut())
            }
        }
    }

    /// Interposed realpath function
    stackable_hooks::hook! {
        unsafe fn realpath(path: *const c_char, resolved: *mut c_char) -> *mut c_char => my_realpath {
            if let Some(result) = agentfs_realpath_impl(path, resolved) {
                return result;
            }
            stackable_hooks::call_next!(path, resolved)
        }
    }

    // On modern macOS, Rust's standard library resolves paths via `realpath$DARWIN_EXTSN`, which
    // bypasses the plain `realpath` symbol we already interpose above.
    extern "C" {
        #[link_name = "realpath$DARWIN_EXTSN"]
        fn realpath_DARWIN_EXTSN(path: *const c_char, resolved: *mut c_char) -> *mut c_char;
    }

    type RealpathDarwinExtsnFn = unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut c_char;

    static REALPATH_DARWIN_EXTSN_ORIGINAL: OnceCell<RealpathDarwinExtsnFn> = OnceCell::new();

    fn realpath_darwin_extsn_original() -> RealpathDarwinExtsnFn {
        *REALPATH_DARWIN_EXTSN_ORIGINAL.get_or_init(|| unsafe {
            let ptr = stackable_hooks::dyld_insert_libraries::resolve_original(
                "realpath$DARWIN_EXTSN\0",
                "_realpath$DARWIN_EXTSN\0",
                agentfs_realpath_darwin_extsn as *const () as *const c_void,
            );
            std::mem::transmute::<*const c_void, RealpathDarwinExtsnFn>(ptr)
        })
    }

    unsafe extern "C" fn agentfs_realpath_darwin_extsn(
        path: *const c_char,
        resolved: *mut c_char,
    ) -> *mut c_char {
        let real_fn = realpath_darwin_extsn_original();
        if !stackable_hooks::dyld_insert_libraries::hooks_enabled()
            || !stackable_hooks::dyld_insert_libraries::hooks_allowed()
        {
            return real_fn(path, resolved);
        }
        let _guard = stackable_hooks::HookGuard::new();
        if let Some(result) = agentfs_realpath_impl(path, resolved) {
            return result;
        }
        real_fn(path, resolved)
    }

    #[allow(non_upper_case_globals)]
    #[link_section = "__DATA,__interpose"]
    #[used]
    static AGENTFS_INTERPOSE_realpath_DARWIN_EXTSN:
        stackable_hooks::dyld_insert_libraries::Interpose =
        stackable_hooks::dyld_insert_libraries::Interpose {
            replacement: agentfs_realpath_darwin_extsn as *const (),
            replacee: realpath_DARWIN_EXTSN as *const (),
        };

    /// Interposed fstat function
    stackable_hooks::hook! {
        unsafe fn fstat(fd: c_int, buf: *mut libc::stat) -> c_int => my_fstat {
            if buf.is_null() {
                return -1;
            }

            log_message(&format!("interposing fstat({})", fd));

            match send_fstat_request(fd) {
                Ok(stat_data) => {
                    // Convert StatData to libc::stat
                    let libc_stat = libc::stat {
                        st_dev: stat_data.st_dev as i32,
                        st_ino: stat_data.st_ino,
                        st_mode: stat_data.st_mode as u16,
                        st_nlink: stat_data.st_nlink as u16,
                        st_uid: stat_data.st_uid,
                        st_gid: stat_data.st_gid,
                        st_rdev: stat_data.st_rdev as i32,
                        st_size: stat_data.st_size as i64,
                        st_blksize: stat_data.st_blksize as i32,
                        st_blocks: stat_data.st_blocks as i64,
                        st_atime: stat_data.st_atime as i64,
                        st_atime_nsec: stat_data.st_atime_nsec as i64,
                        st_mtime: stat_data.st_mtime as i64,
                        st_mtime_nsec: stat_data.st_mtime_nsec as i64,
                        st_ctime: stat_data.st_ctime as i64,
                        st_ctime_nsec: stat_data.st_ctime_nsec as i64,

                        st_birthtime: 0, // Not provided by AgentFS yet

                        st_birthtime_nsec: 0,

                        st_flags: 0,

                        st_gen: 0,

                        st_lspare: 0,

                        st_qspare: [0; 2],
                    };

                    unsafe { *buf = libc_stat };
                    log_message(&format!("fstat succeeded for fd {}", fd));
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("fstat failed: {}, falling back to original", err));
                    // Fall back to original function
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
            log_message(&format!("interposing fstatat({}, {}, {:#x})", dirfd, c_path.to_string_lossy(), flags));

            match send_fstatat_request(dirfd, c_path, flags) {
                Ok(stat_data) => {
                    // Convert StatData to libc::stat
                    let libc_stat = libc::stat {
                        st_dev: stat_data.st_dev as i32,
                        st_ino: stat_data.st_ino,
                        st_mode: stat_data.st_mode as u16,
                        st_nlink: stat_data.st_nlink as u16,
                        st_uid: stat_data.st_uid,
                        st_gid: stat_data.st_gid,
                        st_rdev: stat_data.st_rdev as i32,
                        st_size: stat_data.st_size as i64,
                        st_blksize: stat_data.st_blksize as i32,
                        st_blocks: stat_data.st_blocks as i64,
                        st_atime: stat_data.st_atime as i64,
                        st_atime_nsec: stat_data.st_atime_nsec as i64,
                        st_mtime: stat_data.st_mtime as i64,
                        st_mtime_nsec: stat_data.st_mtime_nsec as i64,
                        st_ctime: stat_data.st_ctime as i64,
                        st_ctime_nsec: stat_data.st_ctime_nsec as i64,

                        st_birthtime: 0, // Not provided by AgentFS yet

                        st_birthtime_nsec: 0,

                        st_flags: 0,

                        st_gen: 0,

                        st_lspare: 0,

                        st_qspare: [0; 2],
                    };

                    unsafe { *buf = libc_stat };
                    log_message("fstatat succeeded");
                    0 // Success
                }
                Err(err) => {
                    let is_not_found = agentfs_error_is_not_found(&err);
                    if is_not_found {
                        log_message(&format!("fstatat failed: {}, returning ENOENT", err));
                        unsafe { *libc::__error() = libc::ENOENT };
                        return -1;
                    }
                    log_message(&format!("fstatat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(dirfd, path, buf, flags)
                }
            }
        }
    }

    /// Interposed getcwd implementation.
    ///
    /// AgentFS returns synthetic inode numbers for repo paths. libc's getcwd implementation on
    /// macOS may walk parent directories and compare inode numbers, which breaks when some of the
    /// lookups are forwarded to AgentFS but others fall back to the host filesystem. We instead
    /// return the tracked cwd from our chdir/fchdir hooks.
    stackable_hooks::hook! {
        unsafe fn getcwd(buf: *mut c_char, size: size_t) -> *mut c_char => my_getcwd {
            let cwd = with_dirfd_mapping(|mapping| mapping.cwd.clone());
            let bytes = cwd.as_os_str().as_bytes();
            let needed = bytes.len().saturating_add(1);

            if buf.is_null() {
                let allocated = libc::malloc(needed) as *mut c_char;
                if allocated.is_null() {
                    unsafe { *libc::__error() = libc::ENOMEM };
                    return std::ptr::null_mut();
                }
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), allocated as *mut u8, bytes.len());
                    *allocated.add(bytes.len()) = 0;
                }
                return allocated;
            }

            if size == 0 || needed > size {
                unsafe { *libc::__error() = libc::ERANGE };
                return std::ptr::null_mut();
            }

            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, bytes.len());
                *buf.add(bytes.len()) = 0;
            }

            buf
        }
    }

    /// Interposed statfs function
    stackable_hooks::hook! {
        unsafe fn statfs(path: *const c_char, buf: *mut libc::statfs) -> c_int => my_statfs {
            if path.is_null() || buf.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing statfs({})", c_path.to_string_lossy()));

            if !should_forward_path_to_agentfs(c_path) {
                return stackable_hooks::call_next!(path, buf);
            }
            match send_statfs_request(c_path) {
                Ok(statfs_data) => {
                    // Convert StatfsData to libc::statfs
                    let libc_statfs = libc::statfs {
                        f_bsize: statfs_data.f_bsize,
                        f_iosize: 0, // Not provided by AgentFS
                        f_blocks: statfs_data.f_blocks,
                        f_bfree: statfs_data.f_bfree,
                        f_bavail: statfs_data.f_bavail,
                        f_files: statfs_data.f_files,
                        f_ffree: statfs_data.f_ffree,
                        f_fsid: unsafe { std::mem::zeroed() }, // Not provided by AgentFS
                        f_owner: 0, // Not provided by AgentFS
                        f_type: 0, // Not provided by AgentFS
                        f_flags: statfs_data.f_flag as u32,
                        f_fssubtype: 0, // Not provided by AgentFS
                        f_fstypename: [0; 16], // Not provided by AgentFS
                        f_mntonname: [0; 1024], // Not provided by AgentFS
                        f_mntfromname: [0; 1024], // Not provided by AgentFS
                        f_flags_ext: 0, // Not provided by AgentFS
                        f_reserved: [0; 7], // Not provided by AgentFS
                    };

                    unsafe { *buf = libc_statfs };
                    log_message("statfs succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("statfs failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path, buf)
                }
            }
        }
    }

    /// Interposed fstatfs function
    stackable_hooks::hook! {
        unsafe fn fstatfs(fd: c_int, buf: *mut libc::statfs) -> c_int => my_fstatfs {
            if buf.is_null() {
                return -1;
            }

            log_message(&format!("interposing fstatfs({})", fd));

            match send_fstatfs_request(fd) {
                Ok(statfs_data) => {
                    // Convert StatfsData to libc::statfs
                    let libc_statfs = libc::statfs {
                        f_bsize: statfs_data.f_bsize,
                        f_iosize: 0, // Not provided by AgentFS
                        f_blocks: statfs_data.f_blocks,
                        f_bfree: statfs_data.f_bfree,
                        f_bavail: statfs_data.f_bavail,
                        f_files: statfs_data.f_files,
                        f_ffree: statfs_data.f_ffree,
                        f_fsid: unsafe { std::mem::zeroed() }, // Not provided by AgentFS
                        f_owner: 0, // Not provided by AgentFS
                        f_type: 0, // Not provided by AgentFS
                        f_flags: statfs_data.f_flag as u32,
                        f_fssubtype: 0, // Not provided by AgentFS
                        f_fstypename: [0; 16], // Not provided by AgentFS
                        f_mntonname: [0; 1024], // Not provided by AgentFS
                        f_mntfromname: [0; 1024], // Not provided by AgentFS
                        f_flags_ext: 0, // Not provided by AgentFS
                        f_reserved: [0; 7], // Not provided by AgentFS
                    };

                    unsafe { *buf = libc_statfs };
                    log_message(&format!("fstatfs succeeded for fd {}", fd));
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("fstatfs failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(fd, buf)
                }
            }
        }
    }

    /// Interposed truncate function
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
                    log_message(&format!("truncate failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path, length)
                }
            }
        }
    }

    /// Interposed ftruncate function
    stackable_hooks::hook! {
        unsafe fn ftruncate(fd: c_int, length: off_t) -> c_int => my_ftruncate {
            log_message(&format!("interposing ftruncate({}, {})", fd, length));

            match send_ftruncate_request(fd, length) {
                Ok(()) => {
                    log_message(&format!("ftruncate succeeded for fd {}", fd));
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("ftruncate failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(fd, length)
                }
            }
        }
    }

    /// Interposed utimes function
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
                    log_message(&format!("utimes failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path, times)
                }
            }
        }
    }

    /// Interposed futimes function
    stackable_hooks::hook! {
        unsafe fn futimes(fd: c_int, times: *const timespec) -> c_int => my_futimes {
            let times_opt = if times.is_null() {
                // Use current time if times is NULL
                None
            } else {
                Some(unsafe { &std::ptr::read(times as *const [timespec; 2]) })
            };
            log_message(&format!("interposing futimes({}, times={:?})", fd, times_opt.as_ref().map(|t| (t[0].tv_sec, t[1].tv_sec))));

            match send_futimes_request(fd, times_opt) {
                Ok(()) => {
                    log_message(&format!("futimes succeeded for fd {}", fd));
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("futimes failed: {}, falling back to original", err));
                    // Fall back to original function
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

            let should_forward = if c_path.to_bytes().starts_with(b"/") {
                should_forward_path_to_agentfs(c_path)
            } else {
                let resolved = resolve_at_path(dirfd, c_path);
                CString::new(resolved.as_os_str().as_bytes())
                    .ok()
                    .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                    .unwrap_or(true)
            };
            if !should_forward {
                return stackable_hooks::call_next!(dirfd, path, times, flags);
            }
            match send_utimensat_request(dirfd, c_path, times_opt, flags) {
                Ok(()) => {
                    log_message("utimensat succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("utimensat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(dirfd, path, times, flags)
                }
            }
        }
    }

    /// Interposed futimens function
    stackable_hooks::hook! {
        unsafe fn futimens(fd: c_int, times: *const timespec) -> c_int => my_futimens {
            let times_opt = if times.is_null() {
                // Use current time if times is NULL
                None
            } else {
                Some(unsafe { &std::ptr::read(times as *const [timespec; 2]) })
            };
            log_message(&format!("interposing futimens({}, times={:?})", fd, times_opt.as_ref().map(|t| (t[0].tv_sec, t[1].tv_sec))));

            match send_futimens_request(fd, times_opt) {
                Ok(()) => {
                    log_message(&format!("futimens succeeded for fd {}", fd));
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("futimens failed: {}, falling back to original", err));
                    // Fall back to original function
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
                    log_message(&format!("chown failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path, uid, gid)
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
                    log_message(&format!("lchown failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path, uid, gid)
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
                Err(err) => {
                    log_message(&format!("fchown failed: {}, falling back to original", err));
                    // Fall back to original function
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
                    log_message(&format!("fchownat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(dirfd, path, uid, gid, flags)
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

            let rc = stackable_hooks::call_next!(path, mode);
            if rc == 0 {
                if let Err(err) = send_chmod_request(c_path, mode) {
                    log_message(&format!("chmod: daemon metadata update failed: {}", err));
                }
                return 0;
            }

            let saved_errno = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);

            match send_chmod_request(c_path, mode) {
                Ok(()) => 0,
                Err(err) => {
                    log_message(&format!("chmod failed: {}", err));
                    unsafe {
                        *libc::__error() = saved_errno;
                    }
                    -1
                }
            }
        }
    }

    /// Interposed fchmod function
    stackable_hooks::hook! {
        unsafe fn fchmod(fd: c_int, mode: mode_t) -> c_int => my_fchmod {
            log_message(&format!("interposing fchmod({}, {:#o})", fd, mode));

            let rc = stackable_hooks::call_next!(fd, mode);
            if rc == 0 {
                return 0;
            }

            let saved_errno = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);

            match send_fchmod_request(fd, mode) {
                Ok(()) => 0,
                Err(err) => {
                    log_message(&format!("fchmod failed: {}", err));
                    unsafe {
                        *libc::__error() = saved_errno;
                    }
                    -1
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

            let rc = stackable_hooks::call_next!(dirfd, path, mode, flags);
            if rc == 0 {
                return 0;
            }

            let saved_errno = std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO);

            match send_fchmodat_request(dirfd, c_path, mode, flags) {
                Ok(()) => 0,
                Err(err) => {
                    log_message(&format!("fchmodat failed: {}", err));
                    unsafe {
                        *libc::__error() = saved_errno;
                    }
                    -1
                }
            }
        }
    }

    fn send_rename_request(old_path: &CStr, new_path: &CStr) -> Result<(), String> {
        let old_path_str = normalize_tmp_prefix_lossy(old_path);
        let new_path_str = normalize_tmp_prefix_lossy(new_path);
        let request = Request::rename(old_path_str, new_path_str);

        send_request(request, |response| match response {
            Response::Rename(_) => {
                log_message("received rename response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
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
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send renameatx_np request (macOS-specific)
    fn send_renameatx_np_request(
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
        let request = Request::renameatx_np(
            libc::AT_FDCWD as u32,
            old_path_str,
            libc::AT_FDCWD as u32,
            new_path_str,
            flags as u32,
        );

        send_request(request, |response| match response {
            Response::RenameatxNp(_) => {
                log_message("received renameatx_np response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send link request
    fn send_link_request(old_path: &CStr, new_path: &CStr) -> Result<(), String> {
        let old_path_str = normalize_tmp_prefix_lossy(old_path);
        let new_path_str = normalize_tmp_prefix_lossy(new_path);
        let request = Request::link(old_path_str, new_path_str);

        send_request(request, |response| match response {
            Response::Link(_) => {
                log_message("received link response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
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
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send symlink request
    fn send_symlink_request(target: &CStr, linkpath: &CStr) -> Result<(), String> {
        let target_str = target.to_string_lossy().into_owned();
        let linkpath_str = normalize_tmp_prefix_lossy(linkpath);
        let request = Request::symlink(target_str, linkpath_str);

        send_request(request, |response| match response {
            Response::Symlink(_) => {
                log_message("received symlink response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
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
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send unlink request
    fn send_unlink_request(path: &CStr) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::unlink(path_str);

        send_request(request, |response| match response {
            Response::Unlink(_) => {
                log_message("received unlink response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send unlinkat request
    fn send_unlinkat_request(dirfd: c_int, path: &CStr, flags: c_int) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let request = Request::unlinkat(path_str, flags as u32);

        send_request(request, |response| match response {
            Response::Unlinkat(_) => {
                log_message("received unlinkat response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send remove request (alias for unlink)
    fn send_remove_request(path: &CStr) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::remove(path_str);

        send_request(request, |response| match response {
            Response::Remove(_) => {
                log_message("received remove response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send mkdir request
    fn send_mkdir_request(path: &CStr, mode: mode_t) -> Result<(), String> {
        let path_str = normalize_tmp_prefix_lossy(path);
        let request = Request::mkdir(path_str, mode as u32);

        send_request(request, |response| match response {
            Response::Mkdir(_) => {
                log_message("received mkdir response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
    }

    /// Send mkdirat request
    fn send_mkdirat_request(dirfd: c_int, path: &CStr, mode: mode_t) -> Result<(), String> {
        let resolved_path = resolve_at_path(dirfd, path);
        let path_str = resolved_path.to_string_lossy().into_owned();
        let request = Request::mkdirat(path_str, mode as u32);

        send_request(request, |response| match response {
            Response::Mkdirat(_) => {
                log_message("received mkdirat response");
                Some(())
            }
            Response::Error(err) => {
                log_message(&format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
                None
            }
            _ => None,
        })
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

            let resolved_old = (!c_old_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_old_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let resolved_new = (!c_new_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_new_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_old = resolved_old.as_deref().unwrap_or(c_old_path);
            let daemon_new = resolved_new.as_deref().unwrap_or(c_new_path);

            if trace_copyfile_enabled()
                && (should_trace_build_artifact(daemon_old.to_bytes())
                    || should_trace_build_artifact(daemon_new.to_bytes()))
            {
                log_message_force(&format!(
                    "rename trace old={} new={}",
                    daemon_old.to_string_lossy(),
                    daemon_new.to_string_lossy()
                ));
            }

            if !should_forward_path_to_agentfs(daemon_old) || !should_forward_path_to_agentfs(daemon_new) {
                return stackable_hooks::call_next!(old_path, new_path);
            }

            match send_rename_request(daemon_old, daemon_new) {
                Ok(()) => {
                    log_message("rename succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("rename failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(old_path, new_path)
                }
            }
        }
    }

    /// Interposed __rename function (libsystem_kernel entrypoint).
    /// Some libc/std callers use the nocancel variant directly; treat it identically to `rename`.
    stackable_hooks::hook! {
        unsafe fn __rename(old_path: *const c_char, new_path: *const c_char) -> c_int => my___rename {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!(
                "interposing __rename({}, {})",
                c_old_path.to_string_lossy(),
                c_new_path.to_string_lossy()
            ));

            let resolved_old = (!c_old_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_old_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let resolved_new = (!c_new_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_new_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_old = resolved_old.as_deref().unwrap_or(c_old_path);
            let daemon_new = resolved_new.as_deref().unwrap_or(c_new_path);

            if trace_copyfile_enabled()
                && (should_trace_build_artifact(daemon_old.to_bytes())
                    || should_trace_build_artifact(daemon_new.to_bytes()))
            {
                log_message_force(&format!(
                    "__rename trace old={} new={}",
                    daemon_old.to_string_lossy(),
                    daemon_new.to_string_lossy()
                ));
            }

            if !should_forward_path_to_agentfs(daemon_old)
                || !should_forward_path_to_agentfs(daemon_new)
            {
                return stackable_hooks::call_next!(old_path, new_path);
            }

            match send_rename_request(daemon_old, daemon_new) {
                Ok(()) => {
                    log_message("__rename succeeded");
                    0
                }
                Err(err) => {
                    log_message(&format!("__rename failed: {}, falling back to original", err));
                    stackable_hooks::call_next!(old_path, new_path)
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

            let old_resolved = resolve_at_path(old_dirfd, c_old_path);
            let new_resolved = resolve_at_path(new_dirfd, c_new_path);
            if trace_copyfile_enabled()
                && (should_trace_build_artifact(old_resolved.as_os_str().as_bytes())
                    || should_trace_build_artifact(new_resolved.as_os_str().as_bytes()))
            {
                log_message_force(&format!(
                    "renameat trace old_dirfd={} old_path={} old_resolved={} new_dirfd={} new_path={} new_resolved={}",
                    old_dirfd,
                    c_old_path.to_string_lossy(),
                    old_resolved.display(),
                    new_dirfd,
                    c_new_path.to_string_lossy(),
                    new_resolved.display()
                ));
            }
            let should_forward = CString::new(old_resolved.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true)
                && CString::new(new_resolved.as_os_str().as_bytes())
                    .ok()
                    .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                    .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path);
            }

            match send_renameat_request(old_dirfd, c_old_path, new_dirfd, c_new_path) {
                Ok(()) => {
                    log_message("renameat succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("renameat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path)
                }
            }
        }
    }

    /// Interposed __renameat function (libsystem_kernel entrypoint).
    /// Some libc/std callers use the nocancel variant directly; treat it identically to `renameat`.
    stackable_hooks::hook! {
        unsafe fn __renameat(old_dirfd: c_int, old_path: *const c_char, new_dirfd: c_int, new_path: *const c_char) -> c_int => my___renameat {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!(
                "interposing __renameat({}, {}, {}, {})",
                old_dirfd,
                c_old_path.to_string_lossy(),
                new_dirfd,
                c_new_path.to_string_lossy()
            ));

            let old_resolved = resolve_at_path(old_dirfd, c_old_path);
            let new_resolved = resolve_at_path(new_dirfd, c_new_path);
            if trace_copyfile_enabled()
                && (should_trace_build_artifact(old_resolved.as_os_str().as_bytes())
                    || should_trace_build_artifact(new_resolved.as_os_str().as_bytes()))
            {
                log_message_force(&format!(
                    "__renameat trace old_dirfd={} old_path={} old_resolved={} new_dirfd={} new_path={} new_resolved={}",
                    old_dirfd,
                    c_old_path.to_string_lossy(),
                    old_resolved.display(),
                    new_dirfd,
                    c_new_path.to_string_lossy(),
                    new_resolved.display()
                ));
            }
            let should_forward = CString::new(old_resolved.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true)
                && CString::new(new_resolved.as_os_str().as_bytes())
                    .ok()
                    .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                    .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path);
            }

            match send_renameat_request(old_dirfd, c_old_path, new_dirfd, c_new_path) {
                Ok(()) => {
                    log_message("__renameat succeeded");
                    0
                }
                Err(err) => {
                    log_message(&format!("__renameat failed: {}, falling back to original", err));
                    stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path)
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

            let old_resolved = resolve_at_path(old_dirfd, c_old_path);
            let new_resolved = resolve_at_path(new_dirfd, c_new_path);
            if trace_copyfile_enabled()
                && (should_trace_build_artifact(old_resolved.as_os_str().as_bytes())
                    || should_trace_build_artifact(new_resolved.as_os_str().as_bytes()))
            {
                log_message_force(&format!(
                    "renameatx_np trace old_dirfd={} old_path={} old_resolved={} new_dirfd={} new_path={} new_resolved={} flags={:#x}",
                    old_dirfd,
                    c_old_path.to_string_lossy(),
                    old_resolved.display(),
                    new_dirfd,
                    c_new_path.to_string_lossy(),
                    new_resolved.display(),
                    flags
                ));
            }
            let should_forward = CString::new(old_resolved.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true)
                && CString::new(new_resolved.as_os_str().as_bytes())
                    .ok()
                    .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                    .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags);
            }

            match send_renameatx_np_request(old_dirfd, c_old_path, new_dirfd, c_new_path, flags as c_int) {
                Ok(()) => {
                    log_message("renameatx_np succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("renameatx_np failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags)
                }
            }
        }
    }

    /// Interposed __renameatx_np function (libsystem_kernel entrypoint).
    /// Some libc/std callers use the nocancel variant directly; treat it identically to `renameatx_np`.
    stackable_hooks::hook! {
        unsafe fn __renameatx_np(old_dirfd: c_int, old_path: *const c_char, new_dirfd: c_int, new_path: *const c_char, flags: libc::c_uint) -> c_int => my___renameatx_np {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!(
                "interposing __renameatx_np({}, {}, {}, {}, {:#x})",
                old_dirfd,
                c_old_path.to_string_lossy(),
                new_dirfd,
                c_new_path.to_string_lossy(),
                flags
            ));

            let old_resolved = resolve_at_path(old_dirfd, c_old_path);
            let new_resolved = resolve_at_path(new_dirfd, c_new_path);
            if trace_copyfile_enabled()
                && (should_trace_build_artifact(old_resolved.as_os_str().as_bytes())
                    || should_trace_build_artifact(new_resolved.as_os_str().as_bytes()))
            {
                log_message_force(&format!(
                    "__renameatx_np trace old_dirfd={} old_path={} old_resolved={} new_dirfd={} new_path={} new_resolved={} flags={:#x}",
                    old_dirfd,
                    c_old_path.to_string_lossy(),
                    old_resolved.display(),
                    new_dirfd,
                    c_new_path.to_string_lossy(),
                    new_resolved.display(),
                    flags
                ));
            }
            let should_forward = CString::new(old_resolved.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true)
                && CString::new(new_resolved.as_os_str().as_bytes())
                    .ok()
                    .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                    .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags);
            }

            match send_renameatx_np_request(old_dirfd, c_old_path, new_dirfd, c_new_path, flags as c_int) {
                Ok(()) => {
                    log_message("__renameatx_np succeeded");
                    0
                }
                Err(err) => {
                    log_message(&format!("__renameatx_np failed: {}, falling back to original", err));
                    stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags)
                }
            }
        }
    }

    /// Interposed renamex_np function (macOS-specific)
    stackable_hooks::hook! {
        unsafe fn renamex_np(old_path: *const c_char, new_path: *const c_char, flags: libc::c_uint) -> c_int => my_renamex_np {
            if old_path.is_null() || new_path.is_null() {
                return -1;
            }

            let c_old_path = unsafe { CStr::from_ptr(old_path) };
            let c_new_path = unsafe { CStr::from_ptr(new_path) };
            log_message(&format!(
                "interposing renamex_np({}, {}, {:#x})",
                c_old_path.to_string_lossy(),
                c_new_path.to_string_lossy(),
                flags
            ));

            let resolved_old = (!c_old_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_old_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let resolved_new = (!c_new_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_new_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_old = resolved_old.as_deref().unwrap_or(c_old_path);
            let daemon_new = resolved_new.as_deref().unwrap_or(c_new_path);

            if trace_copyfile_enabled()
                && (should_trace_build_artifact(daemon_old.to_bytes())
                    || should_trace_build_artifact(daemon_new.to_bytes()))
            {
                log_message_force(&format!(
                    "renamex_np trace old={} new={} flags={:#x}",
                    daemon_old.to_string_lossy(),
                    daemon_new.to_string_lossy(),
                    flags
                ));
            }

            if !should_forward_path_to_agentfs(daemon_old) || !should_forward_path_to_agentfs(daemon_new) {
                return stackable_hooks::call_next!(old_path, new_path, flags);
            }

            match send_renameatx_np_request(libc::AT_FDCWD, daemon_old, libc::AT_FDCWD, daemon_new, flags as c_int) {
                Ok(()) => {
                    log_message("renamex_np succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("renamex_np failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(old_path, new_path, flags)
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

            let resolved_old = (!c_old_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_old_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let resolved_new = (!c_new_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_new_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_old = resolved_old.as_deref().unwrap_or(c_old_path);
            let daemon_new = resolved_new.as_deref().unwrap_or(c_new_path);

            if trace_copyfile_enabled()
                && (should_trace_build_artifact(daemon_old.to_bytes())
                    || should_trace_build_artifact(daemon_new.to_bytes()))
            {
                log_message_force(&format!(
                    "link trace old={} new={}",
                    daemon_old.to_string_lossy(),
                    daemon_new.to_string_lossy()
                ));
            }

            if !should_forward_path_to_agentfs(daemon_old) || !should_forward_path_to_agentfs(daemon_new) {
                return stackable_hooks::call_next!(old_path, new_path);
            }

            match send_link_request(daemon_old, daemon_new) {
                Ok(()) => {
                    log_message("link succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("link failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(old_path, new_path)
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

            let old_resolved = resolve_at_path(old_dirfd, c_old_path);
            let new_resolved = resolve_at_path(new_dirfd, c_new_path);
            if trace_copyfile_enabled()
                && (should_trace_build_artifact(old_resolved.as_os_str().as_bytes())
                    || should_trace_build_artifact(new_resolved.as_os_str().as_bytes()))
            {
                log_message_force(&format!(
                    "linkat trace old_dirfd={} old_path={} old_resolved={} new_dirfd={} new_path={} new_resolved={} flags={:#x}",
                    old_dirfd,
                    c_old_path.to_string_lossy(),
                    old_resolved.display(),
                    new_dirfd,
                    c_new_path.to_string_lossy(),
                    new_resolved.display(),
                    flags
                ));
            }
            let should_forward = CString::new(old_resolved.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true)
                && CString::new(new_resolved.as_os_str().as_bytes())
                    .ok()
                    .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                    .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags);
            }

            match send_linkat_request(old_dirfd, c_old_path, new_dirfd, c_new_path, flags) {
                Ok(()) => {
                    log_message("linkat succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("linkat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(old_dirfd, old_path, new_dirfd, new_path, flags)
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

            let resolved_linkpath = (!c_linkpath.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_linkpath);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_linkpath = resolved_linkpath.as_deref().unwrap_or(c_linkpath);

            if !should_forward_path_to_agentfs(daemon_linkpath) {
                return stackable_hooks::call_next!(target, linkpath);
            }

            match send_symlink_request(c_target, daemon_linkpath) {
                Ok(()) => {
                    log_message("symlink succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("symlink failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(target, linkpath)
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

            let resolved_linkpath = resolve_at_path(new_dirfd, c_linkpath);
            let should_forward = CString::new(resolved_linkpath.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(target, new_dirfd, linkpath);
            }

            match send_symlinkat_request(c_target, new_dirfd, c_linkpath) {
                Ok(()) => {
                    log_message("symlinkat succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("symlinkat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(target, new_dirfd, linkpath)
                }
            }
        }
    }

    /// Interposed unlink function
    stackable_hooks::hook! {
        unsafe fn unlink(path: *const c_char) -> c_int => my_unlink {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing unlink({})", c_path.to_string_lossy()));

            let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_path = resolved_path.as_deref().unwrap_or(c_path);

            if trace_copyfile_enabled() && should_trace_build_artifact(daemon_path.to_bytes()) {
                log_message_force(&format!(
                    "unlink trace path={}",
                    daemon_path.to_string_lossy()
                ));
            }

            if !should_forward_path_to_agentfs(daemon_path) {
                return stackable_hooks::call_next!(path);
            }

            match send_unlink_request(daemon_path) {
                Ok(()) => {
                    log_message("unlink succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("unlink failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path)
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

            let resolved = resolve_at_path(dirfd, c_path);
            if trace_copyfile_enabled()
                && should_trace_build_artifact(resolved.as_os_str().as_bytes())
            {
                log_message_force(&format!(
                    "unlinkat trace dirfd={} path={} resolved_path={} flags={:#x}",
                    dirfd,
                    c_path.to_string_lossy(),
                    resolved.display(),
                    flags
                ));
            }
            let should_forward = CString::new(resolved.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(dirfd, path, flags);
            }

            match send_unlinkat_request(dirfd, c_path, flags) {
                Ok(()) => {
                    log_message("unlinkat succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("unlinkat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(dirfd, path, flags)
                }
            }
        }
    }

    /// Interposed rmdir function (implemented as unlinkat(..., AT_REMOVEDIR))
    stackable_hooks::hook! {
        unsafe fn rmdir(path: *const c_char) -> c_int => my_rmdir {
            if path.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            log_message(&format!("interposing rmdir({})", c_path.to_string_lossy()));

            let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
            let should_forward = CString::new(resolved.as_os_str().as_bytes())
                .ok()
                .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                .unwrap_or(true);
            if !should_forward {
                return stackable_hooks::call_next!(path);
            }

            match send_unlinkat_request(libc::AT_FDCWD, c_path, libc::AT_REMOVEDIR) {
                Ok(()) => {
                    log_message("rmdir succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("rmdir failed: {}, falling back to original", err));
                    stackable_hooks::call_next!(path)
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

            let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_path = resolved_path.as_deref().unwrap_or(c_path);

            if !should_forward_path_to_agentfs(daemon_path) {
                return stackable_hooks::call_next!(path);
            }

            match send_remove_request(daemon_path) {
                Ok(()) => {
                    log_message("remove succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("remove failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path)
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
            let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_path = resolved_path.as_deref().unwrap_or(c_path);
            log_message(&format!("interposing mkdir({}, {:#o})", c_path.to_string_lossy(), mode));

            if trace_copyfile_enabled() && should_trace_target_dir(daemon_path.to_bytes()) {
                log_message_force(&format!(
                    "mkdir trace path={} daemon_path={} mode={:#o}",
                    c_path.to_string_lossy(),
                    daemon_path.to_string_lossy(),
                    mode
                ));
            }

            if !should_forward_path_to_agentfs(daemon_path) {
                return stackable_hooks::call_next!(path, mode);
            }

            match send_mkdir_request(daemon_path, mode) {
                Ok(()) => {
                    log_message("mkdir succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("mkdir failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(path, mode)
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

            let should_forward = if c_path.to_bytes().starts_with(b"/") {
                should_forward_path_to_agentfs(c_path)
            } else {
                let resolved = resolve_at_path(dirfd, c_path);
                CString::new(resolved.as_os_str().as_bytes())
                    .ok()
                    .map(|s| should_forward_path_to_agentfs(s.as_c_str()))
                    .unwrap_or(true)
            };
            if trace_copyfile_enabled() && !c_path.to_bytes().starts_with(b"/") {
                let resolved = resolve_at_path(dirfd, c_path);
                if should_trace_target_dir(resolved.as_os_str().as_bytes()) {
                    log_message_force(&format!(
                        "mkdirat trace dirfd={} path={} resolved_path={} mode={:#o}",
                        dirfd,
                        c_path.to_string_lossy(),
                        resolved.display(),
                        mode
                    ));
                }
            } else if trace_copyfile_enabled() && should_trace_target_dir(c_path.to_bytes()) {
                log_message_force(&format!(
                    "mkdirat trace dirfd={} path={} mode={:#o}",
                    dirfd,
                    c_path.to_string_lossy(),
                    mode
                ));
            }
            if !should_forward {
                return stackable_hooks::call_next!(dirfd, path, mode);
            }

            match send_mkdirat_request(dirfd, c_path, mode) {
                Ok(()) => {
                    log_message("mkdirat succeeded");
                    0 // Success
                }
                Err(err) => {
                    log_message(&format!("mkdirat failed: {}, falling back to original", err));
                    // Fall back to original function
                    stackable_hooks::call_next!(dirfd, path, mode)
                }
            }
        }
    }

    /// Interposed close function (for fd tracking)
    stackable_hooks::hook! {
        unsafe fn close(fd: c_int) -> c_int => my_close_fd_tracking {
            // Check if this fd is a kqueue or being watched by kqueue and notify daemon to unregister
            {
                let is_kqueue = KQUEUE_FDS.lock().unwrap().contains(&fd);

                if is_kqueue {
                    // This is a kqueue being closed - clean up all its watches
                                let pid = std::process::id();
                    let request = Request::watch_unregister_kqueue(pid, fd as u32);

                    if let Err(e) = send_request(request, |_| None::<()>) {
                        log_message(&format!("failed to send kqueue unregister for fd {}: {}", fd, e));
                    } else {
                        log_message(&format!("sent kqueue unregister for kqueue fd {}", fd));
                    }

                    // Remove from kqueue tracking
                    KQUEUE_FDS.lock().unwrap().remove(&fd);

                    // Remove doorbell ident for this kqueue
                    DOORBELL_IDENTS.lock().unwrap().remove(&fd);

                    // Clear watcher table entries for this kqueue
                    WATCHER_TABLE.lock().unwrap().retain(|(kq_fd, _), _| *kq_fd != fd);
                } else {
                    // Check if this fd is being watched by kqueue
                    let mut watcher_table = WATCHER_TABLE.lock().unwrap();
                    // Find all kqueues watching this fd
                    let watching_kqueues: Vec<_> = watcher_table.keys()
                        .filter(|(_, watched_fd)| *watched_fd == fd as u32)
                        .map(|(kq_fd, _)| *kq_fd)
                        .collect();

                    // Remove all watcher table entries for this fd
                    watcher_table.retain(|(_, watched_fd), _| *watched_fd != fd as u32);

                    for kq_fd in watching_kqueues {
                        // Send unregister message to daemon
                        let pid = std::process::id();
                        let request = Request::watch_unregister_fd(pid, fd as u32);

                        if let Err(e) = send_request(request, |_| None::<()>) {
                            log_message(&format!("failed to send watch unregister for fd {}: {}", fd, e));
                        } else {
                            log_message(&format!("sent watch unregister for fd {} on kqueue {}", fd, kq_fd));
                        }
                    }
                }
            }

            // Remove fd mapping before closing
            with_dirfd_mapping(|mapping| {
                mapping.remove_path(fd);
            });

            stackable_hooks::call_next!(fd)
        }
    }

    /// Interposed dup function (for fd tracking)
    stackable_hooks::hook! {
        unsafe fn dup(oldfd: c_int) -> c_int => my_dup_fd_tracking {
            let result = stackable_hooks::call_next!(oldfd);
            if result >= 0 {
                // Duplicate the fd mapping
                with_dirfd_mapping(|mapping| {
                    mapping.dup_fd(oldfd, result);
                });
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
                });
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
                });
            }
            result
        }
    }

    /// Interposed chdir function (for cwd tracking)
    stackable_hooks::hook! {
        unsafe fn chdir(path: *const c_char) -> c_int => my_chdir_fd_tracking {
            if path.is_null() {
                return stackable_hooks::call_next!(path);
            }

            let c_path = unsafe { CStr::from_ptr(path) };
            let result = stackable_hooks::call_next!(path);
            if result != 0 {
                let errno = unsafe { *libc::__error() };
                if errno == libc::ENOENT {
                    if let Some(mapped) = resolve_repo_fallback_path(c_path) {
                        let mapped_result = stackable_hooks::call_next!(mapped.as_ptr());
                        if mapped_result == 0 {
                            let mapped_path = PathBuf::from(mapped.to_string_lossy().as_ref());
                            let canonical_path = mapped_path.canonicalize().unwrap_or(mapped_path);
                            with_dirfd_mapping(|mapping| mapping.set_cwd(canonical_path));
                        }
                        return mapped_result;
                    }
                }
                return result;
            }
            if result == 0 {
                // Update current working directory
                if let Ok(path_str) = c_path.to_str() {
                    let path_buf = PathBuf::from(path_str);
                    let canonical_path = path_buf.canonicalize().unwrap_or(path_buf);
                    with_dirfd_mapping(|mapping| mapping.set_cwd(canonical_path));
                }
            }
            result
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
                        mapping.set_cwd(path);
                        return;
                    }

                    let Some(path) = path_from_fd(fd) else {
                        return;
                    };

                    mapping.set_path(fd, path.clone());
                    mapping.set_cwd(path);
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
                        unsafe { *libc::__error() = libc::ERANGE };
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
                        unsafe { *libc::__error() = libc::ERANGE };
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
                        unsafe { *libc::__error() = libc::ERANGE };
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
                        unsafe { *libc::__error() = libc::ERANGE };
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
                        unsafe { *libc::__error() = libc::ERANGE };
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
                        unsafe { *libc::__error() = libc::ERANGE };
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
    stackable_hooks::hook! {
        unsafe fn getattrlist(path: *const c_char, attr_list: *mut attrlist, attr_buf: *mut c_void, attr_buf_size: size_t, options: u_long) -> c_int => my_getattrlist {
            if path.is_null() || attr_list.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing getattrlist({}, attr_list={:p}, attr_buf={:p}, size={}, options={:#x})",
                c_path.to_string_lossy(), attr_list, attr_buf, attr_buf_size, options));

            let resolved_path = (!c_path.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, c_path);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let daemon_path = resolved_path.as_deref().unwrap_or(c_path);
            if let Some(mapped) = resolve_cargo_target_dir_alias(daemon_path) {
                return stackable_hooks::call_next!(
                    mapped.as_ptr(),
                    attr_list,
                    attr_buf,
                    attr_buf_size,
                    options
                );
            }
            if !should_forward_path_to_agentfs(daemon_path) {
                return stackable_hooks::call_next!(path, attr_list, attr_buf, attr_buf_size, options);
            }

            // For now, serialize the attrlist structure as binary data
            let attr_list_data = unsafe {
                std::slice::from_raw_parts(attr_list as *const u8, std::mem::size_of::<attrlist>())
            }.to_vec();

            let request = GetattrlistRequest {
                path: daemon_path.to_bytes().to_vec(),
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
                Err(err) => {
                    if agentfs_error_is_not_found(&err) {
                        log_message(&format!(
                            "getattrlist failed: {}, returning ENOENT",
                            err
                        ));
                        unsafe { *libc::__error() = libc::ENOENT };
                        return -1;
                    }
                    let result =
                        stackable_hooks::call_next!(path, attr_list, attr_buf, attr_buf_size, options);
                    if result >= 0 {
                        return result;
                    }

                    let errno = unsafe { *libc::__error() };
                    if errno != libc::ENOENT {
                        return result;
                    }

                    if let Some(mapped) = resolve_repo_fallback_path(c_path) {
                        return stackable_hooks::call_next!(
                            mapped.as_ptr(),
                            attr_list,
                            attr_buf,
                            attr_buf_size,
                            options
                        );
                    }

                    result
                }
            }
        }
    }

    /// Interposed setattrlist function
    stackable_hooks::hook! {
        unsafe fn setattrlist(path: *const c_char, attr_list: *mut attrlist, attr_buf: *mut c_void, attr_buf_size: size_t, options: u_long) -> c_int => my_setattrlist {
            if path.is_null() || attr_list.is_null() {
                return -1;
            }

            let c_path = unsafe { CStr::from_ptr(path) };

            log_message(&format!("interposing setattrlist({}, attr_list={:p}, attr_buf={:p}, size={}, options={:#x})",
                c_path.to_string_lossy(), attr_list, attr_buf, attr_buf_size, options));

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
                path: c_path.to_bytes().to_vec(),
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

    thread_local! {
        static COPYFILE_REENTRANCY_GUARD: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    struct CopyfileReentrancyGuard;

    impl CopyfileReentrancyGuard {
        fn enter() -> Option<Self> {
            COPYFILE_REENTRANCY_GUARD.with(|flag| {
                if flag.get() {
                    None
                } else {
                    flag.set(true);
                    Some(Self)
                }
            })
        }
    }

    impl Drop for CopyfileReentrancyGuard {
        fn drop(&mut self) {
            COPYFILE_REENTRANCY_GUARD.with(|flag| flag.set(false));
        }
    }

    fn copyfile_manual_copy(c_from: &CStr, c_to: &CStr) -> c_int {
        let src_fd = unsafe { libc::open(c_from.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if src_fd < 0 {
            return -1;
        }

        let mut src_stat: libc::stat = unsafe { std::mem::zeroed() };
        let src_mode = if unsafe { libc::fstat(src_fd, &mut src_stat) } == 0 {
            (src_stat.st_mode as libc::mode_t) & 0o777
        } else {
            0o644
        };

        let dst_fd = unsafe {
            libc::open(
                c_to.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                src_mode as libc::c_uint,
            )
        };
        if dst_fd < 0 {
            unsafe {
                libc::close(src_fd);
            }
            return -1;
        }

        let mut buffer = vec![0_u8; 1024 * 1024];
        loop {
            let bytes_read = unsafe {
                libc::read(
                    src_fd,
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    buffer.len(),
                )
            };
            if bytes_read == 0 {
                break;
            }
            if bytes_read < 0 {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                if errno == libc::EINTR {
                    continue;
                }
                unsafe {
                    libc::close(src_fd);
                    libc::close(dst_fd);
                    *libc::__error() = errno;
                }
                return -1;
            }

            let mut offset: usize = 0;
            let to_write = bytes_read as usize;
            while offset < to_write {
                let bytes_written = unsafe {
                    libc::write(
                        dst_fd,
                        buffer.as_ptr().add(offset) as *const libc::c_void,
                        to_write - offset,
                    )
                };
                if bytes_written < 0 {
                    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                    if errno == libc::EINTR {
                        continue;
                    }
                    unsafe {
                        libc::close(src_fd);
                        libc::close(dst_fd);
                        *libc::__error() = errno;
                    }
                    return -1;
                }
                offset += bytes_written as usize;
            }
        }

        unsafe {
            libc::close(src_fd);
            libc::close(dst_fd);
        }

        0
    }

    fn copyfile_manual_copy_from_fd(
        src_fd: c_int,
        dst_path: &CStr,
        dst_mode: libc::mode_t,
    ) -> c_int {
        let dst_fd = match send_fd_open_request(
            dst_path,
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
            dst_mode,
        ) {
            Ok(fd) => fd,
            Err(err) => {
                unsafe {
                    *libc::__error() = err.errno_or(libc::EIO);
                }
                return -1;
            }
        };

        let mut offset: libc::off_t = 0;
        let mut buffer = vec![0_u8; 1024 * 1024];
        loop {
            let bytes_read = unsafe {
                libc::pread(
                    src_fd,
                    buffer.as_mut_ptr() as *mut libc::c_void,
                    buffer.len(),
                    offset,
                )
            };
            if bytes_read == 0 {
                break;
            }
            if bytes_read < 0 {
                let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                if errno == libc::EINTR {
                    continue;
                }
                unsafe {
                    libc::close(dst_fd);
                    *libc::__error() = errno;
                }
                return -1;
            }

            let mut written: usize = 0;
            let to_write = bytes_read as usize;
            while written < to_write {
                let bytes_written = unsafe {
                    libc::write(
                        dst_fd,
                        buffer.as_ptr().add(written) as *const libc::c_void,
                        to_write - written,
                    )
                };
                if bytes_written < 0 {
                    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                    if errno == libc::EINTR {
                        continue;
                    }
                    unsafe {
                        libc::close(dst_fd);
                        *libc::__error() = errno;
                    }
                    return -1;
                }
                written += bytes_written as usize;
            }
            offset += bytes_read as libc::off_t;
        }

        unsafe {
            libc::close(dst_fd);
        }
        0
    }

    macro_rules! agentfs_copyfile_hook_body {
	        ($from:ident, $to:ident, $state:ident, $flags:ident) => {{
	            if $from.is_null() || $to.is_null() {
	                return -1;
	            }

	            let Some(_copyfile_guard) = CopyfileReentrancyGuard::enter() else {
	                return stackable_hooks::call_next!($from, $to, $state, $flags);
	            };

	            let raw_from = unsafe { CStr::from_ptr($from) };
	            let raw_to = unsafe { CStr::from_ptr($to) };

	            // Resolve relative paths via the caller's current working directory (matching open()).
	            // Build scripts frequently call `std::fs::copy("relative/path", out_dir.join(...))`.
	            // Forwarding those relative paths directly to the daemon resolves them against the VFS
	            // root instead of the process cwd, which can lead to silent no-op copies and later
	            // ENOENTs (e.g. missing bindgen.rs).
	            let resolved_from = (!raw_from.to_bytes().starts_with(b"/"))
	                .then(|| {
	                    let resolved = resolve_at_path(libc::AT_FDCWD, raw_from);
	                    CString::new(resolved.as_os_str().as_bytes()).ok()
	                })
	                .flatten();
	            let resolved_to = (!raw_to.to_bytes().starts_with(b"/"))
	                .then(|| {
	                    let resolved = resolve_at_path(libc::AT_FDCWD, raw_to);
	                    CString::new(resolved.as_os_str().as_bytes()).ok()
	                })
	                .flatten();

	            let daemon_from = resolved_from.as_deref().unwrap_or(raw_from);
	            let daemon_to = resolved_to.as_deref().unwrap_or(raw_to);

	            let normalized_from = normalize_tmp_prefix_cstr(daemon_from);
	            let normalized_to = normalize_tmp_prefix_cstr(daemon_to);
	            let c_from = normalized_from.as_deref().unwrap_or(daemon_from);
	            let c_to = normalized_to.as_deref().unwrap_or(daemon_to);

	            log_message(&format!(
	                "interposing copyfile({}, {}, state={:p}, flags={:#x})",
	                c_from.to_string_lossy(),
	                c_to.to_string_lossy(),
	                $state,
	                $flags
	            ));

            let forward_src = should_forward_path_to_agentfs(c_from);
            let forward_dst = should_forward_path_to_agentfs(c_to);
            let trace_copy = trace_copyfile_enabled()
                && (should_trace_build_artifact(raw_from.to_bytes())
                    || should_trace_build_artifact(raw_to.to_bytes())
                    || should_trace_build_artifact(c_from.to_bytes())
                    || should_trace_build_artifact(c_to.to_bytes()));
            if trace_copy {
                spawn_log(&format!(
                    "copyfile trace raw_from={} raw_to={} daemon_from={} daemon_to={} forward_src={} forward_dst={}",
                    raw_from.to_string_lossy(),
                    raw_to.to_string_lossy(),
                    c_from.to_string_lossy(),
                    c_to.to_string_lossy(),
	                    forward_src,
	                    forward_dst
	                ));
	            }

	            if !forward_dst {
	                return stackable_hooks::call_next!($from, $to, $state, $flags);
	            }

	            // Handle cross-boundary copies (e.g. Cargo build scripts copying from the Cargo
	            // registry into `$OUT_DIR`). The AgentFS daemon's `copyfile` implementation
	            // only supports paths inside the VFS root; falling back to the real `copyfile`
	            // here would write into the lower dir without updating the daemon's VFS state,
	            // leading to later ENOENTs when another process tries to open the destination.
	            if !forward_src {
                if trace_copy {
                    spawn_log(&format!(
                        "copyfile trace cross_boundary using fd_copy from={} to={}",
                        c_from.to_string_lossy(),
                        c_to.to_string_lossy()
                    ));
                }

	                return copyfile_manual_copy(c_from, c_to);
	            }

	            // Serialize copyfile state (simplified - real implementation would need to handle copyfile_state_t)
	            let state_data = if !$state.is_null() {
	                vec![1] // Placeholder for state data
	            } else {
	                Vec::new()
	            };

	            let request = CopyfileRequest {
	                src_path: c_from.to_bytes().to_vec(),
	                dst_path: c_to.to_bytes().to_vec(),
	                state: state_data,
	                flags: $flags,
	            };

	            match send_request(Request::Copyfile((b"1".to_vec(), request)), |response| match response {
	                Response::Copyfile(_) => Some(()),
	                _ => None,
	            }) {
	                Ok(_) => 0,
	                Err(err) => {
                    if trace_copy {
                        spawn_log(&format!(
                            "copyfile trace daemon_err raw_from={} raw_to={} err={}",
                            raw_from.to_string_lossy(),
                            raw_to.to_string_lossy(),
	                            err
	                        ));
	                        spawn_log(&format!(
	                            "copyfile trace daemon_err falling back to fd_copy from={} to={}",
	                            c_from.to_string_lossy(),
	                            c_to.to_string_lossy()
	                        ));
	                    }

	                    copyfile_manual_copy(c_from, c_to)
	                }
	            }
	        }};
	    }

    /// Interposed copyfile function
    stackable_hooks::hook! {
        unsafe fn copyfile(from: *const c_char, to: *const c_char, state: copyfile_state_t, flags: copyfile_flags_t) -> c_int => my_copyfile {
            agentfs_copyfile_hook_body!(from, to, state, flags)
        }
    }

    /// Interposed __copyfile function (libSystem / libsystem_kernel entrypoint).
    stackable_hooks::hook! {
        unsafe fn __copyfile(from: *const c_char, to: *const c_char, state: copyfile_state_t, flags: copyfile_flags_t) -> c_int => my___copyfile {
            agentfs_copyfile_hook_body!(from, to, state, flags)
        }
    }

    /// Interposed fcopyfile function
    stackable_hooks::hook! {
        unsafe fn fcopyfile(from_fd: c_int, to_fd: c_int, state: copyfile_state_t, flags: copyfile_flags_t) -> c_int => my_fcopyfile {
            log_message(&format!("interposing fcopyfile({}, {}, state={:p}, flags={:#x})",
                from_fd, to_fd, state, flags));

            if trace_copyfile_enabled() {
                spawn_log(&format!(
                    "fcopyfile trace from_fd={} to_fd={} flags={:#x}",
                    from_fd, to_fd, flags
                ));
            }

            // Serialize copyfile state (simplified)
            let state_data = if !state.is_null() {
                vec![1] // Placeholder for state data
            } else {
                Vec::new()
            };

            let request = FcopyfileRequest {
                src_fd: from_fd as u32,
                dst_fd: to_fd as u32,
                state: state_data,
                flags,
            };

            match send_request(Request::Fcopyfile((b"1".to_vec(), request)), |response| match response {
                Response::Fcopyfile(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => {
                    if trace_copyfile_enabled() {
                        spawn_log(&format!(
                            "fcopyfile trace daemon_ok from_fd={} to_fd={} flags={:#x}",
                            from_fd, to_fd, flags
                        ));
                    }
                    0
                }
                Err(err) => {
                    if trace_copyfile_enabled() {
                        spawn_log(&format!(
                            "fcopyfile trace daemon_err from_fd={} to_fd={} flags={:#x} err={}",
                            from_fd, to_fd, flags, err
                        ));
                    }
                    return stackable_hooks::call_next!(from_fd, to_fd, state, flags);
                }
            }
        }
    }

    /// Interposed clonefile function
    stackable_hooks::hook! {
        unsafe fn clonefile(from: *const c_char, to: *const c_char, flags: c_int) -> c_int => my_clonefile {
            if from.is_null() || to.is_null() {
                return -1;
            }

            let raw_from = unsafe { CStr::from_ptr(from) };
            let raw_to = unsafe { CStr::from_ptr(to) };

            // Match the copyfile hook: resolve relative paths against cwd before forwarding.
            let resolved_from = (!raw_from.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, raw_from);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();
            let resolved_to = (!raw_to.to_bytes().starts_with(b"/"))
                .then(|| {
                    let resolved = resolve_at_path(libc::AT_FDCWD, raw_to);
                    CString::new(resolved.as_os_str().as_bytes()).ok()
                })
                .flatten();

            let daemon_from = resolved_from.as_deref().unwrap_or(raw_from);
            let daemon_to = resolved_to.as_deref().unwrap_or(raw_to);

            let normalized_from = normalize_tmp_prefix_cstr(daemon_from);
            let normalized_to = normalize_tmp_prefix_cstr(daemon_to);
            let c_from = normalized_from.as_deref().unwrap_or(daemon_from);
            let c_to = normalized_to.as_deref().unwrap_or(daemon_to);

            log_message(&format!("interposing clonefile({}, {}, flags={})",
                c_from.to_string_lossy(), c_to.to_string_lossy(), flags));

            let forward_src = should_forward_path_to_agentfs(c_from);
            let forward_dst = should_forward_path_to_agentfs(c_to);

            if trace_copyfile_enabled()
                && (raw_from.to_bytes().windows(b"bindgen".len()).any(|w| w == b"bindgen")
                    || raw_to.to_bytes().windows(b"bindgen".len()).any(|w| w == b"bindgen"))
            {
                spawn_log(&format!(
                    "clonefile trace raw_from={} raw_to={} daemon_from={} daemon_to={} forward_src={} forward_dst={}",
                    raw_from.to_string_lossy(),
                    raw_to.to_string_lossy(),
                    c_from.to_string_lossy(),
                    c_to.to_string_lossy(),
                    forward_src,
                    forward_dst
                ));
            }

            if !forward_dst {
                return stackable_hooks::call_next!(from, to, flags);
            }

            if !forward_src {
                if trace_copyfile_enabled()
                    && (raw_from.to_bytes().windows(b"bindgen".len()).any(|w| w == b"bindgen")
                        || raw_to.to_bytes().windows(b"bindgen".len()).any(|w| w == b"bindgen"))
                {
                    spawn_log(&format!(
                        "clonefile trace cross_boundary using fd_copy from={} to={}",
                        c_from.to_string_lossy(),
                        c_to.to_string_lossy()
                    ));
                }
                return copyfile_manual_copy(c_from, c_to);
            }

            let request = ClonefileRequest {
                src_path: c_from.to_bytes().to_vec(),
                dst_path: c_to.to_bytes().to_vec(),
                flags: flags as u32,
            };

            match send_request(Request::Clonefile((b"1".to_vec(), request)), |response| match response {
                Response::Clonefile(_) => Some(()),
                _ => None,
            }) {
                Ok(_) => 0,
                Err(err) => {
                    if trace_copyfile_enabled()
                        && (raw_from.to_bytes().windows(b"bindgen".len()).any(|w| w == b"bindgen")
                            || raw_to.to_bytes().windows(b"bindgen".len()).any(|w| w == b"bindgen"))
                    {
                        spawn_log(&format!(
                            "clonefile trace daemon_err raw_from={} raw_to={} err={}",
                            raw_from.to_string_lossy(),
                            raw_to.to_string_lossy(),
                            err
                        ));
                        spawn_log(&format!(
                            "clonefile trace daemon_err falling back to fd_copy from={} to={}",
                            c_from.to_string_lossy(),
                            c_to.to_string_lossy()
                        ));
                    }
                    copyfile_manual_copy(c_from, c_to)
                }
            }
        }
    }

    /// Interposed fclonefileat function
    stackable_hooks::hook! {
        unsafe fn fclonefileat(from_fd: c_int, to_fd: c_int, to: *const c_char, flags: c_int) -> c_int => my_fclonefileat {
            if to.is_null() {
                return -1;
            }

            let c_to = unsafe { CStr::from_ptr(to) };

            log_message(&format!("interposing fclonefileat({}, {}, {}, flags={})",
                from_fd, to_fd, c_to.to_string_lossy(), flags));

            if trace_copyfile_enabled()
                && c_to
                    .to_bytes()
                    .windows(b"bindgen".len())
                    .any(|w| w == b"bindgen")
            {
                spawn_log(&format!(
                    "fclonefileat trace from_fd={} to_fd={} to={} flags={}",
                    from_fd,
                    to_fd,
                    c_to.to_string_lossy(),
                    flags
                ));
            }

            let resolved_dest = resolve_at_path(to_fd, c_to);
            if let Ok(dest_cstring) = CString::new(resolved_dest.as_os_str().as_bytes()) {
                if !should_forward_path_to_agentfs(dest_cstring.as_c_str()) {
                    return stackable_hooks::call_next!(from_fd, to_fd, to, flags);
                }
            }

            let mut src_stat: libc::stat = unsafe { std::mem::zeroed() };
            let src_mode = if unsafe { libc::fstat(from_fd, &mut src_stat) } == 0 {
                (src_stat.st_mode as libc::mode_t) & 0o777
            } else {
                0o644
            };

            let src_path = resolve_fd_path(from_fd);
            if trace_copyfile_enabled() && should_trace_build_artifact(c_to.to_bytes()) {
                let src_display = src_path
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "<unknown>".to_string());
                spawn_log(&format!(
                    "fclonefileat trace src_fd={} src_path={} dst_path={} flags={}",
                    from_fd,
                    src_display,
                    c_to.to_string_lossy(),
                    flags
                ));
            }

            let daemon_dest = match CString::new(resolved_dest.as_os_str().as_bytes()) {
                Ok(path) => path,
                Err(_) => return stackable_hooks::call_next!(from_fd, to_fd, to, flags),
            };

            if copyfile_manual_copy_from_fd(from_fd, daemon_dest.as_c_str(), src_mode) == 0 {
                return 0;
            }

            stackable_hooks::call_next!(from_fd, to_fd, to, flags)
        }
    }

    /// Interposed FSEventStreamCreate function - translate overlay paths to backstore paths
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

            // For in-memory AgentFS, we don't need path translation since there are no physical paths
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
            if let Err(e) = ensure_fsevents_port_registered() {
                log_message(&format!("Failed to register FSEvents port: {}", e));
            }

            // Call the original function
            stackable_hooks::call_next!(stream_ref, run_loop, run_loop_mode);
        }
    }

    /// Interposed FSEventStreamStop function - clean up callback information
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

    /// Interposed kevent function - filter and inject vnode events based on AgentFS state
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
    fn send_request_with_fd(request: Request, fd_to_send: c_int) -> Result<(), String> {
        use std::os::unix::io::AsRawFd;

        let stream_arc = {
            let stream_guard = STREAM.lock().unwrap();
            match stream_guard.as_ref() {
                Some(arc) => Arc::clone(arc),
                None => return Err("not connected to AgentFS control socket".to_string()),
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

        let mut len_buf = [0u8; 4];
        let mut msg_buf: Vec<u8>;
        let mut stream_guard = stream_arc.lock().unwrap();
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

            // Send the message with ancillary data
            let stream_fd = stream_guard.as_raw_fd();
            let send_result = libc::sendmsg(stream_fd, &msg as *const _, 0);

            if send_result == -1 {
                return Err(format!(
                    "sendmsg failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }

        // Now send the SSZ payload and read the response to keep the stream aligned.
        stream_guard
            .write_all(&ssz_bytes)
            .map_err(|e| format!("write SSZ payload: {}", e))?;

        stream_guard
            .read_exact(&mut len_buf)
            .map_err(|e| format!("read response length: {e}"))?;
        let msg_len = u32::from_le_bytes(len_buf) as usize;
        msg_buf = vec![0u8; msg_len];
        stream_guard
            .read_exact(&mut msg_buf)
            .map_err(|e| format!("read response: {e}"))?;

        match decode_ssz::<Response>(&msg_buf) {
            Ok(Response::Error(err)) => {
                return Err(format!(
                    "daemon error: {}",
                    String::from_utf8_lossy(&err.error)
                ));
            }
            Ok(_) => {}
            Err(e) => return Err(format!("decode response failed: {:?}", e)),
        }

        Ok(())
    }

    /// Request pending synthesized events from the daemon for a specific kqueue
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
