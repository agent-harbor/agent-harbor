// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `workspace_link_probe` — what happens to a symbolic link or junction a
//! process creates **inside the workspace**, and to accesses through it.
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2 says such a link is stored in the
//! branch and works as it does outside the sandbox (the transparency
//! principle).  This probe records, cell by cell, what each step actually
//! does, so the same binary run on the host and in the sandbox (on each
//! AgentHarborFS transport) can be compared line for line.  It is the
//! measurement behind milestone M1 of
//! `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`.
//!
//! Usage: `workspace_link_probe <ws-abs> <outside-abs> <carveout-abs>`
//!
//! Expected fixture (created by the test before the run):
//!  * `<ws>\tdir\inner.txt`  containing `INNER`
//!  * `<ws>\tfile.txt`       containing `TFILE`
//!  * `<outside>\outside.txt` containing `OUTSIDE` (an out-of-workspace,
//!    read-only-passthrough directory)
//!  * `<carveout>\ctarget\c.txt` containing `CARVE` (a writable host
//!    carve-out, `--mount-rw`, where § 1.2 says a link is created on the host)
//!
//! The primitives are the ones `cmd.exe`'s `mklink` uses: `/D` and the plain
//! form call `CreateSymbolicLinkW` with
//! `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE`; `/J` creates a directory
//! and writes an `IO_REPARSE_TAG_MOUNT_POINT` reparse point with
//! `FSCTL_SET_REPARSE_POINT`.
//!
//! Every cell prints one `KEY=OK[ detail]` or `KEY=ERR:<win32 code>` line
//! (a junction's error names the failing step: `mkdir:`, `open-dir:` or
//! `set-reparse:`).

#[cfg(not(target_os = "windows"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(1)
}

#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    win::main()
}

#[cfg(target_os = "windows")]
mod win {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, CreateFileW, CreateSymbolicLinkW, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileAttributesW, OPEN_EXISTING, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    const SYMBOLIC_LINK_FLAG_DIRECTORY: u32 = 0x1;
    const SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE: u32 = 0x2;
    // CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 41 / 42, METHOD_BUFFERED, …) — see
    // https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_set_reparse_point
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn last_error() -> u32 {
        // SAFETY: reads the calling thread's last-error value.
        unsafe { GetLastError() }
    }

    fn open(path: &str, access: u32, disposition: u32, flags: u32) -> Result<HANDLE, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                disposition,
                flags,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    /// Read up to 4 KiB of `path` (following links, as an ordinary open does).
    fn read_file(path: &str) -> Result<String, u32> {
        let h = open(path, GENERIC_READ, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL)?;
        let mut buf = vec![0u8; 4096];
        let mut read = 0u32;
        // SAFETY: `buf` is writable for its length; `h` is a live handle.
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        let err = if ok == 0 { last_error() } else { 0 };
        // SAFETY: `h` is a live handle owned here.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    }

    /// Create (or truncate) `path` and write `payload` into it.
    fn write_file(path: &str, payload: &[u8]) -> Result<(), u32> {
        let h = open(path, GENERIC_WRITE, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL)?;
        let mut written = 0u32;
        // SAFETY: `payload` is readable for its length; `h` is a live handle.
        let ok = unsafe {
            WriteFile(
                h,
                payload.as_ptr(),
                payload.len() as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        let err = if ok == 0 { last_error() } else { 0 };
        // SAFETY: `h` is a live handle owned here.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        Ok(())
    }

    fn create_symlink(link: &str, target: &str, directory: bool) -> Result<(), u32> {
        let link_w = to_wide(link);
        let target_w = to_wide(target);
        let mut flags = SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE;
        if directory {
            flags |= SYMBOLIC_LINK_FLAG_DIRECTORY;
        }
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let ok = unsafe { CreateSymbolicLinkW(link_w.as_ptr(), target_w.as_ptr(), flags) };
        if !ok {
            return Err(last_error());
        }
        Ok(())
    }

    /// `mklink /J link target`: an empty directory plus a mount-point reparse
    /// point whose SubstituteName is `\??\<target>` (MS-FSCC 2.1.2.5,
    /// https://learn.microsoft.com/openspecs/windows_protocols/ms-fscc/ca069dad-ed16-42aa-b057-b6b207f447cc).
    fn create_junction(link: &str, target: &str) -> Result<(), String> {
        let link_w = to_wide(link);
        // SAFETY: `link_w` is NUL-terminated and outlives the call.
        if unsafe { CreateDirectoryW(link_w.as_ptr(), std::ptr::null()) } == 0 {
            return Err(format!("mkdir:{}", last_error()));
        }
        let h = open(
            link,
            GENERIC_WRITE,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
        .map_err(|e| format!("open-dir:{e}"))?;
        let subst: Vec<u16> = format!(r"\??\{target}").encode_utf16().collect();
        let print: Vec<u16> = target.encode_utf16().collect();
        let mut path_buffer: Vec<u16> = subst.clone();
        path_buffer.push(0);
        let print_off_units = path_buffer.len();
        path_buffer.extend_from_slice(&print);
        path_buffer.push(0);
        let path_bytes = path_buffer.len() * 2;
        let mut buf = Vec::with_capacity(16 + path_bytes);
        buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        buf.extend_from_slice(&((8 + path_bytes) as u16).to_le_bytes()); // ReparseDataLength
        buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
        buf.extend_from_slice(&0u16.to_le_bytes()); // SubstituteNameOffset
        buf.extend_from_slice(&((subst.len() * 2) as u16).to_le_bytes());
        buf.extend_from_slice(&((print_off_units * 2) as u16).to_le_bytes());
        buf.extend_from_slice(&((print.len() * 2) as u16).to_le_bytes());
        for unit in &path_buffer {
            buf.extend_from_slice(&unit.to_le_bytes());
        }
        let mut returned = 0u32;
        // SAFETY: `buf` is a well-formed REPARSE_DATA_BUFFER readable for its
        // length; `h` is a live handle owned here.
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_SET_REPARSE_POINT,
                buf.as_ptr().cast(),
                buf.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let err = if ok == 0 { last_error() } else { 0 };
        // SAFETY: `h` is a live handle owned here.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(format!("set-reparse:{err}"));
        }
        Ok(())
    }

    /// What `FSCTL_GET_REPARSE_POINT` reports for the link object itself
    /// (opened with `FILE_FLAG_OPEN_REPARSE_POINT`, as `readlink`-style tools
    /// do): `"<tag> <SubstituteName>"`.
    fn read_reparse_point(link: &str) -> Result<String, u32> {
        let h = open(
            link,
            0,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )?;
        let mut buf = vec![0u8; 16 * 1024];
        let mut returned = 0u32;
        // SAFETY: `buf` is writable for its length; `h` is a live handle.
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_GET_REPARSE_POINT,
                std::ptr::null(),
                0,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        let err = if ok == 0 { last_error() } else { 0 };
        // SAFETY: `h` is a live handle owned here.
        unsafe { CloseHandle(h) };
        if ok == 0 {
            return Err(err);
        }
        let buf = &buf[..returned as usize];
        if buf.len() < 16 {
            return Ok("short-buffer".to_string());
        }
        let tag = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let (name, path_off) = match tag {
            IO_REPARSE_TAG_MOUNT_POINT => ("mount-point", 16usize),
            IO_REPARSE_TAG_SYMLINK => ("symlink", 20usize),
            _ => return Ok(format!("tag=0x{tag:08x}")),
        };
        let off = u16::from_le_bytes([buf[8], buf[9]]) as usize;
        let len = u16::from_le_bytes([buf[10], buf[11]]) as usize;
        let start = path_off + off;
        let units: Vec<u16> = buf
            .get(start..start + len)
            .unwrap_or_default()
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        Ok(format!("{name} {}", String::from_utf16_lossy(&units)))
    }

    /// `GetFileAttributesW` of the link object (does it report a reparse point?).
    fn attributes(path: &str) -> Result<String, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return Err(last_error());
        }
        Ok(format!(
            "0x{attrs:x} reparse={}",
            attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0
        ))
    }

    fn report<T: std::fmt::Display, E: std::fmt::Display>(key: &str, result: Result<T, E>) {
        match result {
            Ok(v) => println!("{key}=OK {v}"),
            Err(e) => println!("{key}=ERR:{e}"),
        }
    }

    /// One link cell: create, inspect the link object, then go through it.
    struct LinkCell<'a> {
        key: &'a str,
        link: String,
        target: String,
        kind: Kind,
        /// Path under the link to read (a directory link) or `None` to read
        /// the link itself (a file link).
        read_through: Option<&'a str>,
        /// File name to create under a directory link.
        write_through: Option<&'a str>,
    }

    #[derive(Clone, Copy)]
    enum Kind {
        FileSymlink,
        DirSymlink,
        Junction,
    }

    fn run_cell(cell: &LinkCell<'_>) {
        let key = cell.key;
        let created = match cell.kind {
            Kind::FileSymlink => {
                create_symlink(&cell.link, &cell.target, false).map_err(|e| e.to_string())
            }
            Kind::DirSymlink => {
                create_symlink(&cell.link, &cell.target, true).map_err(|e| e.to_string())
            }
            Kind::Junction => create_junction(&cell.link, &cell.target),
        };
        let ok = created.is_ok();
        report(&format!("{key}_CREATE"), created.map(|()| ""));
        if !ok {
            return;
        }
        report(&format!("{key}_ATTRS"), attributes(&cell.link));
        report(&format!("{key}_GETREPARSE"), read_reparse_point(&cell.link));
        let read_path = match cell.read_through {
            Some(rel) => format!(r"{}\{rel}", cell.link),
            None => cell.link.clone(),
        };
        report(
            &format!("{key}_READ"),
            read_file(&read_path).map(|s| s.trim().to_string()),
        );
        if let Some(name) = cell.write_through {
            let path = format!(r"{}\{name}", cell.link);
            report(
                &format!("{key}_WRITE"),
                write_file(&path, b"WRITTEN_THROUGH_LINK").map(|()| path.clone()),
            );
        }
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        if args.len() < 4 {
            eprintln!("usage: workspace_link_probe <ws-abs> <outside-abs> <carveout-abs>");
            return std::process::ExitCode::from(2);
        }
        let ws = args[1].replace('/', "\\").trim_end_matches('\\').to_string();
        let outside = args[2].replace('/', "\\").trim_end_matches('\\').to_string();
        let carveout = args[3].replace('/', "\\").trim_end_matches('\\').to_string();

        let cells = [
            // Relative directory symlink inside the workspace (`mklink /D l tdir`),
            // then a path THROUGH it (mid-path resolution).
            LinkCell {
                key: "SYMDIR_REL",
                link: format!(r"{ws}\l_symdir_rel"),
                target: "tdir".to_string(),
                kind: Kind::DirSymlink,
                read_through: Some("inner.txt"),
                write_through: Some("via_symdir_rel.txt"),
            },
            // The same link with an ABSOLUTE Windows target
            // (`mklink /D l C:\…\ws\tdir`).
            LinkCell {
                key: "SYMDIR_ABS",
                link: format!(r"{ws}\l_symdir_abs"),
                target: format!(r"{ws}\tdir"),
                kind: Kind::DirSymlink,
                read_through: Some("inner.txt"),
                write_through: Some("via_symdir_abs.txt"),
            },
            // Relative file symlink (`mklink l tfile.txt`), read through its
            // final component.
            LinkCell {
                key: "SYMFILE_REL",
                link: format!(r"{ws}\l_symfile_rel"),
                target: "tfile.txt".to_string(),
                kind: Kind::FileSymlink,
                read_through: None,
                write_through: None,
            },
            // Absolute file symlink.
            LinkCell {
                key: "SYMFILE_ABS",
                link: format!(r"{ws}\l_symfile_abs"),
                target: format!(r"{ws}\tfile.txt"),
                kind: Kind::FileSymlink,
                read_through: None,
                write_through: None,
            },
            // Junction to a workspace directory (`mklink /J l C:\…\ws\tdir`).
            LinkCell {
                key: "JUNC_WS",
                link: format!(r"{ws}\l_junc_ws"),
                target: format!(r"{ws}\tdir"),
                kind: Kind::Junction,
                read_through: Some("inner.txt"),
                write_through: Some("via_junc_ws.txt"),
            },
            // Junction to an out-of-workspace (read-only passthrough) host
            // directory.  A write through it must not reach the host.
            LinkCell {
                key: "JUNC_OUT",
                link: format!(r"{ws}\l_junc_out"),
                target: outside.clone(),
                kind: Kind::Junction,
                read_through: Some("outside.txt"),
                write_through: Some("via_junc_out.txt"),
            },
            // Directory symlink to the same out-of-workspace directory.
            LinkCell {
                key: "SYMDIR_OUT",
                link: format!(r"{ws}\l_symdir_out"),
                target: outside.clone(),
                kind: Kind::DirSymlink,
                read_through: Some("outside.txt"),
                write_through: Some("via_symdir_out.txt"),
            },
            // Inside a writable carve-out: a relative directory symlink and a
            // junction, both onto a carve-out directory.
            LinkCell {
                key: "CARVE_SYMDIR",
                link: format!(r"{carveout}\l_carve_symdir"),
                target: "ctarget".to_string(),
                kind: Kind::DirSymlink,
                read_through: Some("c.txt"),
                write_through: None,
            },
            LinkCell {
                key: "CARVE_JUNC",
                link: format!(r"{carveout}\l_carve_junc"),
                target: format!(r"{carveout}\ctarget"),
                kind: Kind::Junction,
                read_through: Some("c.txt"),
                write_through: None,
            },
        ];
        for cell in &cells {
            run_cell(cell);
        }
        println!("WORKSPACE_LINK_PROBE_DONE");
        std::process::ExitCode::SUCCESS
    }
}
