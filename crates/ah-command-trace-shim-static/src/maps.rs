// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/proc/self/maps` walker using only raw syscalls.
//!
//! The injected runtime cannot use `dl_iterate_phdr` (that lives in the
//! target's libc/ld.so, which may be absent). To locate its own mapping, the
//! target's `.text`, the vDSO, etc., it reads `/proc/self/maps` directly via
//! raw `openat`/`read`/`close` and parses the lines itself. M1 provides the
//! read+parse foundation; consumers (SBI-M2+) will match ranges/permissions.

use crate::raw_syscall::{sys_close, sys_openat, sys_read, AT_FDCWD, O_RDONLY};

/// One parsed `/proc/self/maps` entry.
///
/// The ctor only reads `executable` for its M1 proof; the remaining fields are
/// the substrate API surface that SBI-M2+ range-matching will consume, so they
/// are retained deliberately.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct MapEntry {
    pub start: usize,
    pub end: usize,
    pub readable: bool,
    pub writable: bool,
    pub executable: bool,
    pub private: bool,
}

/// Parse a single hex number, advancing `i` past it. Returns the value.
fn parse_hex(buf: &[u8], i: &mut usize) -> usize {
    let mut v: usize = 0;
    while *i < buf.len() {
        let c = buf[*i];
        let d = match c {
            b'0'..=b'9' => (c - b'0') as usize,
            b'a'..=b'f' => (c - b'a' + 10) as usize,
            b'A'..=b'F' => (c - b'A' + 10) as usize,
            _ => break,
        };
        v = (v << 4) | d;
        *i += 1;
    }
    v
}

/// Read `/proc/self/maps` into `buf` (raw syscalls) and invoke `f` for each
/// parsed entry. Stops when `f` returns `false` or the file is exhausted.
///
/// `buf` is caller-provided scratch (typically bump-allocated). Lines that
/// span the buffer boundary in a single `read` are conservatively skipped;
/// callers wanting exhaustive coverage should pass a buffer large enough for a
/// full maps snapshot (parse-per-read here keeps M1 allocation-light). Returns
/// the number of entries visited, or `-1` on open failure.
pub fn walk_self_maps<F: FnMut(&MapEntry) -> bool>(buf: &mut [u8], mut f: F) -> isize {
    // "/proc/self/maps\0"
    const PATH: &[u8] = b"/proc/self/maps\0";
    let fd = unsafe { sys_openat(AT_FDCWD, PATH.as_ptr(), O_RDONLY, 0) };
    if fd < 0 {
        return -1;
    }
    let fd = fd as i32;

    let mut visited: isize = 0;
    let mut carry_len: usize = 0; // bytes carried over from a partial trailing line

    loop {
        // Read into buf after any carried-over partial line.
        let space = buf.len() - carry_len;
        if space == 0 {
            // Line longer than the whole buffer; give up on it to stay bounded.
            carry_len = 0;
            continue;
        }
        let n = unsafe {
            sys_read(
                fd,
                buf.as_mut_ptr().add(carry_len),
                space,
            )
        };
        if n <= 0 {
            break;
        }
        let filled = carry_len + n as usize;

        // Parse complete lines (terminated by '\n') within buf[..filled].
        let mut line_start = 0usize;
        let mut i = 0usize;
        while i < filled {
            if buf[i] == b'\n' {
                if let Some(entry) = parse_line(&buf[line_start..i]) {
                    visited += 1;
                    if !f(&entry) {
                        let _ = unsafe { sys_close(fd) };
                        return visited;
                    }
                }
                line_start = i + 1;
            }
            i += 1;
        }

        // Carry the trailing partial line to the front of the buffer.
        carry_len = filled - line_start;
        if carry_len > 0 && line_start > 0 {
            // memmove within buf.
            for k in 0..carry_len {
                buf[k] = buf[line_start + k];
            }
        } else if line_start == 0 {
            // No newline in the whole buffer: bounded skip.
            carry_len = 0;
        }
    }

    let _ = unsafe { sys_close(fd) };
    visited
}

/// Parse one maps line of the form:
/// `START-END PERMS OFFSET DEV INODE PATH`
/// We only need START, END and PERMS for M1.
fn parse_line(line: &[u8]) -> Option<MapEntry> {
    let mut i = 0usize;
    let start = parse_hex(line, &mut i);
    if i >= line.len() || line[i] != b'-' {
        return None;
    }
    i += 1; // skip '-'
    let end = parse_hex(line, &mut i);
    // Expect a space then 4 permission chars.
    if i >= line.len() || line[i] != b' ' {
        return None;
    }
    i += 1;
    if i + 4 > line.len() {
        return None;
    }
    let p = &line[i..i + 4];
    Some(MapEntry {
        start,
        end,
        readable: p[0] == b'r',
        writable: p[1] == b'w',
        executable: p[2] == b'x',
        private: p[3] == b'p',
    })
}
