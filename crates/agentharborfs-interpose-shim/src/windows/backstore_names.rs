// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keep the interpose **backstore** out of every name a sandboxed process
//! can ask the kernel for.
//!
//! # Why this module exists
//!
//! In `agentharborfs-interpose` mode the daemon serves a workspace open by
//! handing the process a real kernel handle on the session's *backstore*
//! copy of the file (`<backstore>\sub\probe.c` for `<workspace>\sub\probe.c`;
//! reads clone or copy the lower file up first, so even an unmodified file is
//! a backstore object). The kernel then answers every name query on that
//! handle with the backstore's name. The research log's 2026-09-25 entry
//! measured, from inside a sandbox, with `GetFinalPathNameByHandleW` already
//! rewritten by `handle_hooks`:
//!
//! | API                                                          | answer before this module                                    |
//! | ------------------------------------------------------------ | ------------------------------------------------------------ |
//! | `NtQueryInformationFile(FileNameInformation)` and so `GetFileInformationByHandleEx(FileNameInfo)` | `\AgentHarbor\agentharborfs-backstores\interpose-sessions\…\sub\probe.c` |
//! | `…(FileNormalizedNameInformation)` / `(FileNormalizedNameInfo)` | the same                                                   |
//! | `…(FileAllInformation)`                                      | the same, in its `NameInformation` member                    |
//! | `NtQueryObject(ObjectNameInformation)`                        | `\Device\HarddiskVolume7\AgentHarbor\…\sub\probe.c`          |
//! | `GetMappedFileNameW` (`NtQueryVirtualMemory(MemoryMappedFilenameInformation)`) | the same `\Device\…` name                    |
//!
//! The backstore is an implementation detail: its layout, its location on
//! the host and its siblings (other sessions' backstores under the same
//! `interpose-sessions` directory) are none of the sandboxed program's
//! business, and a program that learns such a name and re-opens it no longer
//! names the workspace object it thinks it does. This module rewrites each of
//! those answers to the **workspace** object's name — the name the process
//! would have seen without the sandbox — and leaves every other answer
//! byte-for-byte alone.
//!
//! It also covers the one place the shim itself put a backstore path in front
//! of a process: `process_hooks` starts a child whose logical current
//! directory exists only in the overlay (net OFF, no § 5.8 device map to
//! resolve the logical spelling) *in* the backstore copy of that directory, so
//! `RtlGetCurrentDirectory_U` — and with it `GetCurrentDirectoryW/A` and every
//! CRT `getcwd` — reported a backstore path. [`host_cwd_answer`] rewrites
//! that too.
//!
//! # The translation, and why it is exact
//!
//! The daemon's physical layout (`agentharborfs_core::vfs`
//! `backstore_path_for_vfs_path` and `fd_open_windows_resolve`) is:
//!
//! * a workspace object `<ws>\rel` lives at `<backstore>\rel`;
//! * an `--overlay` cache object `X:\cache\rel` lives at
//!   `<backstore>\cache\rel` — the drive letter dropped.
//!
//! So a backstore-relative remainder names an overlay object when it lies
//! under an overlay root's drive-relative spelling, and a workspace object
//! otherwise ([`BackstoreNames::host_dos_for_remainder`]). The two can collide
//! only if the workspace itself contains a directory whose relative path equals
//! an overlay root's drive-relative path; the daemon stores both at the same
//! physical location in that case, so the ambiguity is the daemon's, and the
//! overlay reading is chosen because an overlay root is the more specific
//! configuration.
//!
//! Matching is component-aligned and ASCII-case-insensitive on the root
//! prefix only; the remainder is spliced through as raw UTF-16, so a name that
//! is not valid Unicode is translated without being re-encoded.
//!
//! Volume-relative answers (`FileNameInformation`) carry no volume, so a
//! translated name is relative to the *workspace's* volume. When the backstore
//! sits on the same volume (the default placement, see
//! `agentharborfs_core::config::backstore_placement_for_workspace`), that is
//! also the handle's volume; when it does not (the `%TEMP%` fallback), a
//! caller that pairs this name with the handle's own volume serial combines
//! two different objects' facts — which is still no worse than the backstore
//! name, and `GetFinalPathNameByHandleW`, the API programs actually use to get
//! a full path, is answered from the shim's handle map instead.

#![allow(non_snake_case)]

use super::error_map::{STATUS_BUFFER_OVERFLOW, STATUS_SUCCESS};
use super::nt_hooks::NTSTATUS;

/// `STATUS_INFO_LENGTH_MISMATCH`: the buffer cannot hold even the fixed part.
pub(crate) const STATUS_INFO_LENGTH_MISMATCH: NTSTATUS = 0xC000_0004_u32 as i32;
/// `STATUS_BUFFER_TOO_SMALL`.
pub(crate) const STATUS_BUFFER_TOO_SMALL: NTSTATUS = 0xC000_0023_u32 as i32;
/// `STATUS_NAME_TOO_LONG`, returned when a translated name no longer fits a
/// `UNICODE_STRING` (> 32 766 UTF-16 units) — failing closed rather than
/// returning the backstore name instead.
pub(crate) const STATUS_NAME_TOO_LONG: NTSTATUS = 0xC000_0106_u32 as i32;

/// `FILE_INFORMATION_CLASS::FileNameInformation`.
pub(crate) const FILE_NAME_INFORMATION_CLASS: u32 = 9;
/// `FILE_INFORMATION_CLASS::FileAllInformation`.
pub(crate) const FILE_ALL_INFORMATION_CLASS: u32 = 18;
/// `FILE_INFORMATION_CLASS::FileNormalizedNameInformation`.
pub(crate) const FILE_NORMALIZED_NAME_INFORMATION_CLASS: u32 = 48;
/// `OBJECT_INFORMATION_CLASS::ObjectNameInformation`.
pub(crate) const OBJECT_NAME_INFORMATION_CLASS: u32 = 1;
/// `MEMORY_INFORMATION_CLASS::MemoryMappedFilenameInformation`.
pub(crate) const MEMORY_MAPPED_FILENAME_INFORMATION_CLASS: u32 = 2;

/// Byte offset of `FILE_ALL_INFORMATION::NameInformation`: `Basic` (40) +
/// `Standard` (24) + `Internal` (8) + `Ea` (4) + `Access` (4) + `Position`
/// (8) + `Mode` (4) + `Alignment` (4). The same on x86 and x64, because
/// every `LARGE_INTEGER` member is 8-aligned on both.
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_all_information>
pub(crate) const FILE_ALL_INFORMATION_NAME_OFFSET: usize = 96;

/// `FILE_NAME_INFORMATION` is `{ ULONG FileNameLength; WCHAR FileName[1]; }`.
/// <https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_name_information>
const FILE_NAME_LENGTH_FIELD: usize = 4;

/// Longest name a `UNICODE_STRING` can carry, in bytes, leaving room for the
/// terminating NUL that `MaximumLength` accounts for.
const UNICODE_STRING_MAX_NAME_BYTES: usize = u16::MAX as usize - 1;

const BACKSLASH: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
const COLON: u16 = b':' as u16;

/// The name-translation roots of one sandbox session, as UTF-16.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BackstoreNames {
    /// The backstore's drive letter, upper-cased.
    backstore_drive: u16,
    /// The backstore root below its drive (`\AgentHarbor\…\BS-x`), no
    /// trailing separator.
    backstore_rel: Vec<u16>,
    /// The workspace root, DOS form (`D:\ah\ws`), no trailing separator.
    workspace: Vec<u16>,
    /// Overlay-cache roots: (drive letter, drive-relative spelling).
    overlays: Vec<(u16, Vec<u16>)>,
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// `X:\a\b\` / `\\?\X:\a\b` / `X:/a/b` → (`X`, `\a\b`); `None` unless the
/// path is drive-letter absolute. The drive-relative part never ends in a
/// separator, and is empty for the volume root.
fn split_dos(path: &[u16]) -> Option<(u16, Vec<u16>)> {
    let mut p = path;
    for prefix in [r"\\?\", r"\??\"] {
        let pre = utf16(prefix);
        if p.starts_with(&pre) {
            p = &p[pre.len()..];
            break;
        }
    }
    if p.len() < 2 || p[1] != COLON || !(p[0] < 0x80 && (p[0] as u8).is_ascii_alphabetic()) {
        return None;
    }
    let drive = (p[0] as u8).to_ascii_uppercase() as u16;
    let mut rest: Vec<u16> =
        p[2..].iter().map(|&c| if c == SLASH { BACKSLASH } else { c }).collect();
    if !rest.is_empty() && rest[0] != BACKSLASH {
        // `X:foo` is drive-relative, not absolute.
        return None;
    }
    while rest.last() == Some(&BACKSLASH) {
        rest.pop();
    }
    Some((drive, rest))
}

fn fold(c: u16) -> u16 {
    if c < 0x80 {
        (c as u8).to_ascii_lowercase() as u16
    } else {
        c
    }
}

/// `name` with the root prefix `root` removed, when `name` is `root` itself
/// or lies below it (component-aligned, ASCII-case-insensitive). The
/// remainder is empty or starts with `\`.
fn strip_root<'a>(name: &'a [u16], root: &[u16]) -> Option<&'a [u16]> {
    if name.len() < root.len() {
        return None;
    }
    if !name[..root.len()].iter().zip(root).all(|(&a, &b)| fold(a) == fold(b)) {
        return None;
    }
    let rest = &name[root.len()..];
    if rest.is_empty() || rest[0] == BACKSLASH || root.last() == Some(&BACKSLASH) {
        Some(rest)
    } else {
        None
    }
}

/// Could a name whose first `visible.len()` units are `visible` (and which
/// may continue beyond them when `complete` is false) lie under `root`?
/// Used to decide whether a truncated kernel answer needs a second, full
/// query before it can be judged.
fn may_lie_under(visible: &[u16], complete: bool, root: &[u16]) -> bool {
    if visible.len() >= root.len() {
        if strip_root(visible, root).is_some() {
            return true;
        }
        // `visible` is exactly the root's length plus a cut: the kernel may
        // have stopped right before the separator.
        return !complete
            && visible.len() == root.len()
            && visible.iter().zip(root).all(|(&a, &b)| fold(a) == fold(b));
    }
    !complete && visible.iter().zip(root).all(|(&a, &b)| fold(a) == fold(b))
}

impl BackstoreNames {
    /// Build the roots from their DOS spellings. `None` when the backstore
    /// or the workspace is not a drive-letter path (nothing then maps).
    pub(crate) fn new(backstore: &str, workspace: &str, overlays: &[String]) -> Option<Self> {
        let (backstore_drive, backstore_rel) = split_dos(&utf16(backstore))?;
        if backstore_rel.is_empty() {
            // A backstore at a volume root would make every name on that
            // volume "a backstore name"; refuse rather than rewrite them all.
            return None;
        }
        let (ws_drive, ws_rel) = split_dos(&utf16(workspace))?;
        let mut ws = vec![ws_drive, COLON];
        ws.extend(if ws_rel.is_empty() {
            vec![BACKSLASH]
        } else {
            ws_rel
        });
        let overlays = overlays
            .iter()
            .filter_map(|o| split_dos(&utf16(o)))
            .filter(|(_, rel)| !rel.is_empty())
            .collect();
        Some(Self {
            backstore_drive,
            backstore_rel,
            workspace: ws,
            overlays,
        })
    }

    /// The host object a backstore remainder (`""` or `\rel`) stands for,
    /// DOS form.
    fn host_dos_for_remainder(&self, rest: &[u16]) -> Vec<u16> {
        for (drive, rel) in &self.overlays {
            if strip_root(rest, rel).is_some() {
                let mut out = vec![*drive, COLON];
                out.extend_from_slice(rest);
                return out;
            }
        }
        let mut out = self.workspace.clone();
        if out.last() == Some(&BACKSLASH) && rest.first() == Some(&BACKSLASH) {
            out.pop();
        }
        out.extend_from_slice(rest);
        out
    }

    /// `X:\…\backstore\rel` (any of the usual DOS spellings) → the host
    /// object's DOS path; `None` for anything outside the backstore.
    pub(crate) fn host_dos_path(&self, dos: &[u16]) -> Option<Vec<u16>> {
        let (drive, rel) = split_dos(dos)?;
        if drive != self.backstore_drive {
            return None;
        }
        let rest = strip_root(&rel, &self.backstore_rel)?;
        Some(self.host_dos_for_remainder(rest))
    }

    /// A volume-relative name (`\AgentHarbor\…\BS-x\rel`, the
    /// `FILE_NAME_INFORMATION` shape) → the host object's volume-relative
    /// name; `None` for anything outside the backstore.
    pub(crate) fn host_volume_relative(&self, name: &[u16]) -> Option<Vec<u16>> {
        let rest = strip_root(name, &self.backstore_rel)?;
        let host = self.host_dos_for_remainder(rest);
        let rel = host[2..].to_vec();
        Some(if rel.is_empty() { vec![BACKSLASH] } else { rel })
    }

    /// An NT device name (`\Device\HarddiskVolume7\AgentHarbor\…\BS-x\rel`,
    /// the `ObjectNameInformation` / mapped-file shape) → the host object's
    /// device name. `device_of` resolves a drive letter to its device
    /// (`\Device\HarddiskVolume7`); `None` when it cannot, or for anything
    /// outside the backstore.
    pub(crate) fn host_device_path(
        &self,
        name: &[u16],
        device_of: &dyn Fn(u16) -> Option<Vec<u16>>,
    ) -> Option<Vec<u16>> {
        let backstore_device = device_of(self.backstore_drive)?;
        let after_device = strip_root(name, trim_trailing_separators(&backstore_device))?;
        let rest = strip_root(after_device, &self.backstore_rel)?;
        let host = self.host_dos_for_remainder(rest);
        let mut out = trim_trailing_separators(&device_of(host[0])?).to_vec();
        let rel = &host[2..];
        if rel.is_empty() {
            out.push(BACKSLASH);
        } else {
            out.extend_from_slice(rel);
        }
        Some(out)
    }

    /// May a (possibly truncated) volume-relative answer name the backstore?
    pub(crate) fn may_be_volume_relative_backstore_name(
        &self,
        visible: &[u16],
        complete: bool,
    ) -> bool {
        may_lie_under(visible, complete, &self.backstore_rel)
    }
}

fn trim_trailing_separators(s: &[u16]) -> &[u16] {
    let mut end = s.len();
    while end > 1 && s[end - 1] == BACKSLASH {
        end -= 1;
    }
    &s[..end]
}

/// Rewrite a `FILE_NAME_INFORMATION`-bearing reply in `out` (the caller's
/// whole buffer): `fixed` (the members before the name — empty for
/// `FileNameInformation`, 96 bytes for `FileAllInformation`) followed by
/// `name`, with the kernel's own overflow semantics: `FileNameLength` always
/// states the **full** length, as many characters as fit are copied, and the
/// status is `STATUS_BUFFER_OVERFLOW` when they did not all fit.
///
/// Returns `(status, IoStatusBlock.Information)`, or `None` when `out` cannot
/// hold even the fixed part and the length field (the kernel would have said
/// `STATUS_INFO_LENGTH_MISMATCH`, and nothing was written, so the caller's
/// original answer stands).
pub(crate) fn write_file_name_information(
    out: &mut [u8],
    fixed: &[u8],
    name: &[u16],
) -> Option<(NTSTATUS, usize)> {
    let header = fixed.len() + FILE_NAME_LENGTH_FIELD;
    if out.len() < header {
        return None;
    }
    out[..fixed.len()].copy_from_slice(fixed);
    let name_bytes = name.len() * 2;
    out[fixed.len()..header].copy_from_slice(&(name_bytes as u32).to_le_bytes());
    let fit = ((out.len() - header) / 2).min(name.len());
    for (i, unit) in name[..fit].iter().enumerate() {
        out[header + 2 * i..header + 2 * i + 2].copy_from_slice(&unit.to_le_bytes());
    }
    let status = if fit == name.len() {
        STATUS_SUCCESS
    } else {
        STATUS_BUFFER_OVERFLOW
    };
    Some((status, header + 2 * fit))
}

/// The byte size a `UNICODE_STRING` header plus `name` plus a NUL needs —
/// the `ReturnLength` of `ObjectNameInformation` /
/// `MemoryMappedFilenameInformation`.
pub(crate) fn unicode_string_reply_size(name: &[u16]) -> usize {
    core::mem::size_of::<super::nt_hooks::UNICODE_STRING>() + name.len() * 2 + 2
}

/// Write `name` as an `OBJECT_NAME_INFORMATION` / `MEMORY_MAPPED_FILE_NAME_INFORMATION`
/// reply — a `UNICODE_STRING` whose `Buffer` points just past itself, then
/// the characters and a NUL — into the caller's buffer at `base` (`len`
/// bytes). Returns `(status, bytes needed)`: `STATUS_SUCCESS` when it fit,
/// `STATUS_BUFFER_OVERFLOW` (nothing written) when it did not, and
/// `STATUS_NAME_TOO_LONG` when no `UNICODE_STRING` can carry it.
///
/// # Safety
/// `base` must be valid for writes of `len` bytes and suitably aligned for
/// a `UNICODE_STRING` (the kernel requires the same of the caller).
pub(crate) unsafe fn write_unicode_string_reply(
    base: *mut u8,
    len: usize,
    name: &[u16],
) -> (NTSTATUS, usize) {
    let needed = unicode_string_reply_size(name);
    if name.len() * 2 > UNICODE_STRING_MAX_NAME_BYTES - 1 {
        return (STATUS_NAME_TOO_LONG, needed);
    }
    if base.is_null() || len < needed {
        return (STATUS_BUFFER_OVERFLOW, needed);
    }
    let header = core::mem::size_of::<super::nt_hooks::UNICODE_STRING>();
    // SAFETY: `base` is writable for `len >= needed` bytes (caller contract).
    unsafe {
        let chars = base.add(header) as *mut u16;
        core::ptr::copy_nonoverlapping(name.as_ptr(), chars, name.len());
        *chars.add(name.len()) = 0;
        let us = base as *mut super::nt_hooks::UNICODE_STRING;
        (*us).Length = (name.len() * 2) as u16;
        (*us).MaximumLength = (name.len() * 2 + 2) as u16;
        (*us).Buffer = chars;
    }
    (STATUS_SUCCESS, needed)
}

/// Read the `UNICODE_STRING` at the start of an `OBJECT_NAME_INFORMATION`
/// reply the kernel wrote into `base`.
///
/// # Safety
/// `base` must hold a successful kernel reply (a valid `UNICODE_STRING`
/// whose `Buffer` is readable for `Length` bytes).
pub(crate) unsafe fn read_unicode_string_reply(base: *const u8) -> Vec<u16> {
    // SAFETY: caller contract.
    unsafe {
        let us = &*(base as *const super::nt_hooks::UNICODE_STRING);
        if us.Buffer.is_null() || us.Length == 0 {
            return Vec::new();
        }
        std::slice::from_raw_parts(us.Buffer, us.Length as usize / 2).to_vec()
    }
}

/// `RtlGetCurrentDirectory_U`'s answer for `cwd` (the process's real
/// current directory, as the kernel reported it) when it lies in the
/// backstore: the host directory it stands for. `None` leaves the real
/// answer alone.
pub(crate) fn host_cwd_answer(names: &BackstoreNames, cwd: &[u16]) -> Option<Vec<u16>> {
    names.host_dos_path(cwd)
}

/// Copy `value` into an `RtlGetCurrentDirectory_U` caller buffer with that
/// function's contract: when `buffer_bytes` is larger than the string, copy
/// it plus a NUL and return its length in bytes (NUL excluded); otherwise
/// write nothing and return the size needed **including** the NUL.
/// (`GetCurrentDirectoryW` divides both by two.)
///
/// # Safety
/// `buffer` must be writable for `buffer_bytes` bytes, or null with
/// `buffer_bytes == 0`.
pub(crate) unsafe fn write_current_directory_answer(
    buffer: *mut u16,
    buffer_bytes: u32,
    value: &[u16],
) -> u32 {
    let len_bytes = (value.len() * 2) as u32;
    if buffer.is_null() || buffer_bytes <= len_bytes {
        return len_bytes + 2;
    }
    // SAFETY: `buffer` is writable for `buffer_bytes > len_bytes` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(value.as_ptr(), buffer, value.len());
        *buffer.add(value.len()) = 0;
    }
    len_bytes
}

// ─── Session roots ──────────────────────────────────────────────────────────

/// The session's roots, read once from the launcher's environment
/// (`AGENTHARBORFS_INTERPOSE_BACKSTORE`, `…_WORKDIR`, `…_OVERLAY`) in the long
/// spelling the classifier resolved them to (a `%TEMP%`-fallback backstore
/// can be published in 8.3 form, but the kernel answers in long form).
/// `None` outside a sandbox, or when no backstore was published.
pub(crate) fn session() -> Option<&'static BackstoreNames> {
    static SESSION: std::sync::OnceLock<Option<BackstoreNames>> = std::sync::OnceLock::new();
    SESSION
        .get_or_init(|| {
            let backstore = super::root_long_spelling(super::short_names::RootKind::Backstore)
                .or_else(|| std::env::var(super::ENV_INTERPOSE_BACKSTORE).ok())?;
            let workspace = super::root_long_spelling(super::short_names::RootKind::Workspace)
                .or_else(|| std::env::var("AGENTHARBORFS_INTERPOSE_WORKDIR").ok())?;
            let overlays = super::root_long_spellings(super::short_names::RootKind::Overlay);
            BackstoreNames::new(&backstore, &workspace, &overlays)
        })
        .as_ref()
}

/// The NT device (`\Device\HarddiskVolume7`) of a drive letter, as the
/// shim's `GetFinalPathNameByHandleW` rewrite resolves it — from the
/// launcher's published identity for a redirected drive, which the kernel
/// cannot answer from inside the § 5.8 device map.
pub(crate) fn device_of_drive(drive: u16) -> Option<Vec<u16>> {
    let letter = char::from_u32(drive as u32)?;
    super::handle_hooks::lookup_volume_info(letter).map(|info| utf16(&info.nt_form))
}

// ─── Reply rewriting (called from the hooks) ────────────────────────────────

fn lossy(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

fn read_u16s(bytes: &[u8]) -> Vec<u16> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs.iter().map(|&[lo, hi]| u16::from_le_bytes([lo, hi])).collect()
}

/// For the `FILE_INFORMATION_CLASS`es whose reply carries a
/// `FILE_NAME_INFORMATION`, the byte length of the members before it.
pub(crate) fn file_name_reply_prefix_len(class: u32) -> Option<usize> {
    match class {
        FILE_NAME_INFORMATION_CLASS | FILE_NORMALIZED_NAME_INFORMATION_CLASS => Some(0),
        FILE_ALL_INFORMATION_CLASS => Some(FILE_ALL_INFORMATION_NAME_OFFSET),
        _ => None,
    }
}

/// Post-process an `NtQueryInformationFile` reply of a name-bearing class
/// (see [`file_name_reply_prefix_len`]): when the name the kernel reported
/// lies in the session backstore, replace it with the workspace object's
/// name and return the status the caller must see; otherwise return
/// `status` untouched.
///
/// `query(buffer, length, iosb)` re-issues the same query into a private
/// buffer; it is used only when the caller's buffer truncated a name that
/// may be a backstore name, so the full name can be judged.
///
/// # Safety
/// `info`/`length`/`iosb` are the caller's `NtQueryInformationFile`
/// arguments after the real call returned `status`.
pub(crate) unsafe fn rewrite_file_name_reply(
    status: NTSTATUS,
    prefix_len: usize,
    iosb: *mut super::nt_hooks::IO_STATUS_BLOCK,
    info: *mut core::ffi::c_void,
    length: u32,
    query: &mut dyn FnMut(
        *mut core::ffi::c_void,
        u32,
        *mut super::nt_hooks::IO_STATUS_BLOCK,
    ) -> NTSTATUS,
) -> NTSTATUS {
    if status != STATUS_SUCCESS && status != STATUS_BUFFER_OVERFLOW {
        return status;
    }
    let Some(names) = session() else {
        return status;
    };
    let length = length as usize;
    let header = prefix_len + FILE_NAME_LENGTH_FIELD;
    if info.is_null() || length < header {
        return status;
    }
    // SAFETY: the kernel just wrote a reply of `length` bytes here.
    let out = unsafe { std::slice::from_raw_parts_mut(info as *mut u8, length) };
    let full_bytes = u32::from_le_bytes([
        out[prefix_len],
        out[prefix_len + 1],
        out[prefix_len + 2],
        out[prefix_len + 3],
    ]) as usize;
    let visible_units = full_bytes.min(length - header) / 2;
    let visible = read_u16s(&out[header..header + 2 * visible_units]);
    let complete = visible_units * 2 == full_bytes;
    if !names.may_be_volume_relative_backstore_name(&visible, complete) {
        return status;
    }
    let (prefix, full) = if complete {
        (out[..prefix_len].to_vec(), visible)
    } else {
        // The caller's buffer cut the name short; ask again with room for
        // the longest possible NT name (32 767 UTF-16 units).
        let cap = header + 2 * 32_768;
        let mut private = vec![0u64; cap.div_ceil(8)];
        let mut private_iosb = super::nt_hooks::IO_STATUS_BLOCK {
            StatusOrPointer: 0,
            Information: 0,
        };
        let st = query(
            private.as_mut_ptr() as *mut core::ffi::c_void,
            cap as u32,
            &mut private_iosb,
        );
        if st != STATUS_SUCCESS {
            return status;
        }
        // SAFETY: `private` holds `cap` initialised bytes.
        let bytes = unsafe { std::slice::from_raw_parts(private.as_ptr() as *const u8, cap) };
        let len = u32::from_le_bytes([
            bytes[prefix_len],
            bytes[prefix_len + 1],
            bytes[prefix_len + 2],
            bytes[prefix_len + 3],
        ]) as usize;
        let len = len.min(cap - header);
        (
            bytes[..prefix_len].to_vec(),
            read_u16s(&bytes[header..header + len]),
        )
    };
    let Some(host) = names.host_volume_relative(&full) else {
        return status;
    };
    let Some((new_status, information)) = write_file_name_information(out, &prefix, &host) else {
        return status;
    };
    // Scrub whatever is left of the kernel's (backstore) name past the new
    // one: it is outside `FileNameLength`, but it is still in the caller's
    // memory.
    out[information..].fill(0);
    if !iosb.is_null() {
        // SAFETY: caller-provided IO_STATUS_BLOCK.
        unsafe {
            (*iosb).StatusOrPointer = new_status as usize;
            (*iosb).Information = information;
        }
    }
    super::log::log_hook_str(
        "NtQueryInformationFile",
        Some(&lossy(&full)),
        Some(&lossy(&host)),
        "BackstoreNameRewrite",
        super::log::Outcome::Ok,
    );
    new_status
}

/// Post-process a `UNICODE_STRING`-shaped name reply (`NtQueryObject`
/// `ObjectNameInformation`, `NtQueryVirtualMemory`
/// `MemoryMappedFilenameInformation`). Returns `Some((status, needed))` when
/// the object is a backstore object — the caller must then report
/// `needed` as the return length and `status` as the result — or `None` to
/// leave the kernel's reply alone.
///
/// `query(buffer, length)` re-issues the query into a private buffer, used
/// when the caller's buffer was too small for the kernel's answer (which may
/// be a backstore name the translated one would fit in place of).
///
/// # Safety
/// `out`/`out_len` are the caller's reply buffer after the real call
/// returned `status`.
pub(crate) unsafe fn rewrite_unicode_name_reply(
    api: &'static str,
    status: NTSTATUS,
    out: *mut u8,
    out_len: usize,
    query: &mut dyn FnMut(*mut u8, usize) -> NTSTATUS,
) -> Option<(NTSTATUS, usize)> {
    let names = session()?;
    let full = if status == STATUS_SUCCESS {
        if out.is_null() {
            return None;
        }
        // SAFETY: a successful reply is a UNICODE_STRING into `out`.
        unsafe { read_unicode_string_reply(out) }
    } else if matches!(
        status,
        STATUS_BUFFER_OVERFLOW | STATUS_INFO_LENGTH_MISMATCH | STATUS_BUFFER_TOO_SMALL
    ) {
        let cap = core::mem::size_of::<super::nt_hooks::UNICODE_STRING>() + 2 * 32_768 + 2;
        let mut private = vec![0u64; cap.div_ceil(8)];
        let base = private.as_mut_ptr() as *mut u8;
        if query(base, cap) != STATUS_SUCCESS {
            return None;
        }
        // SAFETY: a successful reply is a UNICODE_STRING into `private`.
        unsafe { read_unicode_string_reply(base) }
    } else {
        return None;
    };
    let host = names.host_device_path(&full, &device_of_drive)?;
    // SAFETY: caller's buffer, `out_len` bytes (kernel-validated).
    let (new_status, needed) = unsafe { write_unicode_string_reply(out, out_len, &host) };
    if new_status != STATUS_SUCCESS && status == STATUS_SUCCESS && !out.is_null() {
        // The kernel's successful reply — the backstore name — is still in
        // the caller's buffer. A caller that ignores the status must not
        // find it there.
        // SAFETY: as above.
        unsafe { std::ptr::write_bytes(out, 0, out_len) };
    }
    super::log::log_hook_str(
        api,
        Some(&lossy(&full)),
        Some(&lossy(&host)),
        "BackstoreNameRewrite",
        super::log::Outcome::Ok,
    );
    Some((new_status, needed))
}

// ─── Hooks ──────────────────────────────────────────────────────────────────
//
// `NtQueryInformationFile` is hooked in `nt_hooks` (it also logs daemon
// handles there) and calls `rewrite_file_name_reply`. The three below exist
// only for this module. `nt_hooks` keeps a private `NtQueryObject`
// declaration for its handle-relative anchoring; that call runs inside a hook
// (depth > 0), so it reaches the real function and sees the backstore name,
// which `workspace_absolute` already maps back.

use windows_sys::Win32::Foundation::HANDLE;

stackable_hooks::hook! {
    unsafe fn NtQueryObject(
        Handle: HANDLE,
        ObjectInformationClass: u32,
        ObjectInformation: *mut core::ffi::c_void,
        ObjectInformationLength: u32,
        ReturnLength: *mut u32
    ) -> NTSTATUS => agentharborfs_NtQueryObject {
        let status = stackable_hooks::call_next!(
            Handle, ObjectInformationClass, ObjectInformation, ObjectInformationLength, ReturnLength
        );
        if ObjectInformationClass != OBJECT_NAME_INFORMATION_CLASS {
            return status;
        }
        let rewritten = unsafe {
            rewrite_unicode_name_reply(
                "NtQueryObject",
                status,
                ObjectInformation as *mut u8,
                ObjectInformationLength as usize,
                &mut |buf, len| {
                    let mut ignored = 0u32;
                    stackable_hooks::call_next!(
                        Handle,
                        ObjectInformationClass,
                        buf as *mut core::ffi::c_void,
                        len as u32,
                        &mut ignored as *mut u32
                    )
                },
            )
        };
        match rewritten {
            Some((new_status, needed)) => {
                if !ReturnLength.is_null() {
                    unsafe { *ReturnLength = needed as u32 };
                }
                new_status
            }
            None => status,
        }
    }
}

stackable_hooks::hook! {
    unsafe fn NtQueryVirtualMemory(
        ProcessHandle: HANDLE,
        BaseAddress: *const core::ffi::c_void,
        MemoryInformationClass: u32,
        MemoryInformation: *mut core::ffi::c_void,
        MemoryInformationLength: usize,
        ReturnLength: *mut usize
    ) -> NTSTATUS => agentharborfs_NtQueryVirtualMemory {
        let status = stackable_hooks::call_next!(
            ProcessHandle, BaseAddress, MemoryInformationClass, MemoryInformation,
            MemoryInformationLength, ReturnLength
        );
        if MemoryInformationClass != MEMORY_MAPPED_FILENAME_INFORMATION_CLASS {
            return status;
        }
        let rewritten = unsafe {
            rewrite_unicode_name_reply(
                "NtQueryVirtualMemory",
                status,
                MemoryInformation as *mut u8,
                MemoryInformationLength,
                &mut |buf, len| {
                    let mut ignored = 0usize;
                    stackable_hooks::call_next!(
                        ProcessHandle,
                        BaseAddress,
                        MemoryInformationClass,
                        buf as *mut core::ffi::c_void,
                        len,
                        &mut ignored as *mut usize
                    )
                },
            )
        };
        match rewritten {
            Some((new_status, needed)) => {
                if !ReturnLength.is_null() {
                    unsafe { *ReturnLength = needed };
                }
                new_status
            }
            None => status,
        }
    }
}

stackable_hooks::hook! {
    unsafe fn RtlGetCurrentDirectory_U(BufferLength: u32, Buffer: *mut u16) -> u32 => agentharborfs_RtlGetCurrentDirectory_U {
        if session().is_none() {
            return stackable_hooks::call_next!(BufferLength, Buffer);
        }
        let mut private = vec![0u16; 1024];
        let mut n = stackable_hooks::call_next!((private.len() * 2) as u32, private.as_mut_ptr()) as usize;
        if n >= private.len() * 2 {
            private = vec![0u16; n / 2 + 1];
            n = stackable_hooks::call_next!((private.len() * 2) as u32, private.as_mut_ptr()) as usize;
        }
        if n == 0 || n >= private.len() * 2 {
            return stackable_hooks::call_next!(BufferLength, Buffer);
        }
        let cwd = &private[..n / 2];
        match session().and_then(|names| host_cwd_answer(names, cwd)) {
            Some(host) => {
                super::log::log_hook_str(
                    "RtlGetCurrentDirectory_U",
                    Some(&lossy(cwd)),
                    Some(&lossy(&host)),
                    "BackstoreNameRewrite",
                    super::log::Outcome::Ok,
                );
                unsafe { write_current_directory_answer(Buffer, BufferLength, &host) }
            }
            None => stackable_hooks::call_next!(BufferLength, Buffer),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[u16]) -> String {
        String::from_utf16_lossy(v)
    }

    const BS: &str = r"D:\AgentHarbor\agentharborfs-backstores\interpose-sessions\agentharborfs-interpose-backstore-AbC123";
    const WS: &str = r"D:\ah\dev\ws";

    fn names() -> BackstoreNames {
        BackstoreNames::new(BS, WS, &[r"C:\Users\u\.cargo".to_string()]).expect("roots")
    }

    fn device_of(drive: u16) -> Option<Vec<u16>> {
        match drive as u8 {
            b'D' => Some(utf16(r"\Device\HarddiskVolume7")),
            b'C' => Some(utf16(r"\Device\HarddiskVolume3\")),
            _ => None,
        }
    }

    #[test]
    fn volume_relative_backstore_names_become_workspace_names() {
        let n = names();
        let bs_rel = &BS[2..];
        for (kernel, expected) in [
            (format!(r"{bs_rel}\sub\probe.c"), r"\ah\dev\ws\sub\probe.c"),
            (format!(r"{bs_rel}\sub"), r"\ah\dev\ws\sub"),
            (bs_rel.to_string(), r"\ah\dev\ws"),
            // Case differs from the published root: the kernel answers in
            // on-disk case, the launcher may spell it otherwise.
            (
                format!(r"{}\X.TXT", bs_rel.to_uppercase()),
                r"\ah\dev\ws\X.TXT",
            ),
        ] {
            let got = n.host_volume_relative(&utf16(&kernel)).map(|v| s(&v));
            assert_eq!(got.as_deref(), Some(expected), "{kernel}");
        }
    }

    #[test]
    fn names_outside_the_backstore_are_left_alone() {
        let n = names();
        let bs_rel = &BS[2..];
        for kernel in [
            r"\ah\dev\ws\sub\probe.c".to_string(),
            // A sibling session's backstore: same parent, different leaf.
            r"\AgentHarbor\agentharborfs-backstores\interpose-sessions\agentharborfs-interpose-backstore-ZZZ\f".to_string(),
            // A prefix of the root's leaf name is not the root.
            format!("{bs_rel}xyz\\f"),
            r"\AgentHarbor".to_string(),
            String::new(),
        ] {
            assert_eq!(n.host_volume_relative(&utf16(&kernel)), None, "{kernel}");
        }
    }

    #[test]
    fn overlay_cache_objects_map_back_to_their_own_drive() {
        let n = names();
        let bs_rel = &BS[2..];
        let got = n.host_volume_relative(&utf16(&format!(r"{bs_rel}\Users\u\.cargo\registry\x")));
        assert_eq!(
            got.map(|v| s(&v)).as_deref(),
            Some(r"\Users\u\.cargo\registry\x")
        );
        let dev = n.host_device_path(
            &utf16(&format!(
                r"\Device\HarddiskVolume7{bs_rel}\Users\u\.cargo\registry\x"
            )),
            &device_of,
        );
        assert_eq!(
            dev.map(|v| s(&v)).as_deref(),
            Some(r"\Device\HarddiskVolume3\Users\u\.cargo\registry\x")
        );
        // `Users\u\.cargox` is not under the overlay root.
        let got = n.host_volume_relative(&utf16(&format!(r"{bs_rel}\Users\u\.cargox\f")));
        assert_eq!(
            got.map(|v| s(&v)).as_deref(),
            Some(r"\ah\dev\ws\Users\u\.cargox\f")
        );
    }

    #[test]
    fn device_names_are_translated_only_on_the_backstore_volume() {
        let n = names();
        let bs_rel = &BS[2..];
        let got = n.host_device_path(
            &utf16(&format!(r"\Device\HarddiskVolume7{bs_rel}\a\b.o")),
            &device_of,
        );
        assert_eq!(
            got.map(|v| s(&v)).as_deref(),
            Some(r"\Device\HarddiskVolume7\ah\dev\ws\a\b.o")
        );
        // Same path, different volume: not the backstore.
        assert_eq!(
            n.host_device_path(
                &utf16(&format!(r"\Device\HarddiskVolume3{bs_rel}\a")),
                &device_of
            ),
            None
        );
        // `HarddiskVolume70` is not `HarddiskVolume7`.
        assert_eq!(
            n.host_device_path(
                &utf16(&format!(r"\Device\HarddiskVolume70{bs_rel}\a")),
                &device_of
            ),
            None
        );
        // No device for the drive: nothing can be said, nothing is rewritten.
        let unknown = |_d: u16| -> Option<Vec<u16>> { None };
        assert_eq!(
            n.host_device_path(
                &utf16(&format!(r"\Device\HarddiskVolume7{bs_rel}\a")),
                &unknown
            ),
            None
        );
    }

    #[test]
    fn dos_spellings_of_the_backstore_become_workspace_paths() {
        let n = names();
        for (cwd, expected) in [
            (format!(r"{BS}\newdir\inner"), r"D:\ah\dev\ws\newdir\inner"),
            (format!(r"\\?\{BS}\newdir"), r"D:\ah\dev\ws\newdir"),
            (format!(r"{BS}\"), r"D:\ah\dev\ws"),
            (
                BS.replace('\\', "/").to_lowercase() + "/x",
                r"D:\ah\dev\ws\x",
            ),
        ] {
            assert_eq!(
                n.host_dos_path(&utf16(&cwd)).map(|v| s(&v)).as_deref(),
                Some(expected),
                "{cwd}"
            );
        }
        for cwd in [
            format!(r"C:{}\x", &BS[2..]),
            r"D:\ah\dev\ws\x".to_string(),
            "relative".to_string(),
        ] {
            assert_eq!(n.host_dos_path(&utf16(&cwd)), None, "{cwd}");
        }
    }

    #[test]
    fn a_workspace_at_a_volume_root_joins_without_doubling_the_separator() {
        let n = BackstoreNames::new(BS, r"E:\", &[]).expect("roots");
        assert_eq!(
            n.host_dos_path(&utf16(&format!(r"{BS}\a"))).map(|v| s(&v)).as_deref(),
            Some(r"E:\a")
        );
        assert_eq!(
            n.host_dos_path(&utf16(BS)).map(|v| s(&v)).as_deref(),
            Some(r"E:\")
        );
    }

    #[test]
    fn a_backstore_at_a_volume_root_or_without_a_drive_is_refused() {
        assert_eq!(BackstoreNames::new(r"D:\", WS, &[]), None);
        assert_eq!(BackstoreNames::new(r"\\server\share\bs", WS, &[]), None);
        assert_eq!(BackstoreNames::new(BS, "relative", &[]), None);
    }

    #[test]
    fn a_truncated_answer_is_judged_conservatively() {
        let n = names();
        let root = utf16(&BS[2..]);
        // A truncated prefix of the root may continue into it.
        assert!(n.may_be_volume_relative_backstore_name(&root[..10], false));
        // ... but a complete short answer is not the root.
        assert!(!n.may_be_volume_relative_backstore_name(&root[..10], true));
        // Exactly the root, cut before the separator.
        assert!(n.may_be_volume_relative_backstore_name(&root, false));
        // A diverging prefix never is.
        assert!(!n.may_be_volume_relative_backstore_name(&utf16(r"\ah\dev"), false));
    }

    #[test]
    fn non_unicode_remainders_are_spliced_through_unchanged() {
        let n = names();
        let mut kernel = utf16(&BS[2..]);
        kernel.extend(utf16(r"\bad"));
        kernel.push(0xD800); // a lone surrogate: a legal NTFS name unit
        let got = n.host_volume_relative(&kernel).expect("translated");
        let mut expected = utf16(r"\ah\dev\ws\bad");
        expected.push(0xD800);
        assert_eq!(got, expected);
    }

    #[test]
    fn file_name_information_reply_keeps_the_kernel_overflow_contract() {
        let name = utf16(r"\ah\dev\ws\f.c"); // 14 units, 28 bytes
        // Plenty of room.
        let mut out = vec![0xAAu8; 64];
        let (st, info) = write_file_name_information(&mut out, &[], &name).expect("fits header");
        assert_eq!((st, info), (STATUS_SUCCESS, 4 + 28));
        assert_eq!(u32::from_le_bytes(out[..4].try_into().unwrap()), 28);
        let got: Vec<u16> =
            out[4..32].chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        assert_eq!(got, name);
        // Room for 5 characters: the full length is still reported.
        let mut out = vec![0u8; 4 + 10];
        let (st, info) = write_file_name_information(&mut out, &[], &name).expect("fits header");
        assert_eq!((st, info), (STATUS_BUFFER_OVERFLOW, 14));
        assert_eq!(u32::from_le_bytes(out[..4].try_into().unwrap()), 28);
        // An odd spare byte is not half a character.
        let mut out = vec![0u8; 4 + 3];
        assert_eq!(
            write_file_name_information(&mut out, &[], &name),
            Some((STATUS_BUFFER_OVERFLOW, 6))
        );
        // Not even the length field.
        let mut out = vec![0u8; 3];
        assert_eq!(write_file_name_information(&mut out, &[], &name), None);
    }

    #[test]
    fn file_all_information_reply_preserves_the_fixed_members() {
        let fixed: Vec<u8> = (0..FILE_ALL_INFORMATION_NAME_OFFSET as u8).collect();
        let name = utf16(r"\ws\a");
        let mut out = vec![0u8; FILE_ALL_INFORMATION_NAME_OFFSET + 4 + 64];
        let (st, info) = write_file_name_information(&mut out, &fixed, &name).expect("fits");
        assert_eq!(st, STATUS_SUCCESS);
        assert_eq!(info, FILE_ALL_INFORMATION_NAME_OFFSET + 4 + 10);
        assert_eq!(&out[..FILE_ALL_INFORMATION_NAME_OFFSET], &fixed[..]);
    }

    #[test]
    fn unicode_string_reply_points_into_the_callers_buffer() {
        let name = utf16(r"\Device\HarddiskVolume7\ah\dev\ws\f");
        let needed = unicode_string_reply_size(&name);
        // u64 backing store: the kernel's own alignment requirement.
        let mut buf = vec![0u64; needed.div_ceil(8) + 1];
        let base = buf.as_mut_ptr() as *mut u8;
        let (st, n) = unsafe { write_unicode_string_reply(base, buf.len() * 8, &name) };
        assert_eq!((st, n), (STATUS_SUCCESS, needed));
        let back = unsafe { read_unicode_string_reply(base) };
        assert_eq!(back, name);
        let us = unsafe { &*(base as *const super::super::nt_hooks::UNICODE_STRING) };
        assert_eq!(us.MaximumLength as usize, name.len() * 2 + 2);
        assert_eq!(
            us.Buffer as usize,
            base as usize + core::mem::size_of::<super::super::nt_hooks::UNICODE_STRING>()
        );
        // Too small: nothing written, the size needed reported.
        let mut small = vec![0u64; 2];
        let (st, n) =
            unsafe { write_unicode_string_reply(small.as_mut_ptr() as *mut u8, 16, &name) };
        assert_eq!((st, n), (STATUS_BUFFER_OVERFLOW, needed));
        assert!(small.iter().all(|&w| w == 0));
    }

    #[test]
    fn current_directory_answer_keeps_the_rtl_contract() {
        let value = utf16(r"D:\ah\dev\ws\sub"); // 16 units
        let mut buf = vec![0xFFFFu16; 32];
        let n = unsafe { write_current_directory_answer(buf.as_mut_ptr(), 64, &value) };
        assert_eq!(n, 32);
        assert_eq!(&buf[..16], &value[..]);
        assert_eq!(buf[16], 0);
        // Exactly the string's size, no room for the NUL: size needed incl. NUL.
        let mut buf = vec![0xFFFFu16; 16];
        let n = unsafe { write_current_directory_answer(buf.as_mut_ptr(), 32, &value) };
        assert_eq!(n, 34);
        assert!(
            buf.iter().all(|&c| c == 0xFFFF),
            "nothing is written when it does not fit"
        );
        assert_eq!(
            unsafe { write_current_directory_answer(std::ptr::null_mut(), 0, &value) },
            34
        );
    }
}
