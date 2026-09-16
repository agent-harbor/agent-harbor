// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`).  Its stdout writes are the wire signal the
// integration test asserts on.  Runs inside a sandboxed child with no
// tracing subscriber — same category as the other probe binaries next to
// it.  Opt out of the workspace-level ban on `println!` at the file level
// rather than lifting it for all of ah-cli.
#![allow(clippy::disallowed_methods)]

//! `t4_zero_overhead_probe` — the **T4 "Interpose zero-overhead"**
//! acceptance workload.
//!
//! `specs/Public/AgentHarborFS/AgentHarborFS-Core-Testing.md`:15 states
//! the requirement verbatim:
//!
//! > **T4. Interpose zero-overhead:** Under shim, open→write→read→mmap
//! > large file; assert **no adapter read/write callbacks**; contents
//! > correct.
//!
//! This binary is the "under shim, open→write→read→mmap large file;
//! contents correct" half.  The "no adapter read/write callbacks" half is
//! asserted by the calling test against the WinFsp host's operation
//! counters (`crates/agentharborfs-winfsp-host/src/op_counters.rs`).
//!
//! ## Why the four legs, in this order
//!
//! The premise of interpose mode is that the daemon hands the process a
//! **real NTFS handle** on the backstore via `DuplicateHandle`
//! (`AgentHarborFS-Core.md`:51-53), after which the kernel serves all data
//! I/O on it and the AgentHarborFS user-mode filesystem is out of the data
//! path entirely.  Each leg tests a distinct way that premise can fail:
//!
//! * **open** — `CreateFileW`, which the shim hooks.  If the hook declines
//!   (or no hook is installed) the path resolves through the § 5.8
//!   whole-drive device map into the WinFsp mount instead, and every
//!   subsequent leg is served by adapter callbacks.
//! * **write** and **read** — `WriteFile` / `ReadFile`, which the shim
//!   deliberately does **not** hook.  They therefore go wherever the
//!   HANDLE from the open leg points, making them a direct probe of what
//!   that open actually returned.
//! * **mmap** — `CreateFileMappingW` + `MapViewOfFile`.  Section creation
//!   and page-in are performed by the kernel's memory manager with *no*
//!   user-mode call the shim could intercept, so a mapped-view read is the
//!   sharpest available test: if the handle is backed by the WinFsp
//!   volume, page-ins land on the adapter as `Read` callbacks and nothing
//!   in user space can hide it.
//!
//! The file is written with a position-derived pattern (not a constant) so
//! a torn, mis-offset or short read is detected rather than passing on a
//! run of identical bytes.
//!
//! ## Diagnostic lines (stdout)
//!
//! ```text
//! T4_TARGET=<absolute path as the child sees it>
//! T4_BYTES=<size in bytes>
//! T4_WROTE=<bytes written>
//! T4_READ_OK=<bytes verified via ReadFile>
//! T4_MMAP_OK=<bytes verified via the mapped view>
//! T4_DONE
//! ```
//!
//! Any failure is reported on stderr and exits non-zero, so the calling
//! test never has to distinguish "probe broke" from "assertion failed".

#[cfg(target_os = "windows")]
fn main() {
    if let Err(err) = windows_impl::run() {
        eprintln!("t4_zero_overhead_probe: {err}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "windows"))]
fn main() {
    eprintln!("t4_zero_overhead_probe is Windows-only");
    std::process::exit(2);
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READONLY, UnmapViewOfFile,
    };

    /// Default payload size.  "Large" for T4's purposes means *large
    /// enough that the kernel must page a mapped view in more than one
    /// chunk*, so that a mapping served by the adapter produces many
    /// `Read` callbacks rather than possibly zero.  64 MiB is comfortably
    /// past that while staying trivial for a temp directory.
    const DEFAULT_BYTES: usize = 64 * 1024 * 1024;

    /// Byte written at `offset`.
    ///
    /// A position-derived value (rather than a constant fill) is what
    /// makes a short or mis-offset read detectable: any shifted window of
    /// this sequence differs from the expected one at the first byte.
    /// The `* 31` decorrelates adjacent pages so a whole-page mix-up is
    /// caught too, and wrapping arithmetic keeps it defined at every
    /// offset.
    #[inline]
    fn expected_byte(offset: usize) -> u8 {
        (offset.wrapping_mul(31) ^ (offset >> 13)) as u8
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<String> = std::env::args().collect();
        let target = args.get(1).ok_or("usage: t4_zero_overhead_probe <path> [size_bytes]")?;
        let bytes: usize = match args.get(2) {
            Some(raw) => raw.parse().map_err(|e| format!("bad size `{raw}`: {e}"))?,
            None => DEFAULT_BYTES,
        };
        if bytes == 0 {
            return Err("size must be greater than zero".to_string());
        }

        // Report the path we were handed BEFORE touching it, so a failure
        // in the open leg is still attributable to a specific file.
        println!("T4_TARGET={target}");
        println!("T4_BYTES={bytes}");
        std::io::stdout().flush().map_err(|e| format!("flush stdout: {e}"))?;

        // ── Leg 1: open ────────────────────────────────────────────────
        //
        // `File::options().read().write().create(true).truncate(true)`
        // lowers to `CreateFileW(GENERIC_READ|GENERIC_WRITE, CREATE_ALWAYS)`,
        // which the shim's `CreateFileW` hook intercepts and forwards to
        // the daemon as `Request::FdOpen`.  Read access is requested
        // alongside write because the same HANDLE has to serve leg 3 and
        // back the read-only section in leg 4.
        let mut file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(target)
            .map_err(|e| format!("open {target}: {e}"))?;

        // ── Leg 2: write ───────────────────────────────────────────────
        //
        // Buffered in 1 MiB chunks: large enough that the syscall count
        // stays irrelevant, small enough to keep the probe's own working
        // set bounded.
        const CHUNK: usize = 1024 * 1024;
        let mut written = 0usize;
        let mut chunk = vec![0u8; CHUNK];
        while written < bytes {
            let len = CHUNK.min(bytes - written);
            for (i, slot) in chunk[..len].iter_mut().enumerate() {
                *slot = expected_byte(written + i);
            }
            file.write_all(&chunk[..len]).map_err(|e| format!("write at {written}: {e}"))?;
            written += len;
        }
        // Push the bytes out of the process's own buffers so leg 3 and
        // leg 4 are reading what the filesystem holds, not what this
        // process still has in hand.
        file.flush().map_err(|e| format!("flush: {e}"))?;
        file.sync_all().map_err(|e| format!("sync_all: {e}"))?;
        println!("T4_WROTE={written}");

        // ── Leg 3: read ────────────────────────────────────────────────
        file.seek(SeekFrom::Start(0)).map_err(|e| format!("seek 0: {e}"))?;
        let mut verified = 0usize;
        while verified < bytes {
            let len = CHUNK.min(bytes - verified);
            let buf = &mut chunk[..len];
            file.read_exact(buf).map_err(|e| format!("read at {verified}: {e}"))?;
            for (i, got) in buf.iter().enumerate() {
                let want = expected_byte(verified + i);
                if *got != want {
                    return Err(format!(
                        "content mismatch via ReadFile at offset {}: got {got:#04x}, want {want:#04x}",
                        verified + i
                    ));
                }
            }
            verified += len;
        }
        println!("T4_READ_OK={verified}");

        // ── Leg 4: mmap ────────────────────────────────────────────────
        //
        // `CreateFileMappingW(hFile, …, PAGE_READONLY, 0, 0, NULL)` with a
        // zero maximum size maps the whole current file; `MapViewOfFile`
        // with a zero length maps from the offset to the end of the
        // section.  See
        // <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createfilemappingw>
        // and
        // <https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-mapviewoffile>.
        //
        // SAFETY: `file` is a live HANDLE with GENERIC_READ, which is what
        // PAGE_READONLY requires.  The mapping and view are both released
        // below before `file` is dropped, so neither outlives the handle
        // it was derived from.
        let mapping: HANDLE = unsafe {
            CreateFileMappingW(
                file.as_raw_handle() as HANDLE,
                std::ptr::null(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            return Err(format!(
                "CreateFileMappingW failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: `mapping` is a valid section handle created immediately
        // above; FILE_MAP_READ matches its PAGE_READONLY protection.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            let err = std::io::Error::last_os_error();
            // SAFETY: `mapping` is valid and not yet closed.
            unsafe { CloseHandle(mapping) };
            return Err(format!("MapViewOfFile failed: {err}"));
        }

        // SAFETY: the view is `bytes` long because the section was created
        // from a file of exactly that size (leg 2 wrote it and `sync_all`
        // committed it), and it stays mapped for the lifetime of this
        // slice.  The memory is read-only and never aliased mutably.
        let mapped = unsafe { std::slice::from_raw_parts(view.Value as *const u8, bytes) };
        let mut mmap_mismatch: Option<String> = None;
        for (offset, got) in mapped.iter().enumerate() {
            let want = expected_byte(offset);
            if *got != want {
                mmap_mismatch = Some(format!(
                    "content mismatch via mapped view at offset {offset}: \
                     got {got:#04x}, want {want:#04x}"
                ));
                break;
            }
        }
        let mmap_verified = mapped.len();
        // `mapped` is a borrow of the view and is dead from here on; the
        // two unmap/close calls below must therefore be the last uses of
        // `view` and `mapping`.  They run in reverse acquisition order,
        // and BEFORE any mismatch is reported, so a failing probe still
        // tears its mapping down — a leaked view would keep the file open
        // and could mask the caller's own cleanup errors.
        // SAFETY: `view` was returned by the `MapViewOfFile` above and has
        // not been unmapped yet.
        unsafe { UnmapViewOfFile(view) };
        // SAFETY: `mapping` is valid and has not been closed yet.
        unsafe { CloseHandle(mapping) };

        if let Some(err) = mmap_mismatch {
            return Err(err);
        }
        println!("T4_MMAP_OK={mmap_verified}");

        drop(file);
        println!("T4_DONE");
        std::io::stdout().flush().map_err(|e| format!("final flush: {e}"))?;
        Ok(())
    }
}
