// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::copy_election::{ROLE_ACTIVE, ROLE_ALONE, ROLE_UNDECIDED, Seen, elect};
use libc::{c_char, c_int};

#[cfg(target_pointer_width = "64")]
#[allow(deprecated)] // macOS system header defines mach_header_64; keep for ABI compatibility
type MachHeader = libc::mach_header_64;

#[cfg(target_pointer_width = "32")]
type MachHeader = libc::mach_header;

extern "C" {
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_header(index: u32) -> *const MachHeader;
    #[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
    fn _dyld_get_image_name(index: u32) -> *const c_char;
    fn NSLookupSymbolInImage(
        image: *const MachHeader,
        symbol_name: *const c_char,
        options: u32,
    ) -> *mut c_void;
    fn NSAddressOfSymbol(symbol: *mut c_void) -> *mut c_void;
    /// `<mach-o/getsect.h>`: a section's contents in a loaded image, with the
    /// image's slide applied.
    fn getsectiondata(
        header: *const MachHeader,
        segment: *const c_char,
        section: *const c_char,
        size: *mut libc::c_ulong,
    ) -> *mut u8;
}

// `NSLookupSymbolInImage` options, as `<mach-o/dyld.h>` defines them
// (`BIND` 0, `BIND_NOW` 1, `BIND_FULLY` 2, `RETURN_ON_ERROR` 4). Every lookup
// here asks for `RETURN_ON_ERROR`: it looks for symbols an image may lack
// (most images export no registry), and a missing one must come back as null
// rather than end the process.
const NSLOOKUPSYMBOLINIMAGE_OPTION_BIND_NOW: u32 = 0x1;
const NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR: u32 = 0x4;

/// `MH_DYLIB` (`<mach-o/loader.h>`): the file type of a dynamic library.
const MH_DYLIB: u32 = 0x6;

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
            NSLOOKUPSYMBOLINIMAGE_OPTION_BIND_NOW | NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR,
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
///
/// `replacee` is this copy's own `__interpose` tuple's replacee for `symbol`
/// (what dyld bound it to). With several copies of this library loaded it is
/// where the real function is found (DESIGN.md, macOS, "Several copies"):
/// a scan of the images then returns another copy's dispatcher, because dyld
/// applies that copy's interposing to this copy's lookups.
pub unsafe fn resolve_original(
    symbol: &'static str,
    mach_symbol: &'static str,
    dispatch: *const c_void,
    replacee: *const c_void,
) -> *const c_void {
    if copy_role() != CopyRole::Alone {
        let real = resolve_past_copies(replacee);
        if !real.is_null() {
            return real;
        }
    }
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

/// The replacee dyld bound into an `__interpose` tuple of this image.
///
/// Read with a volatile load: the tuple is a Rust `static` whose initializer
/// names the hooked function, so an ordinary field read may be folded by the
/// optimiser into a reference to that symbol through this image's own symbol
/// pointer, which dyld binds by its own rules for an image's ordinary
/// imports, not necessarily to the value it wrote into the tuple.
/// [`resolve_past_copies`] needs the value in the tuple (DESIGN.md, macOS, "Several copies").
#[doc(hidden)]
pub fn bound_replacee(tuple: &'static Interpose) -> *const c_void {
    // SAFETY: `tuple` is a valid, aligned, initialised static; dyld writes it
    // only while binding the image, before any code of the image runs.
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!(tuple.replacee)) as *const c_void }
}

/// This copy's part when several copies of one stackable-hooks library (two
/// files of the same library, or two builds of it) are loaded into one
/// process (DESIGN.md, macOS, "Several copies").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyRole {
    /// The only copy of this library in the process.
    Alone,
    /// One of several, and the one whose hooks run: the copy loaded last,
    /// which dyld makes every other image's calls reach first.
    Active,
    /// One of several, and not the one whose hooks run (not the last loaded,
    /// or loaded with `dlopen` beside a copy already running its hooks): its
    /// hooks are not registered, and its dispatchers pass every call to the
    /// real function.
    Inactive,
}

/// The name of the section that holds a copy's role cell
/// ([`COPY_ROLE`]), in the `__DATA` segment. Mach-O section names are at most
/// 16 bytes. The name is the layout contract: the section holds exactly one
/// `AtomicU8` with a `copy_election::ROLE_*` value, and a different layout
/// would take a different name, so that no copy reads another's cell as
/// something it is not.
const COPY_ROLE_SECTION: &core::ffi::CStr = c"__stk_copy_role";

/// This copy's role cell (`copy_election`): undecided, then its
/// [`CopyRole`].
///
/// Kept in a section of its own, `__DATA,__stk_copy_role`, rather than
/// exported as a symbol, so that another copy finds it with `getsectiondata`
/// on that copy's image, as it finds the `__interpose` tuples, without a
/// symbol lookup (`NSLookupSymbolInImage` is deprecated) and whether or not
/// the image's symbols were stripped. An image without the section is a copy
/// built before it, whose role is unknown (DESIGN.md, macOS, "Several
/// copies").
///
/// `#[used]` keeps the static, which nothing but this copy's own code names,
/// through the linker's dead stripping (it marks the symbol
/// `no_dead_strip`) and LTO. `__DATA` stays writable for the life of the
/// process (dyld makes `__DATA_CONST` read-only after binding, not
/// `__DATA`), which the atomic needs: other copies write it too, with a
/// compare-and-swap. Every access, this copy's and the others', is atomic on
/// one naturally aligned byte, so the cell is shared memory between images
/// as an `AtomicU8` in a `static` may be between threads.
#[used]
#[link_section = "__DATA,__stk_copy_role"]
static COPY_ROLE: AtomicU8 = AtomicU8::new(ROLE_UNDECIDED);

/// This copy's [`CopyRole`]. Decided once, by this library's constructor
/// (or by a hooked call or a registration that runs before it), from the
/// images loaded at that moment and the other copies' role cells, unless a
/// later copy claimed it inactive first (`copy_election::elect`).
pub fn copy_role() -> CopyRole {
    let role = match COPY_ROLE.load(Ordering::Acquire) {
        ROLE_UNDECIDED => {
            // SAFETY: reads dyld's image list, the images' own headers and
            // the other copies' role cells.
            unsafe { decide_copy_role() }
        }
        decided => decided,
    };
    match role {
        ROLE_ALONE => CopyRole::Alone,
        ROLE_ACTIVE => CopyRole::Active,
        _ => CopyRole::Inactive,
    }
}

/// Whether this copy's hooks run: it is the only copy of this library in the
/// process, or the active one of several. A library built on
/// stackable-hooks skips its own initialisation (connecting to a server,
/// reporting the process) in an inactive copy, so that a process with two
/// copies of it behaves as with one.
pub fn this_copy_is_active() -> bool {
    copy_role() != CopyRole::Inactive
}

#[ctor::ctor]
fn decide_copy_role_at_load() {
    let _ = copy_role();
}

/// The images dyld loaded, as headers, in load order.
unsafe fn loaded_images() -> impl Iterator<Item = *const MachHeader> {
    (0.._dyld_image_count())
        .map(|index| _dyld_get_image_header(index))
        .filter(|header| !header.is_null())
}

/// `image`'s `__DATA,__interpose` tuples (empty when it has none).
unsafe fn interpose_tuples<'a>(image: *const MachHeader) -> &'a [Interpose] {
    let mut size: libc::c_ulong = 0;
    let data = getsectiondata(
        image,
        c"__DATA".as_ptr(),
        c"__interpose".as_ptr(),
        &mut size,
    );
    if data.is_null() || !(data as *const Interpose).is_aligned() {
        return &[];
    }
    core::slice::from_raw_parts(
        data as *const Interpose,
        size as usize / core::mem::size_of::<Interpose>(),
    )
}

/// Whether `image` is a stackable-hooks library: a dynamic library that
/// interposes something and exports the propagation registry every version
/// since 0.6.16 has (the marker the Linux resolver counts copies by too).
/// The main program is not counted: a program built with stackable-hooks
/// (a test of it) is not a library the loader inserted.
unsafe fn is_stackable_library(image: *const MachHeader) -> bool {
    if header_fields(image).0 != MH_DYLIB || interpose_tuples(image).is_empty() {
        return false;
    }
    !NSLookupSymbolInImage(
        image,
        c"___STACKABLE_PROPAGATION_REGISTRY".as_ptr(),
        NSLOOKUPSYMBOLINIMAGE_OPTION_RETURN_ON_ERROR,
    )
    .is_null()
}

/// `image`'s file type and number of load commands (`struct mach_header_64`
/// in `<mach-o/loader.h>`; libc deprecates its own copy of the structure in
/// favour of another crate, while its layout is fixed by the ABI).
#[allow(deprecated)]
unsafe fn header_fields(image: *const MachHeader) -> (u32, u32) {
    ((*image).filetype, (*image).ncmds)
}

/// `LC_ID_DYLIB` (`<mach-o/loader.h>`): a library's own install name.
const LC_ID_DYLIB: u32 = 0xd;

/// The file name of `image`'s install name (`LC_ID_DYLIB`), which names the
/// library rather than the file it was loaded from: cargo's `deps/` artifact
/// and the copy it places one level up, or an installed shim and a
/// development build of it, share it, while two different libraries built on
/// stackable-hooks do not.
unsafe fn library_name<'a>(image: *const MachHeader) -> Option<&'a [u8]> {
    let mut command = (image as *const u8).add(core::mem::size_of::<MachHeader>());
    for _ in 0..header_fields(image).1 {
        let cmd = (command as *const u32).read_unaligned();
        let size = (command as *const u32).add(1).read_unaligned() as usize;
        if size < 8 {
            return None;
        }
        if cmd == LC_ID_DYLIB {
            // `struct dylib_command`: cmd, cmdsize, then `dylib.name`, the
            // offset of the NUL-terminated name from the command's start.
            let offset = (command as *const u32).add(2).read_unaligned() as usize;
            if offset >= size {
                return None;
            }
            let name = core::ffi::CStr::from_ptr(command.add(offset) as *const c_char).to_bytes();
            return Some(match name.iter().rposition(|byte| *byte == b'/') {
                Some(slash) => &name[slash + 1..],
                None => name,
            });
        }
        command = command.add(size);
    }
    None
}

/// Whether `image` is a copy of the library named `name` ([`library_name`]).
unsafe fn is_copy_of(image: *const MachHeader, name: &[u8]) -> bool {
    is_stackable_library(image) && library_name(image) == Some(name)
}

/// Visit the loaded filesystem paths of every copy of THIS library (matching
/// this image's `LC_ID_DYLIB` install name), active and inactive alike. Never
/// visits another library (whose install name differs). Allocates nothing and
/// uses no large stack buffers.
#[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
pub(crate) unsafe fn visit_own_copy_paths(emit: &mut dyn FnMut(&[u8])) {
    let this_copy = this_image();
    let Some(my_name) = (!this_copy.is_null()).then(|| library_name(this_copy)).flatten() else {
        return;
    };
    let count = _dyld_image_count();
    for index in 0..count {
        let header = _dyld_get_image_header(index);
        if header.is_null() || !is_copy_of(header, my_name) {
            continue;
        }
        let name = _dyld_get_image_name(index);
        if !name.is_null() {
            let bytes = core::ffi::CStr::from_ptr(name).to_bytes();
            if !bytes.is_empty() {
                emit(bytes);
            }
        }
    }
}

/// The image that contains `address`, as its header.
unsafe fn image_of(address: *const c_void) -> *const MachHeader {
    let mut info = MaybeUninit::<libc::Dl_info>::uninit();
    if libc::dladdr(address, info.as_mut_ptr()) == 0 {
        return core::ptr::null();
    }
    info.assume_init().dli_fbase as *const MachHeader
}

/// This copy's own image, found from a function that is not exported.
unsafe fn this_image() -> *const MachHeader {
    image_of(this_image as *const c_void)
}

/// `image`'s role cell: its `__DATA,__stk_copy_role` section ([`COPY_ROLE`]).
/// `None` for an image without the section (a copy built before it) or with
/// one that does not hold exactly one aligned `AtomicU8`.
unsafe fn role_cell<'a>(image: *const MachHeader) -> Option<&'a AtomicU8> {
    let mut size: libc::c_ulong = 0;
    let data = getsectiondata(
        image,
        c"__DATA".as_ptr(),
        COPY_ROLE_SECTION.as_ptr(),
        &mut size,
    );
    let cell = data as *const AtomicU8;
    if cell.is_null() || size as usize != core::mem::size_of::<AtomicU8>() || !cell.is_aligned() {
        return None;
    }
    // SAFETY: the section is that copy's `COPY_ROLE`, a static `AtomicU8` in
    // writable memory that lives as long as its image, accessed only
    // atomically.
    Some(&*cell)
}

/// Several **copies of one library** are what this guards: two different
/// libraries built on stackable-hooks (the command-trace shim and the
/// AgentHarborFS interpose shim) each keep their hooks, as before.
///
/// The election itself is `copy_election::elect`; this supplies its view,
/// the copies of this library in dyld's image list in load order, each with
/// its role cell. Nothing here waits for another copy (DESIGN.md, macOS,
/// "Several copies", on dyld's loader lock).
unsafe fn decide_copy_role() -> u8 {
    let this_copy = this_image();
    let name = if this_copy.is_null() {
        None
    } else {
        library_name(this_copy)
    };
    let Some(name) = name else {
        // Not identifiable as a copy of anything: alone, as before.
        return match COPY_ROLE.compare_exchange(
            ROLE_UNDECIDED,
            ROLE_ALONE,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => ROLE_ALONE,
            Err(role) => role,
        };
    };
    elect(&COPY_ROLE, || {
        loaded_images().filter(move |image| is_copy_of(*image, name)).map(move |image| {
            if image == this_copy {
                Seen::This
            } else {
                Seen::Other(role_cell(image))
            }
        })
    })
}

/// The most copies [`resolve_past_copies`] passes through: far more than any
/// process loads, so a malformed chain cannot loop for ever.
const MAX_CHAINED_COPIES: usize = 16;

/// The real function behind `replacee`, the replacee dyld bound in a copy's
/// own `__interpose` tuple.
///
/// dyld chains the interposers of one function in load order: the first
/// copy's replacee is the real function, and each later copy's replacee is
/// the previous copy's replacement (its dispatcher). So while `replacee` lies
/// in a copy of this library, it is replaced by the replacee of that copy's
/// tuple whose replacement it is. Another library built on stackable-hooks
/// ends the walk, as the real function would. Null when the chain cannot be followed (a
/// copy without such a tuple); the caller then scans as with one copy.
unsafe fn resolve_past_copies(replacee: *const c_void) -> *const c_void {
    let Some(name) = library_name(this_image()) else {
        return core::ptr::null();
    };
    let mut current = replacee;
    for _ in 0..MAX_CHAINED_COPIES {
        if current.is_null() {
            return core::ptr::null();
        }
        let image = image_of(current);
        if image.is_null() || !is_copy_of(image, name) {
            return current;
        }
        let Some(tuple) = interpose_tuples(image)
            .iter()
            .find(|tuple| tuple.replacement as *const c_void == current)
        else {
            return core::ptr::null();
        };
        current = tuple.replacee as *const c_void;
    }
    core::ptr::null()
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
                        $crate::dyld_insert_libraries::bound_replacee(&[<__STACKABLE_INTERPOSE_ $real_fn>]),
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
                // An inactive copy (one of several, not the last loaded)
                // passes the call straight to the real function: dyld routes
                // the active copy's own calls here, so running the shared
                // chain would re-enter the active copy's hooks from inside
                // them (DESIGN.md, macOS, "Several copies"). The real
                // function is cached in the copy, not in the shared registry.
                if !$crate::dyld_insert_libraries::this_copy_is_active() {
                    static PRIVATE_REAL: ::core::sync::atomic::AtomicPtr<::core::ffi::c_void> =
                        ::core::sync::atomic::AtomicPtr::new(::core::ptr::null_mut());
                    let mut real = PRIVATE_REAL.load(::core::sync::atomic::Ordering::Acquire);
                    if real.is_null() {
                        real = $crate::dyld_insert_libraries::resolve_original(
                            concat!(stringify!($real_fn), "\0"),
                            concat!("_", stringify!($real_fn), "\0"),
                            [<__stackable_dispatch_ $real_fn>] as *const () as *const ::core::ffi::c_void,
                            $crate::dyld_insert_libraries::bound_replacee(&[<__STACKABLE_INTERPOSE_ $real_fn>]),
                        ) as *mut ::core::ffi::c_void;
                        PRIVATE_REAL.store(real, ::core::sync::atomic::Ordering::Release);
                    }
                    let real_fn: unsafe extern "C" fn($($t),*) -> $r = ::core::mem::transmute(real);
                    return $crate::__stackable_call_real_with_abi!($real_fn, real_fn, $($v),*);
                }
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
                // An inactive copy's hooks never run: the active copy's
                // registration is the one in the shared registry, so a call
                // runs each hook once however many copies are loaded.
                if !$crate::dyld_insert_libraries::this_copy_is_active() {
                    return;
                }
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
