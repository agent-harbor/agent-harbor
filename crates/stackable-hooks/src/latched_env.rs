// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The configuration a hooked process hands to every child, latched at load.
//!
//! Spec: `specs/Command-Execution-Tracing.md` § 8 "Propagation Cannot Be
//! Escaped". A library that uses stackable-hooks declares, by name, the
//! environment variables it reads its configuration from and how each one
//! propagates:
//!
//! - a **pinned group** ([`declare_pinned_group`]): when the group is *armed*
//!   (the library decided so at load — the exec-time veto being switched on),
//!   every child receives exactly the values the group had at load, absences
//!   included. A caller cannot unset one, empty it, point it elsewhere or add
//!   one the launcher left out. An unarmed group passes through untouched, so
//!   a caller may arm it for its children (arming only adds a check);
//! - an **overridable** variable ([`declare_overridable`]): a caller's
//!   non-empty value stands, but a removed or emptied one is restored to the
//!   value latched at load.
//!
//! Values are read with the C library's `getenv` once, from the declaring
//! library's constructor, and never change afterwards. The table is published
//! through an atomic pointer, so readers take no lock.
//!
//! The rebuild itself ([`EnvBuilder`]) runs inside exec hooks — often in the
//! child of a `vfork`, which shares its parent's memory — so it allocates
//! nothing from the heap: it measures the result, maps exactly that much with
//! `mmap(2)`, writes it there, and the block is released with `munmap(2)`
//! (<https://man7.org/linux/man-pages/man2/mmap.2.html>). Both are system
//! calls, safe in a `vfork` child.

use core::sync::atomic::{AtomicPtr, Ordering};
use std::ffi::CStr;

/// One latched variable.
struct LatchedVar {
    /// The name, without `=`.
    name: Box<[u8]>,
    /// The whole `NAME=value` entry as it was at load, or `None` when the
    /// variable was absent.
    entry: Option<Box<[u8]>>,
}

impl LatchedVar {
    fn capture(name: &str) -> Self {
        let cname = std::ffi::CString::new(name).expect("a variable name has no NUL");
        // SAFETY: a NUL-terminated name; the value is copied at once. The C
        // library's `getenv` is used rather than Rust's, whose environment
        // lock is not ours to take in a library constructor.
        let value = unsafe { libc::getenv(cname.as_ptr()) };
        let entry = (!value.is_null()).then(|| {
            // SAFETY: getenv returned a valid C string.
            let value = unsafe { CStr::from_ptr(value) }.to_bytes();
            let mut entry = Vec::with_capacity(name.len() + 1 + value.len());
            entry.extend_from_slice(name.as_bytes());
            entry.push(b'=');
            entry.extend_from_slice(value);
            entry.into_boxed_slice()
        });
        Self {
            name: name.as_bytes().into(),
            entry,
        }
    }

    /// The latched value (after `=`), when the variable was present.
    fn value(&self) -> Option<&[u8]> {
        self.entry.as_deref().map(|entry| &entry[self.name.len() + 1..])
    }
}

/// A group pinned as a whole while armed.
struct PinnedGroup {
    armed: bool,
    vars: Box<[LatchedVar]>,
}

/// Everything this library declared. Replaced (never mutated) on each
/// declaration, so a reader always sees a complete table.
#[derive(Default)]
struct Table {
    groups: Vec<PinnedGroup>,
    overridable: Vec<LatchedVar>,
}

/// This library's table. Each library that links stackable-hooks has its own
/// copy, and its own propagation hooks apply it: the hooks of every library
/// run in one chain, so every library's declarations reach the child.
static TABLE: AtomicPtr<Table> = AtomicPtr::new(core::ptr::null_mut());

/// Publish `update(current)` as the new table. Called from library
/// constructors only; the previous table is leaked on purpose, because a
/// reader in another thread may still hold it.
fn publish(update: impl Fn(&mut Table)) {
    loop {
        let current = TABLE.load(Ordering::Acquire);
        let mut next = Table::default();
        // SAFETY: a published table is never freed.
        if let Some(current) = unsafe { current.as_ref() } {
            next.groups.extend(current.groups.iter().map(|group| PinnedGroup {
                armed: group.armed,
                vars: group.vars.iter().map(clone_var).collect(),
            }));
            next.overridable.extend(current.overridable.iter().map(clone_var));
        }
        update(&mut next);
        let next = Box::into_raw(Box::new(next));
        if TABLE
            .compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return;
        }
        // SAFETY: `next` was never published.
        drop(unsafe { Box::from_raw(next) });
    }
}

fn clone_var(var: &LatchedVar) -> LatchedVar {
    LatchedVar {
        name: var.name.clone(),
        entry: var.entry.clone(),
    }
}

/// Declare `names` as one group pinned as a whole while `armed`. Call from
/// the library's constructor, after deciding whether the group is armed.
pub fn declare_pinned_group(names: &[&str], armed: bool) {
    let vars: Box<[LatchedVar]> = names.iter().map(|name| LatchedVar::capture(name)).collect();
    publish(|table| {
        table.groups.push(PinnedGroup {
            armed,
            vars: vars.iter().map(clone_var).collect(),
        })
    });
}

/// Declare `names` as overridable: restored in a child when a caller removed
/// or emptied them. Call from the library's constructor.
pub fn declare_overridable(names: &[&str]) {
    let vars: Vec<LatchedVar> = names.iter().map(|name| LatchedVar::capture(name)).collect();
    publish(|table| table.overridable.extend(vars.iter().map(clone_var)));
}

fn table() -> Option<&'static Table> {
    // SAFETY: a published table is never freed or mutated.
    unsafe { TABLE.load(Ordering::Acquire).as_ref() }
}

/// Is any pinned group armed? An armed process also drops `LD_AUDIT` from
/// its children: an audit module can rebind `execve` around the hooks
/// (rtld-audit(7), <https://man7.org/linux/man-pages/man7/rtld-audit.7.html>).
pub fn armed() -> bool {
    table().is_some_and(|table| table.groups.iter().any(|group| group.armed))
}

/// The name of an environment entry (the bytes before the first `=`).
fn entry_name(entry: &[u8]) -> &[u8] {
    entry.split(|byte| *byte == b'=').next().unwrap_or(entry)
}

/// The value of an environment entry (the bytes after the first `=`).
fn entry_value(entry: &[u8]) -> &[u8] {
    match entry.iter().position(|byte| *byte == b'=') {
        Some(at) => &entry[at + 1..],
        None => &[],
    }
}

/// The variable the dynamic linker reads its audit modules from.
const AUDIT_VAR: &[u8] = b"LD_AUDIT";

/// What happens to one entry of the caller's environment.
#[derive(Debug, PartialEq, Eq)]
enum Fate {
    Keep,
    Drop,
}

/// Decide an entry of the caller's environment against the table. The
/// injection variable is the caller's business (see [`EnvBuilder`]).
fn fate(table: Option<&Table>, armed: bool, entry: &[u8]) -> Fate {
    let name = entry_name(entry);
    if armed && name == AUDIT_VAR {
        return Fate::Drop;
    }
    let Some(table) = table else {
        return Fate::Keep;
    };
    let pinned = table
        .groups
        .iter()
        .filter(|group| group.armed)
        .any(|group| group.vars.iter().any(|var| &*var.name == name));
    if pinned {
        return Fate::Drop;
    }
    // An emptied overridable variable gives way to its latched value — when
    // there is one; otherwise the caller's empty value is all there is.
    let emptied_and_restorable = table.overridable.iter().any(|var| {
        &*var.name == name
            && entry_value(entry).is_empty()
            && var.value().is_some_and(|v| !v.is_empty())
    });
    if emptied_and_restorable {
        Fate::Drop
    } else {
        Fate::Keep
    }
}

/// Where the bytes of an environment block go: counted first, then written.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
trait Sink {
    /// One entry, the concatenation of `parts`.
    fn entry(&mut self, parts: &[&[u8]]);
}

/// Counts the entries and bytes of a block.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
#[derive(Default)]
struct Counter {
    entries: usize,
    bytes: usize,
}

#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
impl Sink for Counter {
    fn entry(&mut self, parts: &[&[u8]]) {
        self.entries += 1;
        self.bytes += parts.iter().map(|part| part.len()).sum::<usize>() + 1;
    }
}

/// Writes entries into a mapped block of the size [`Counter`] measured.
///
/// The two passes read the caller's environment twice, and another thread may
/// change the process environment in between, so the second pass can be
/// longer than the first: the writer never goes past what was measured, and
/// says so in `overflowed` instead (the block is then discarded).
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
struct Writer {
    pointers: *mut *mut libc::c_char,
    strings: *mut u8,
    entries: usize,
    used: usize,
    /// What [`Counter`] measured: the entries and string bytes mapped.
    max_entries: usize,
    capacity: usize,
    overflowed: bool,
}

#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
impl Sink for Writer {
    fn entry(&mut self, parts: &[&[u8]]) {
        let len = parts.iter().map(|part| part.len()).sum::<usize>() + 1;
        if self.overflowed || self.entries >= self.max_entries || self.used + len > self.capacity {
            self.overflowed = true;
            return;
        }
        // SAFETY: the checks above keep this entry inside the mapped block.
        unsafe {
            let start = self.strings.add(self.used);
            let mut at = start;
            for part in parts {
                core::ptr::copy_nonoverlapping(part.as_ptr(), at, part.len());
                at = at.add(part.len());
            }
            *at = 0;
            *self.pointers.add(self.entries) = start.cast();
            self.used += at.offset_from(start) as usize + 1;
            self.entries += 1;
        }
    }
}

/// The most pieces the injection entry is built from: the name, `=`, the
/// caller's value, and a separator and a path for each propagated library.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
const MAX_INJECTION_PARTS: usize = 64;

/// Where the bytes of an environment block go: counted first, then written.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
trait Sink {
    /// Start a new environment entry.
    fn begin_entry(&mut self);
    /// Append `part` to the current environment entry.
    fn write_part(&mut self, part: &[u8]);
    /// Finish the current environment entry with its NUL terminator.
    fn end_entry(&mut self);

    /// One entry, the concatenation of `parts`.
    fn entry(&mut self, parts: &[&[u8]]) {
        self.begin_entry();
        for part in parts {
            self.write_part(part);
        }
        self.end_entry();
    }
}

/// Counts the entries and bytes of a block.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
#[derive(Default)]
struct Counter {
    entries: usize,
    bytes: usize,
}

#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
impl Sink for Counter {
    fn begin_entry(&mut self) {
        self.entries += 1;
    }

    fn write_part(&mut self, part: &[u8]) {
        self.bytes += part.len();
    }

    fn end_entry(&mut self) {
        self.bytes += 1;
    }
}

/// Writes entries into a mapped block of the size [`Counter`] measured.
///
/// The two passes read the caller's environment twice, and another thread may
/// change the process environment in between, so the second pass can be
/// longer than the first: the writer never goes past what was measured, and
/// says so in `overflowed` instead (the block is then discarded).
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
struct Writer {
    pointers: *mut *mut libc::c_char,
    strings: *mut u8,
    entries: usize,
    used: usize,
    entry_start: usize,
    /// What [`Counter`] measured: the entries and string bytes mapped.
    max_entries: usize,
    capacity: usize,
    overflowed: bool,
}

#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
impl Sink for Writer {
    fn begin_entry(&mut self) {
        if self.overflowed || self.entries >= self.max_entries {
            self.overflowed = true;
            return;
        }
        self.entry_start = self.used;
    }

    fn write_part(&mut self, part: &[u8]) {
        if self.overflowed || self.used + part.len() > self.capacity {
            self.overflowed = true;
            return;
        }
        if !part.is_empty() {
            // SAFETY: bounds checked against `self.capacity` above.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    part.as_ptr(),
                    self.strings.add(self.used),
                    part.len(),
                );
            }
            self.used += part.len();
        }
    }

    fn end_entry(&mut self) {
        if self.overflowed || self.used + 1 > self.capacity {
            self.overflowed = true;
            return;
        }
        // SAFETY: bounds checked against `self.max_entries` and `self.capacity`.
        unsafe {
            *self.strings.add(self.used) = 0;
            *self.pointers.add(self.entries) = self.strings.add(self.entry_start).cast();
        }
        self.used += 1;
        self.entries += 1;
    }
}

/// Whether `byte` separates entries of the injection variable as the loader
/// reads it: glibc's `ld.so` splits `LD_PRELOAD` on colons and spaces
/// (ld.so(8), <https://man7.org/linux/man-pages/man8/ld.so.8.html>), dyld
/// splits `DYLD_INSERT_LIBRARIES` on colons.
pub fn is_injection_separator(byte: u8, separator: u8) -> bool {
    byte == separator || (cfg!(target_env = "gnu") && byte == b' ')
}

/// The injection variable's value for a child, as pieces written into
/// `out` (their concatenation is the value); returns how many were written.
///
/// `existing` (the caller's value, `None` when it passed none) is kept byte
/// for byte, order included: the child must still load every library its
/// parent asked for (another tracer, a sanitizer runtime, a filesystem
/// monitor), and a library the caller already names keeps its place. Each of
/// `libraries` (joined by `separator`) that `existing` does not name --- by
/// the same path, or by another path to the same file (`same_library`) --- is
/// appended, after a separator unless the value is empty or already ends in
/// one. Nothing is allocated: this runs in exec hooks, in `vfork` children
/// too. Libraries past the slots `out` holds are dropped, and `out` must hold
/// at least one slot.
pub fn merge_injection_parts<'a>(
    existing: Option<&'a [u8]>,
    libraries: &'a [u8],
    separator: &'a [u8],
    same_library: fn(&[u8], &[u8]) -> bool,
    out: &mut [&'a [u8]],
) -> usize {
    let existing = existing.unwrap_or_default();
    let sep = separator.first().copied().unwrap_or(b':');
    let entries = || {
        existing
            .split(move |byte| is_injection_separator(*byte, sep))
            .filter(|entry| !entry.is_empty())
    };
    out[0] = existing;
    let mut used = 1;
    let mut ends_open = existing.last().is_some_and(|byte| !is_injection_separator(*byte, sep));
    for library in libraries.split(|byte| *byte == sep).filter(|library| !library.is_empty()) {
        let named = entries().any(|entry| entry == library || same_library(entry, library));
        if named || used + 2 > out.len() {
            continue;
        }
        if ends_open {
            out[used] = separator;
            used += 1;
        }
        out[used] = library;
        used += 1;
        ends_open = true;
    }
    used
}

/// Header in front of a mapped block, so the block can be released from the
/// `envp` pointer alone.
#[repr(C)]
struct BlockHeader {
    magic: usize,
    len: usize,
}

const BLOCK_MAGIC: usize = 0x5348_4b45_4e56_0001; // "SHKENV" v1

/// The pieces a child environment is built from.
#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
pub struct EnvBuilder<'a> {
    /// The caller's entries (an empty slice for an empty or NULL `envp`).
    pub source: &'a [*const libc::c_char],
    /// The injection variable's name (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`).
    pub inject_var: &'a [u8],
    /// The separator of the injection variable's list.
    pub separator: u8,
    /// The libraries every child must load, in order, or `None` to leave the
    /// injection variable to [`EnvBuilder::inject_replacement`].
    pub libraries: Option<&'a [u8]>,
    /// When `libraries` is `None`: the replacement for the caller's injection
    /// entry (`Some(None)` drops it, `None` keeps it as it is).
    pub inject_replacement: Option<Option<&'a [u8]>>,
    /// Whether a caller's injection entry that is not a library's path is
    /// another path to it (the same file); such a library is not named twice.
    pub same_library: fn(&[u8], &[u8]) -> bool,
}

#[cfg(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
))]
impl EnvBuilder<'_> {
    /// Emit the child's environment into `sink`.
    fn emit(&self, sink: &mut dyn Sink) {
        let table = table();
        let armed = armed();
        // The injection variable keeps the caller's position (it is emitted
        // where the caller had it, once), or goes last when the caller had none.
        let mut injected = false;
        for &raw in self.source {
            // SAFETY: the caller's envp holds valid C strings.
            let entry = unsafe { CStr::from_ptr(raw) }.to_bytes();
            if entry_name(entry) == self.inject_var {
                if !injected {
                    self.emit_injection(sink, Some(entry_value(entry)));
                    injected = true;
                }
                continue;
            }
            if fate(table, armed, entry) == Fate::Keep {
                sink.entry(&[entry]);
            }
        }
        if let Some(table) = table {
            for group in table.groups.iter().filter(|group| group.armed) {
                for var in group.vars.iter() {
                    if let Some(entry) = var.entry.as_deref() {
                        sink.entry(&[entry]);
                    }
                }
            }
            for var in &table.overridable {
                let Some(latched) = var.entry.as_deref() else {
                    continue;
                };
                if var.value().is_some_and(|value| value.is_empty()) {
                    continue;
                }
                let caller_has_value = self.source.iter().any(|&raw| {
                    // SAFETY: as above.
                    let entry = unsafe { CStr::from_ptr(raw) }.to_bytes();
                    entry_name(entry) == &*var.name && !entry_value(entry).is_empty()
                });
                if !caller_has_value {
                    sink.entry(&[latched]);
                }
            }
        }
        if !injected {
            self.emit_injection(sink, None);
        }
    }

    /// The injection variable: the caller's value kept byte for byte, order
    /// included, then each propagated library it does not already name
    /// ([`merge_injection_parts`]).
    fn emit_injection(&self, sink: &mut dyn Sink, caller: Option<&[u8]>) {
        let Some(libraries) = self.libraries else {
            match (self.inject_replacement, caller) {
                (Some(Some(replacement)), _) => sink.entry(&[replacement]),
                (Some(None), _) => {}
                (None, Some(value)) => sink.entry(&[self.inject_var, b"=", value]),
                (None, None) => {}
            }
            return;
        };
        let mut parts: [&[u8]; MAX_INJECTION_PARTS] = [&[]; MAX_INJECTION_PARTS];
        parts[0] = self.inject_var;
        parts[1] = b"=";
        let used = 2 + merge_injection_parts(
            caller,
            libraries,
            core::slice::from_ref(&self.separator),
            self.same_library,
            &mut parts[2..],
        );
        sink.entry(&parts[..used]);
    }

    /// Build the block. Returns a NULL-terminated `envp` in a mapped block,
    /// or NULL when it could not be built: the mapping failed, or the
    /// environment grew between the measuring and the writing pass. A caller
    /// in an armed process must then refuse the exec (see
    /// `auto_propagation::rebuild_required`); one in an unarmed process
    /// passes its own environment unchanged.
    ///
    /// # Safety
    ///
    /// `source` must hold valid C strings. Release the result with
    /// [`release`].
    pub unsafe fn build(&self) -> *mut *mut libc::c_char {
        let mut counter = Counter::default();
        self.emit(&mut counter);
        let header = core::mem::size_of::<BlockHeader>();
        let pointers = (counter.entries + 1) * core::mem::size_of::<*mut libc::c_char>();
        let len = header + pointers + counter.bytes;
        let base = libc::mmap(
            core::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if base == libc::MAP_FAILED {
            return core::ptr::null_mut();
        }
        let base = base.cast::<u8>();
        base.cast::<BlockHeader>().write(BlockHeader {
            magic: BLOCK_MAGIC,
            len,
        });
        let envp = base.add(header).cast::<*mut libc::c_char>();
        let mut writer = Writer {
            pointers: envp,
            strings: base.add(header + pointers),
            entries: 0,
            used: 0,
            max_entries: counter.entries,
            capacity: counter.bytes,
            overflowed: false,
        };
        self.emit(&mut writer);
        if writer.overflowed {
            libc::munmap(base.cast(), len);
            return core::ptr::null_mut();
        }
        *envp.add(writer.entries) = core::ptr::null_mut();
        envp
    }
}

/// Callback that yields each propagated library path slice without allocating.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
pub type LibraryVisitor<'a> = &'a dyn Fn(&mut dyn FnMut(&[u8]));

/// Predicate selecting entries in the injection variable that name this
/// library (or another loaded copy of the same library).
#[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
pub type OwnLibraryMatcher<'a> = &'a dyn Fn(&[u8]) -> bool;

/// How [`EnvBuilder`] constructs the injection variable (`LD_PRELOAD` /
/// `DYLD_INSERT_LIBRARIES`) directly into the mapped environment block without
/// fixed-size stack buffers or heap allocations.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
pub enum InjectionPlan<'a> {
    /// Preserve the caller's existing value byte-for-byte and append each
    /// library yielded by `visit` that is not already present.
    Merge { visit: LibraryVisitor<'a> },
    /// Remove only this library's own entry (when `Some`), preserve all
    /// remaining entries without truncation, and append each library yielded
    /// by `visit_extra` that is not already present. When `strip_own` is
    /// `None`, preserves the caller's existing entries intact (fail closed).
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    StripOwnAndMerge {
        strip_own: Option<&'a [u8]>,
        visit_extra: LibraryVisitor<'a>,
    },
    /// Remove only entries matching `is_own` (when `Some`), preserve all
    /// remaining entries without truncation, and append each library yielded
    /// by `visit_extra` that is not already present. When `is_own` is `None`,
    /// preserves the caller's existing entries intact (fail closed).
    #[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
    StripOwnAndMerge {
        is_own: Option<OwnLibraryMatcher<'a>>,
        visit_extra: LibraryVisitor<'a>,
    },
}

/// The pieces a child environment is built from.
#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
pub struct EnvBuilder<'a> {
    /// The caller's entries (an empty slice for an empty or NULL `envp`).
    pub source: &'a [*const libc::c_char],
    /// The injection variable's name (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`).
    pub inject_var: &'a [u8],
    /// The separator of the injection variable's list.
    pub separator: u8,
    /// Streaming plan for building the injection variable.
    pub injection: InjectionPlan<'a>,
    /// Whether a caller's injection entry that is not a library's path is
    /// another path to it (the same file); such a library is not named twice.
    pub same_library: fn(&[u8], &[u8]) -> bool,
}

#[cfg(not(all(
    any(target_os = "macos", target_os = "ios"),
    not(ah_shim_own_strip_macos)
)))]
impl EnvBuilder<'_> {
    /// Emit the child's environment into `sink`.
    fn emit(&self, sink: &mut dyn Sink) {
        let table = table();
        let armed = armed();
        // The injection variable keeps the caller's position (it is emitted
        // where the caller had it, once), or goes last when the caller had none.
        let mut injected = false;
        for &raw in self.source {
            // SAFETY: the caller's envp holds valid C strings.
            let entry = unsafe { CStr::from_ptr(raw) }.to_bytes();
            if entry_name(entry) == self.inject_var {
                if !injected {
                    self.emit_injection(sink, Some(entry_value(entry)));
                    injected = true;
                }
                continue;
            }
            if fate(table, armed, entry) == Fate::Keep {
                sink.entry(&[entry]);
            }
        }
        if let Some(table) = table {
            for group in table.groups.iter().filter(|group| group.armed) {
                for var in group.vars.iter() {
                    if let Some(entry) = var.entry.as_deref() {
                        sink.entry(&[entry]);
                    }
                }
            }
            for var in &table.overridable {
                let Some(latched) = var.entry.as_deref() else {
                    continue;
                };
                if var.value().is_some_and(|value| value.is_empty()) {
                    continue;
                }
                let caller_has_value = self.source.iter().any(|&raw| {
                    // SAFETY: as above.
                    let entry = unsafe { CStr::from_ptr(raw) }.to_bytes();
                    entry_name(entry) == &*var.name && !entry_value(entry).is_empty()
                });
                if !caller_has_value {
                    sink.entry(&[latched]);
                }
            }
        }
        if !injected {
            self.emit_injection(sink, None);
        }
    }

    /// Whether `visit` yields a library equal to `candidate` at any index `< before_index`.
    fn visited_earlier(
        visit: LibraryVisitor<'_>,
        before_index: usize,
        candidate: &[u8],
        same_library: fn(&[u8], &[u8]) -> bool,
    ) -> bool {
        let mut seen = false;
        let mut idx = 0usize;
        visit(&mut |prev| {
            if idx < before_index
                && !seen
                && !prev.is_empty()
                && (prev == candidate || same_library(prev, candidate))
            {
                seen = true;
            }
            idx += 1;
        });
        seen
    }

    /// Stream the injection variable directly into `sink` without fixed-size
    /// stack byte buffers or heap allocations.
    fn emit_injection(&self, sink: &mut dyn Sink, caller: Option<&[u8]>) {
        let sep = self.separator;
        let sep_slice = core::slice::from_ref(&self.separator);
        let same_library = self.same_library;

        match self.injection {
            InjectionPlan::Merge { visit } => {
                let existing = caller.unwrap_or_default();
                let mut any_extra = false;
                visit(&mut |lib| {
                    if !lib.is_empty() {
                        any_extra = true;
                    }
                });
                if caller.is_none() && !any_extra {
                    return;
                }
                sink.begin_entry();
                sink.write_part(self.inject_var);
                sink.write_part(b"=");
                sink.write_part(existing);
                let mut ends_open =
                    existing.last().is_some_and(|byte| !is_injection_separator(*byte, sep));
                let mut idx = 0usize;
                visit(&mut |lib| {
                    let current_idx = idx;
                    idx += 1;
                    if lib.is_empty() {
                        return;
                    }
                    let in_existing = existing
                        .split(|byte| is_injection_separator(*byte, sep))
                        .filter(|entry| !entry.is_empty())
                        .any(|entry| entry == lib || same_library(entry, lib));
                    if in_existing || Self::visited_earlier(visit, current_idx, lib, same_library) {
                        return;
                    }
                    if ends_open {
                        sink.write_part(sep_slice);
                    }
                    sink.write_part(lib);
                    ends_open = true;
                });
                sink.end_entry();
            }
            #[cfg(not(any(target_os = "macos", target_os = "ios")))]
            InjectionPlan::StripOwnAndMerge {
                strip_own,
                visit_extra,
            } => {
                let is_stripped = |entry: &[u8]| -> bool {
                    strip_own.is_some_and(|own| entry == own || same_library(entry, own))
                };
                let caller_has_kept = caller.is_some_and(|raw| {
                    if strip_own.is_none() {
                        !raw.is_empty()
                    } else {
                        raw.split(|byte| is_injection_separator(*byte, sep))
                            .filter(|entry| !entry.is_empty())
                            .any(|entry| !is_stripped(entry))
                    }
                });
                let mut extra_has_any = false;
                visit_extra(&mut |lib| {
                    if !lib.is_empty() {
                        extra_has_any = true;
                    }
                });
                if !caller_has_kept && !extra_has_any {
                    return;
                }

                sink.begin_entry();
                sink.write_part(self.inject_var);
                sink.write_part(b"=");
                let mut ends_open = false;

                if let Some(raw) = caller {
                    if strip_own.is_none() {
                        sink.write_part(raw);
                        ends_open =
                            raw.last().is_some_and(|byte| !is_injection_separator(*byte, sep));
                    } else {
                        for entry in raw
                            .split(|byte| is_injection_separator(*byte, sep))
                            .filter(|entry| !entry.is_empty())
                        {
                            if is_stripped(entry) {
                                continue;
                            }
                            if ends_open {
                                sink.write_part(sep_slice);
                            }
                            sink.write_part(entry);
                            ends_open = true;
                        }
                    }
                }

                let mut idx = 0usize;
                visit_extra(&mut |lib| {
                    let current_idx = idx;
                    idx += 1;
                    if lib.is_empty() {
                        return;
                    }
                    let in_kept_caller = caller.is_some_and(|raw| {
                        raw.split(|byte| is_injection_separator(*byte, sep))
                            .filter(|entry| !entry.is_empty() && !is_stripped(entry))
                            .any(|entry| entry == lib || same_library(entry, lib))
                    });
                    if in_kept_caller
                        || Self::visited_earlier(visit_extra, current_idx, lib, same_library)
                    {
                        return;
                    }
                    if ends_open {
                        sink.write_part(sep_slice);
                    }
                    sink.write_part(lib);
                    ends_open = true;
                });
                sink.end_entry();
            }
            #[cfg(all(any(target_os = "macos", target_os = "ios"), ah_shim_own_strip_macos))]
            InjectionPlan::StripOwnAndMerge {
                is_own,
                visit_extra,
            } => {
                let is_stripped = |entry: &[u8]| -> bool { is_own.is_some_and(|m| m(entry)) };
                let caller_has_kept = caller.is_some_and(|raw| {
                    if is_own.is_none() {
                        !raw.is_empty()
                    } else {
                        raw.split(|byte| is_injection_separator(*byte, sep))
                            .filter(|entry| !entry.is_empty())
                            .any(|entry| !is_stripped(entry))
                    }
                });
                let mut extra_has_any = false;
                visit_extra(&mut |lib| {
                    if !lib.is_empty() {
                        extra_has_any = true;
                    }
                });
                if !caller_has_kept && !extra_has_any {
                    return;
                }

                sink.begin_entry();
                sink.write_part(self.inject_var);
                sink.write_part(b"=");
                let mut ends_open = false;

                if let Some(raw) = caller {
                    if is_own.is_none() {
                        sink.write_part(raw);
                        ends_open =
                            raw.last().is_some_and(|byte| !is_injection_separator(*byte, sep));
                    } else {
                        for entry in raw
                            .split(|byte| is_injection_separator(*byte, sep))
                            .filter(|entry| !entry.is_empty())
                        {
                            if is_stripped(entry) {
                                continue;
                            }
                            if ends_open {
                                sink.write_part(sep_slice);
                            }
                            sink.write_part(entry);
                            ends_open = true;
                        }
                    }
                }

                let mut idx = 0usize;
                visit_extra(&mut |lib| {
                    let current_idx = idx;
                    idx += 1;
                    if lib.is_empty() {
                        return;
                    }
                    let in_kept_caller = caller.is_some_and(|raw| {
                        raw.split(|byte| is_injection_separator(*byte, sep))
                            .filter(|entry| !entry.is_empty() && !is_stripped(entry))
                            .any(|entry| entry == lib || same_library(entry, lib))
                    });
                    if in_kept_caller
                        || Self::visited_earlier(visit_extra, current_idx, lib, same_library)
                    {
                        return;
                    }
                    if ends_open {
                        sink.write_part(sep_slice);
                    }
                    sink.write_part(lib);
                    ends_open = true;
                });
                sink.end_entry();
            }
        }
    }

    /// Build the block. Returns a NULL-terminated `envp` in a mapped block,
    /// or NULL when it could not be built: the mapping failed, or the
    /// environment grew between the measuring and the writing pass. A caller
    /// in an armed process must then refuse the exec (see
    /// `auto_propagation::rebuild_required`); one in an unarmed process
    /// passes its own environment unchanged.
    ///
    /// # Safety
    ///
    /// `source` must hold valid C strings. Release the result with
    /// [`release`].
    pub unsafe fn build(&self) -> *mut *mut libc::c_char {
        let mut counter = Counter::default();
        self.emit(&mut counter);
        let header = core::mem::size_of::<BlockHeader>();
        let pointers = (counter.entries + 1) * core::mem::size_of::<*mut libc::c_char>();
        let len = header + pointers + counter.bytes;
        let base = libc::mmap(
            core::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if base == libc::MAP_FAILED {
            return core::ptr::null_mut();
        }
        let base = base.cast::<u8>();
        base.cast::<BlockHeader>().write(BlockHeader {
            magic: BLOCK_MAGIC,
            len,
        });
        let envp = base.add(header).cast::<*mut libc::c_char>();
        let mut writer = Writer {
            pointers: envp,
            strings: base.add(header + pointers),
            entries: 0,
            used: 0,
            entry_start: 0,
            max_entries: counter.entries,
            capacity: counter.bytes,
            overflowed: false,
        };
        self.emit(&mut writer);
        if writer.overflowed {
            libc::munmap(base.cast(), len);
            return core::ptr::null_mut();
        }
        *envp.add(writer.entries) = core::ptr::null_mut();
        envp
    }
}

/// Release a block made by [`EnvBuilder::build`].
///
/// # Safety
///
/// `envp` must have come from [`EnvBuilder::build`] and not been released.
pub unsafe fn release(envp: *mut *mut libc::c_char) {
    if envp.is_null() {
        return;
    }
    let base = envp.cast::<u8>().sub(core::mem::size_of::<BlockHeader>());
    let header = base.cast::<BlockHeader>().read();
    if header.magic == BLOCK_MAGIC {
        libc::munmap(base.cast(), header.len);
    }
}

/// The entries of a NULL-terminated `envp` as a slice, without allocating.
/// A NULL `envp` is an empty environment, as execve(2) treats it on Linux.
///
/// # Safety
///
/// `envp` must be NULL or a NULL-terminated array of valid C strings that
/// outlives the returned slice.
pub unsafe fn entries<'a>(envp: *const *mut libc::c_char) -> &'a [*const libc::c_char] {
    if envp.is_null() {
        return &[];
    }
    let mut count = 0;
    while !(*envp.add(count)).is_null() {
        count += 1;
    }
    core::slice::from_raw_parts(envp.cast::<*const libc::c_char>(), count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    /// Build an environment from `source` with the given table and return
    /// it as strings, so the tests read like the spec's rules.
    fn rebuild(table: Table, source: &[&str], libraries: Option<&str>) -> Vec<String> {
        let previous = TABLE.swap(Box::into_raw(Box::new(table)), Ordering::AcqRel);
        let owned: Vec<CString> = source.iter().map(|s| CString::new(*s).unwrap()).collect();
        let pointers: Vec<*const libc::c_char> = owned.iter().map(|s| s.as_ptr()).collect();
        #[cfg(all(
            any(target_os = "macos", target_os = "ios"),
            not(ah_shim_own_strip_macos)
        ))]
        let builder = EnvBuilder {
            source: &pointers,
            inject_var: b"LD_PRELOAD",
            separator: b':',
            libraries: libraries.map(str::as_bytes),
            inject_replacement: None,
            same_library: |_, _| false,
        };
        #[cfg(not(all(
            any(target_os = "macos", target_os = "ios"),
            not(ah_shim_own_strip_macos)
        )))]
        let visit = |emit: &mut dyn FnMut(&[u8])| {
            if let Some(libs) = libraries {
                for part in libs.as_bytes().split(|b| *b == b':').filter(|p| !p.is_empty()) {
                    emit(part);
                }
            }
        };
        #[cfg(not(all(
            any(target_os = "macos", target_os = "ios"),
            not(ah_shim_own_strip_macos)
        )))]
        let builder = EnvBuilder {
            source: &pointers,
            inject_var: b"LD_PRELOAD",
            separator: b':',
            injection: InjectionPlan::Merge { visit: &visit },
            same_library: |_, _| false,
        };
        let envp = unsafe { builder.build() };
        assert!(!envp.is_null(), "the block must map");
        let mut out = Vec::new();
        unsafe {
            let mut at = 0;
            while !(*envp.add(at)).is_null() {
                out.push(CStr::from_ptr(*envp.add(at)).to_string_lossy().into_owned());
                at += 1;
            }
            release(envp);
        }
        TABLE.store(previous, Ordering::Release);
        out
    }

    fn var(name: &str, value: Option<&str>) -> LatchedVar {
        LatchedVar {
            name: name.as_bytes().into(),
            entry: value.map(|value| format!("{name}={value}").into_bytes().into_boxed_slice()),
        }
    }

    fn veto_table(armed: bool) -> Table {
        Table {
            groups: vec![PinnedGroup {
                armed,
                vars: vec![
                    var("VETO", Some("1")),
                    var("VETO_SOCKET", Some("/session.sock")),
                    var("SESSION", None),
                ]
                .into_boxed_slice(),
            }],
            overridable: vec![var("TRACE", Some("/trace.sock"))],
        }
    }

    // The tests below share the process-wide TABLE, so they run as one.
    #[test]
    fn the_rebuild_applies_the_table() {
        // An armed group is pinned as a whole: unset, emptied, redirected or
        // added-where-absent all come back as they were at load.
        let out = rebuild(
            veto_table(true),
            &[
                "PATH=/bin",
                "VETO_SOCKET=/elsewhere",
                "SESSION=other",
                "VETO=",
            ],
            Some("/shim.so"),
        );
        assert!(out.contains(&"PATH=/bin".to_string()), "{out:?}");
        assert!(out.contains(&"VETO=1".to_string()), "{out:?}");
        assert!(
            out.contains(&"VETO_SOCKET=/session.sock".to_string()),
            "{out:?}"
        );
        assert!(
            !out.iter().any(|e| e.starts_with("SESSION=")),
            "an absence is pinned: {out:?}"
        );
        assert!(!out.contains(&"VETO=".to_string()), "{out:?}");

        // Unarmed: the caller's values pass through, so a caller may arm.
        let out = rebuild(
            veto_table(false),
            &["VETO=1", "SESSION=s"],
            Some("/shim.so"),
        );
        assert!(
            out.contains(&"VETO=1".to_string()) && out.contains(&"SESSION=s".to_string()),
            "{out:?}"
        );
        assert!(
            !out.contains(&"VETO_SOCKET=/session.sock".to_string()),
            "{out:?}"
        );

        // Overridable: a caller's value stands, an emptied or missing one is
        // restored.
        let out = rebuild(veto_table(true), &["TRACE=/nested.sock"], Some("/shim.so"));
        assert!(out.contains(&"TRACE=/nested.sock".to_string()), "{out:?}");
        let out = rebuild(veto_table(true), &["TRACE="], Some("/shim.so"));
        assert_eq!(
            out.iter().filter(|e| e.starts_with("TRACE=")).collect::<Vec<_>>(),
            ["TRACE=/trace.sock"]
        );
        let out = rebuild(veto_table(true), &[], Some("/shim.so"));
        assert!(out.contains(&"TRACE=/trace.sock".to_string()), "{out:?}");

        // The preload is merged: the caller's value kept byte for byte, a
        // library it already names left where it is, a missing one appended.
        //
        // The space-separated form is glibc's alone, and so is this
        // expectation: `is_injection_separator` counts `' '` only under
        // `cfg!(target_env = "gnu")`, because that is where `LD_PRELOAD`
        // accepts spaces -- macOS' `DYLD_INSERT_LIBRARIES` is colon-only. So
        // off GNU the merge cannot see the `/shim.so` inside
        // `/user.so /shim.so` and appends it, which is correct for the
        // platform. Asserting the GNU reading everywhere failed the darwin leg
        // on every run that reached it while passing on Linux.
        let out = rebuild(
            veto_table(true),
            &["LD_PRELOAD=/user.so /shim.so:/other.so"],
            Some("/shim.so"),
        );
        if cfg!(target_env = "gnu") {
            assert!(
                out.contains(&"LD_PRELOAD=/user.so /shim.so:/other.so".to_string()),
                "a space-separated library this value already names is not appended: {out:?}"
            );
        } else {
            assert!(
                out.contains(&"LD_PRELOAD=/user.so /shim.so:/other.so:/shim.so".to_string()),
                "off GNU a space is not a separator, so the shim is appended: {out:?}"
            );
        }
        // Colon-separated, so every platform reads it the same way: a library
        // the value already names is left where it is.
        let out = rebuild(
            veto_table(true),
            &["LD_PRELOAD=/user.so:/shim.so:/other.so"],
            Some("/shim.so"),
        );
        assert!(
            out.contains(&"LD_PRELOAD=/user.so:/shim.so:/other.so".to_string()),
            "{out:?}"
        );
        let out = rebuild(veto_table(true), &["LD_PRELOAD=/user.so"], Some("/shim.so"));
        assert!(
            out.contains(&"LD_PRELOAD=/user.so:/shim.so".to_string()),
            "{out:?}"
        );

        // Armed: LD_AUDIT does not reach the child; unarmed it does.
        let out = rebuild(veto_table(true), &["LD_AUDIT=/audit.so"], Some("/shim.so"));
        assert!(!out.iter().any(|e| e.starts_with("LD_AUDIT=")), "{out:?}");
        let out = rebuild(veto_table(false), &["LD_AUDIT=/audit.so"], Some("/shim.so"));
        assert!(out.contains(&"LD_AUDIT=/audit.so".to_string()), "{out:?}");

        // Vacuity: with no table at all the caller's environment is the
        // child's, apart from the preload — so the assertions above measure
        // the table, not the builder.
        let out = rebuild(Table::default(), &["VETO=", "TRACE="], Some("/shim.so"));
        assert_eq!(out, ["VETO=", "TRACE=", "LD_PRELOAD=/shim.so"]);
    }
}
