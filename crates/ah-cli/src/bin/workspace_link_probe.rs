// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `workspace_link_probe` — what happens to a symbolic link or junction a
//! process creates **inside the workspace** (or inside a writable carve-out),
//! and to accesses through it.
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2 says such a link is stored in the
//! branch and works as it does outside the sandbox (the transparency
//! principle).  This probe records, cell by cell, what each step actually
//! does, so the same binary run on the host and in the sandbox (on each
//! AgentHarborFS transport) can be compared line for line.  It is the
//! measurement behind milestones M1–M3 of
//! `milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`.
//!
//! Usage: `workspace_link_probe <ws-abs> <outside-abs> <carveout-abs>
//! <blacklist-abs> [<ws-short> <blacklist-short>]`
//!
//! Expected fixture (created by the test before the run):
//!  * `<ws>\tdir\inner.txt`  containing `INNER`
//!  * `<ws>\tfile.txt`       containing `TFILE`
//!  * `<ws>\untouched.txt`   (never opened by the probe; must be listed)
//!  * `<outside>\outside.txt` containing `OUTSIDE` (an out-of-workspace,
//!    read-only-passthrough directory)
//!  * `<carveout>\ctarget\c.txt` containing `CARVE` (a writable host
//!    carve-out, `--mount-rw`, where § 1.2 says a link is created on the host)
//!  * `<blacklist>\secret.txt` containing `SECRET` (a `--blacklist`
//!    directory in the sandbox runs; the host baseline has no blacklist)
//!
//! `<ws-short>` / `<blacklist-short>` are the 8.3 short spellings of the
//! workspace and of the blacklisted directory, computed by the caller on the
//! host (`GetShortPathNameW`).  When they are given and differ from the long
//! spellings, the `SHORT_*` cells link through them; otherwise the probe
//! prints `SHORT_AVAILABLE=no` and skips those cells.
//!
//! The primitives are the ones `cmd.exe`'s `mklink` uses: `/D` and the plain
//! form call `CreateSymbolicLinkW` with
//! `SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE`; `/J` creates a directory
//! and writes an `IO_REPARSE_TAG_MOUNT_POINT` reparse point with
//! `FSCTL_SET_REPARSE_POINT`.  Besides the link cells the probe lists the
//! workspace with `FindFirstFileW` and with
//! `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)` — the
//! `NtQueryDirectoryFile` route — and reports each link's entry
//! (`<KEY>_LISTFIND` / `<KEY>_LISTNT`), and removes the reparse data of a
//! junction and of a file symbolic link with `FSCTL_DELETE_REPARSE_POINT`
//! (`DELREP_*`).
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
        FindClose, FindFirstFileW, FindNextFileW, GetFileAttributesW, GetFileInformationByHandleEx,
        OPEN_EXISTING, ReadFile, WIN32_FIND_DATAW, WriteFile,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
    const FILE_LIST_DIRECTORY: u32 = 0x1;
    const ERROR_NO_MORE_FILES: u32 = 18;
    const SYMBOLIC_LINK_FLAG_DIRECTORY: u32 = 0x1;
    const SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE: u32 = 0x2;
    // CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 41 / 42 / 43, METHOD_BUFFERED, …) — see
    // https://learn.microsoft.com/windows/win32/api/winioctl/ni-winioctl-fsctl_set_reparse_point
    // and https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    const FSCTL_DELETE_REPARSE_POINT: u32 = 0x0009_00AC;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    /// `FILE_INFO_BY_HANDLE_CLASS::FileIdBothDirectoryInfo`, which kernel32
    /// answers with `NtQueryDirectoryFile(FileIdBothDirectoryInformation)`.
    const FILE_ID_BOTH_DIRECTORY_INFO_CLASS: i32 = 10;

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

    /// `FSCTL_DELETE_REPARSE_POINT` on the link object at `link` (opened
    /// with `FILE_FLAG_OPEN_REPARSE_POINT`): an 8-byte `REPARSE_DATA_BUFFER`
    /// header carrying `tag` and `data_length` — which must be 0, and the tag
    /// the link's own
    /// (https://learn.microsoft.com/windows-hardware/drivers/ifs/fsctl-delete-reparse-point).
    fn delete_reparse_point(link: &str, tag: u32, data_length: u16) -> Result<(), u32> {
        let h = open(
            link,
            GENERIC_WRITE,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )?;
        let mut header = Vec::with_capacity(8);
        header.extend_from_slice(&tag.to_le_bytes());
        header.extend_from_slice(&data_length.to_le_bytes());
        header.extend_from_slice(&0u16.to_le_bytes()); // Reserved
        let mut returned = 0u32;
        // SAFETY: `header` is readable for its length; `h` is a live handle.
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_DELETE_REPARSE_POINT,
                header.as_ptr().cast(),
                header.len() as u32,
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
            return Err(err);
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
        let path_off = match tag {
            IO_REPARSE_TAG_MOUNT_POINT => 16usize,
            IO_REPARSE_TAG_SYMLINK => 20usize,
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
        Ok(format!(
            "{} {}",
            tag_name(tag),
            String::from_utf16_lossy(&units)
        ))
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

    /// The tag name a probe line reports.
    fn tag_name(tag: u32) -> String {
        match tag {
            IO_REPARSE_TAG_MOUNT_POINT => "mount-point".to_string(),
            IO_REPARSE_TAG_SYMLINK => "symlink".to_string(),
            0 => "none".to_string(),
            t => format!("0x{t:08x}"),
        }
    }

    /// How a directory listing describes one entry: is it a directory, does
    /// it carry `FILE_ATTRIBUTE_REPARSE_POINT`, and with which reparse tag.
    /// `WIN32_FIND_DATAW::dwReserved0` and `FILE_ID_BOTH_DIR_INFO::EaSize`
    /// hold the tag exactly when the attribute is set
    /// (https://learn.microsoft.com/windows/win32/api/minwinbase/ns-minwinbase-win32_find_dataw,
    /// https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_id_both_dir_information).
    fn describe_entry(attrs: u32, tag: u32) -> String {
        let reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        format!(
            "dir={} reparse={reparse} tag={}",
            attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
            tag_name(if reparse { tag } else { 0 })
        )
    }

    /// The name stored in a `WIN32_FIND_DATAW`.
    fn find_data_name(data: &WIN32_FIND_DATAW) -> String {
        let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
        String::from_utf16_lossy(&data.cFileName[..len])
    }

    /// Every entry `FindFirstFileW(pattern)` / `FindNextFileW` list, with
    /// its description ([`describe_entry`]).
    fn find_all(pattern: &str) -> Result<Vec<(String, String)>, u32> {
        let wide = to_wide(pattern);
        // SAFETY: an all-zero WIN32_FIND_DATAW is a valid out-buffer.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated; `data` is writable.
        let h = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let mut out = Vec::new();
        loop {
            out.push((
                find_data_name(&data),
                describe_entry(data.dwFileAttributes, data.dwReserved0),
            ));
            // SAFETY: `h` is a live find handle; `data` is writable.
            if unsafe { FindNextFileW(h, &mut data) } == 0 {
                break;
            }
        }
        // SAFETY: `h` is a live find handle owned here.
        unsafe { FindClose(h) };
        Ok(out)
    }

    /// Every entry of `dir` as `NtQueryDirectoryFile` reports it, read
    /// through `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`.
    /// `FILE_ID_BOTH_DIR_INFO` (ntifs.h): attributes at 56, name length at
    /// 60, `EaSize` at 64, the name at 104.
    fn list_with_nt_query_directory(dir: &str) -> Result<Vec<(String, String)>, u32> {
        let h = open(
            dir,
            FILE_LIST_DIRECTORY,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
        )?;
        let mut out = Vec::new();
        // 64 KiB, 8-byte aligned as the FILE_*_INFORMATION layouts need.
        let mut buf = vec![0u64; 8 * 1024];
        let result = loop {
            // SAFETY: `buf` is writable for its byte length; `h` is live.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    h,
                    FILE_ID_BOTH_DIRECTORY_INFO_CLASS,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                )
            };
            if ok == 0 {
                let err = last_error();
                break if err == ERROR_NO_MORE_FILES {
                    Ok(())
                } else {
                    Err(err)
                };
            }
            // SAFETY: the buffer is initialised for its whole length.
            let bytes: &[u8] =
                unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), buf.len() * 8) };
            let mut at = 0usize;
            loop {
                let u32_at = |offset: usize| {
                    let o = at + offset;
                    u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
                };
                let next = u32_at(0) as usize;
                let name_len = u32_at(60) as usize;
                let Some(name_bytes) = bytes.get(at + 104..at + 104 + name_len) else {
                    break;
                };
                let units: Vec<u16> =
                    name_bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                out.push((
                    String::from_utf16_lossy(&units),
                    describe_entry(u32_at(56), u32_at(64)),
                ));
                if next == 0 {
                    break;
                }
                at += next;
            }
        };
        // SAFETY: `h` is a live handle owned here.
        unsafe { CloseHandle(h) };
        result.map(|()| out)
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
        /// Overwrite the link itself (a file link), following it as an
        /// ordinary `CreateFileW(CREATE_ALWAYS)` does.
        write_self: bool,
    }

    impl<'a> LinkCell<'a> {
        fn new(key: &'a str, link: String, target: String, kind: Kind) -> Self {
            Self {
                key,
                link,
                target,
                kind,
                read_through: None,
                write_through: None,
                write_self: false,
            }
        }

        fn read(mut self, rel: &'a str) -> Self {
            self.read_through = Some(rel);
            self
        }

        fn write(mut self, name: &'a str) -> Self {
            self.write_through = Some(name);
            self
        }

        fn overwrite(mut self) -> Self {
            self.write_self = true;
            self
        }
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
        if cell.write_self {
            report(
                &format!("{key}_WRITE"),
                write_file(&cell.link, b"WRITTEN_THROUGH_LINK").map(|()| cell.link.clone()),
            );
        }
    }

    /// The listing cells: every `l_*` entry of the workspace root through
    /// both enumeration routes (M3: a link is listed as a reparse point with
    /// its tag, as NTFS lists it).
    fn run_listing_cells(ws: &str) {
        let listings = [
            ("LISTFIND", find_all(&format!(r"{ws}\*"))),
            ("LISTNT", list_with_nt_query_directory(ws)),
        ];
        for (suffix, listing) in listings {
            match listing {
                Ok(entries) => {
                    // An entry only the lower layer (the host workspace)
                    // has, never opened in the session: the listing is the
                    // session's merged view, not the backstore's copy.
                    let lower = entries.iter().any(|(name, _)| name == "untouched.txt");
                    println!(
                        "WS_UNTOUCHED_{suffix}=OK {}",
                        if lower { "listed" } else { "missing" }
                    );
                    for (name, description) in entries {
                        if let Some(rest) = name.strip_prefix("l_") {
                            println!("{}_{suffix}=OK {description}", rest.to_ascii_uppercase());
                        }
                    }
                }
                Err(e) => println!("WS_{suffix}=ERR:{e}"),
            }
        }
    }

    /// The `FSCTL_DELETE_REPARSE_POINT` cells (M3): a junction and a file
    /// symbolic link lose their reparse data and stay behind as an empty
    /// directory / an empty file, as on NTFS; a wrong tag, a non-zero data
    /// length, a second delete and a plain directory are refused with the
    /// file system's own errors.
    fn run_delete_reparse_cells(ws: &str) {
        let junc = format!(r"{ws}\l_del_junc");
        let created = create_junction(&junc, &format!(r"{ws}\tdir"));
        let ok = created.is_ok();
        report("DELREP_JUNC_CREATE", created.map(|()| ""));
        if ok {
            report(
                "DELREP_JUNC_MISMATCH",
                delete_reparse_point(&junc, IO_REPARSE_TAG_SYMLINK, 0).map(|()| ""),
            );
            report(
                "DELREP_JUNC_BADLEN",
                delete_reparse_point(&junc, IO_REPARSE_TAG_MOUNT_POINT, 4).map(|()| ""),
            );
            report(
                "DELREP_JUNC_DELETE",
                delete_reparse_point(&junc, IO_REPARSE_TAG_MOUNT_POINT, 0).map(|()| ""),
            );
            report("DELREP_JUNC_ATTRS", attributes(&junc));
            report("DELREP_JUNC_GETREPARSE", read_reparse_point(&junc));
            report(
                "DELREP_JUNC_COUNT",
                find_all(&format!(r"{junc}\*")).map(|entries| {
                    entries.iter().filter(|(name, _)| name != "." && name != "..").count()
                }),
            );
            report(
                "DELREP_JUNC_AGAIN",
                delete_reparse_point(&junc, IO_REPARSE_TAG_MOUNT_POINT, 0).map(|()| ""),
            );
            report(
                "DELREP_JUNC_TARGET_READ",
                read_file(&format!(r"{ws}\tdir\inner.txt")).map(|s| s.trim().to_string()),
            );
        }
        let symfile = format!(r"{ws}\l_del_symfile");
        let created = create_symlink(&symfile, "tfile.txt", false);
        let ok = created.is_ok();
        report("DELREP_SYMFILE_CREATE", created.map(|()| ""));
        if ok {
            report(
                "DELREP_SYMFILE_DELETE",
                delete_reparse_point(&symfile, IO_REPARSE_TAG_SYMLINK, 0).map(|()| ""),
            );
            report("DELREP_SYMFILE_ATTRS", attributes(&symfile));
            report(
                "DELREP_SYMFILE_READ",
                read_file(&symfile).map(|s| format!("len={}", s.len())),
            );
            report(
                "DELREP_SYMFILE_TARGET_READ",
                read_file(&format!(r"{ws}\tfile.txt")).map(|s| s.trim().to_string()),
            );
        }
        report(
            "DELREP_PLAIN_DELETE",
            delete_reparse_point(&format!(r"{ws}\tdir"), IO_REPARSE_TAG_MOUNT_POINT, 0)
                .map(|()| ""),
        );
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        if args.len() < 5 {
            eprintln!(
                "usage: workspace_link_probe <ws-abs> <outside-abs> <carveout-abs> \
                 <blacklist-abs> [<ws-short> <blacklist-short>]"
            );
            return std::process::ExitCode::from(2);
        }
        let clean = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_string();
        let ws = clean(&args[1]);
        let outside = clean(&args[2]);
        let carveout = clean(&args[3]);
        let blacklist = clean(&args[4]);
        let short = match (args.get(5), args.get(6)) {
            (Some(ws_short), Some(bl_short))
                if !clean(ws_short).eq_ignore_ascii_case(&ws)
                    && !clean(bl_short).eq_ignore_ascii_case(&blacklist) =>
            {
                Some((clean(ws_short), clean(bl_short)))
            }
            _ => None,
        };

        // ── Links in the workspace ──
        let mut cells = vec![
            // Relative directory symlink inside the workspace (`mklink /D l tdir`),
            // then a path THROUGH it (mid-path resolution).
            LinkCell::new(
                "SYMDIR_REL",
                format!(r"{ws}\l_symdir_rel"),
                "tdir".to_string(),
                Kind::DirSymlink,
            )
            .read("inner.txt")
            .write("via_symdir_rel.txt"),
            // The same link with an ABSOLUTE Windows target
            // (`mklink /D l C:\…\ws\tdir`).
            LinkCell::new(
                "SYMDIR_ABS",
                format!(r"{ws}\l_symdir_abs"),
                format!(r"{ws}\tdir"),
                Kind::DirSymlink,
            )
            .read("inner.txt")
            .write("via_symdir_abs.txt"),
            // Relative file symlink (`mklink l tfile.txt`), read through its
            // final component.
            LinkCell::new(
                "SYMFILE_REL",
                format!(r"{ws}\l_symfile_rel"),
                "tfile.txt".to_string(),
                Kind::FileSymlink,
            ),
            // Absolute file symlink.
            LinkCell::new(
                "SYMFILE_ABS",
                format!(r"{ws}\l_symfile_abs"),
                format!(r"{ws}\tfile.txt"),
                Kind::FileSymlink,
            ),
            // Junction to a workspace directory (`mklink /J l C:\…\ws\tdir`).
            LinkCell::new(
                "JUNC_WS",
                format!(r"{ws}\l_junc_ws"),
                format!(r"{ws}\tdir"),
                Kind::Junction,
            )
            .read("inner.txt")
            .write("via_junc_ws.txt"),
            // Junction to an out-of-workspace (read-only passthrough) host
            // directory.  A write through it must not reach the host.
            LinkCell::new(
                "JUNC_OUT",
                format!(r"{ws}\l_junc_out"),
                outside.clone(),
                Kind::Junction,
            )
            .read("outside.txt")
            .write("via_junc_out.txt"),
            // Directory symlink to the same out-of-workspace directory.
            LinkCell::new(
                "SYMDIR_OUT",
                format!(r"{ws}\l_symdir_out"),
                outside.clone(),
                Kind::DirSymlink,
            )
            .read("outside.txt")
            .write("via_symdir_out.txt"),
            // Directory symlink to a writable carve-out: a write through it
            // reaches the host carve-out, as a direct write does.
            LinkCell::new(
                "SYMDIR_CARVE",
                format!(r"{ws}\l_symdir_carve"),
                format!(r"{carveout}\ctarget"),
                Kind::DirSymlink,
            )
            .read("c.txt")
            .write("via_symdir_carve.txt"),
            // File symlink to a blacklisted file: the sandbox must deny the
            // read (§ 5.2 classifies the target), the host reads it.
            LinkCell::new(
                "SYMFILE_BL",
                format!(r"{ws}\l_symfile_bl"),
                format!(r"{blacklist}\secret.txt"),
                Kind::FileSymlink,
            ),
        ];

        // ── Targets spelled with 8.3 short names (§ 5.6) ──
        match &short {
            Some((ws_short, bl_short)) => {
                println!("SHORT_AVAILABLE=yes");
                // A directory that exists only where it was created: in the
                // branch inside the sandbox, on the host outside it.
                let newdir = format!(r"{ws}\newdir");
                let seeded = std::fs::create_dir_all(&newdir)
                    .map_err(|e| e.raw_os_error().unwrap_or(-1))
                    .and_then(|()| {
                        write_file(&format!(r"{newdir}\n.txt"), b"NEWFILE").map_err(|e| e as i32)
                    });
                report("SHORT_NEW_SEED", seeded.map(|()| ""));
                cells.push(
                    LinkCell::new(
                        "SHORT_SYMDIR",
                        format!(r"{ws}\l_short_symdir"),
                        format!(r"{ws_short}\tdir"),
                        Kind::DirSymlink,
                    )
                    .read("inner.txt")
                    .write("via_short_symdir.txt"),
                );
                cells.push(
                    LinkCell::new(
                        "SHORT_JUNC",
                        format!(r"{ws}\l_short_junc"),
                        format!(r"{ws_short}\tdir"),
                        Kind::Junction,
                    )
                    .read("inner.txt")
                    .write("via_short_junc.txt"),
                );
                cells.push(
                    LinkCell::new(
                        "SHORT_NEW",
                        format!(r"{ws}\l_short_new"),
                        format!(r"{ws_short}\newdir"),
                        Kind::DirSymlink,
                    )
                    .read("n.txt"),
                );
                cells.push(LinkCell::new(
                    "SHORT_BL",
                    format!(r"{ws}\l_short_bl"),
                    format!(r"{bl_short}\secret.txt"),
                    Kind::FileSymlink,
                ));
            }
            None => println!("SHORT_AVAILABLE=no"),
        }
        for cell in &cells {
            run_cell(cell);
        }

        // ── Directory listings, then reparse-point removal ──
        run_listing_cells(&ws);
        run_delete_reparse_cells(&ws);

        // ── Links inside a writable carve-out (§ 1.2: created on the host,
        // every access through them classified by the resolved target) ──
        let carve_cells = [
            // A relative directory symlink and a junction, both onto a
            // carve-out directory.
            LinkCell::new(
                "CARVE_SYMDIR",
                format!(r"{carveout}\l_carve_symdir"),
                "ctarget".to_string(),
                Kind::DirSymlink,
            )
            .read("c.txt"),
            LinkCell::new(
                "CARVE_JUNC",
                format!(r"{carveout}\l_carve_junc"),
                format!(r"{carveout}\ctarget"),
                Kind::Junction,
            )
            .read("c.txt"),
            // Crossing the boundary INTO the workspace: reads and writes
            // through these must reach the session's view of the workspace
            // (the branch), never the host workspace.
            LinkCell::new(
                "CARVE_JUNC_WS",
                format!(r"{carveout}\l_carve_junc_ws"),
                format!(r"{ws}\tdir"),
                Kind::Junction,
            )
            .read("inner.txt")
            .write("via_carve_junc_ws.txt"),
            LinkCell::new(
                "CARVE_SYMDIR_WS",
                format!(r"{carveout}\l_carve_symdir_ws"),
                format!(r"{ws}\tdir"),
                Kind::DirSymlink,
            )
            .read("inner.txt")
            .write("via_carve_symdir_ws.txt"),
            LinkCell::new(
                "CARVE_SYMFILE_WS",
                format!(r"{carveout}\l_carve_symfile_ws"),
                format!(r"{ws}\tfile.txt"),
                Kind::FileSymlink,
            )
            .overwrite(),
            // Onto a read-only passthrough directory: reads allowed, writes
            // denied as a direct write is.
            LinkCell::new(
                "CARVE_JUNC_OUT",
                format!(r"{carveout}\l_carve_junc_out"),
                outside.clone(),
                Kind::Junction,
            )
            .read("outside.txt")
            .write("via_carve_junc_out.txt"),
            // Onto a blacklisted directory: the read is denied.
            LinkCell::new(
                "CARVE_JUNC_BL",
                format!(r"{carveout}\l_carve_junc_bl"),
                blacklist.clone(),
                Kind::Junction,
            )
            .read("secret.txt"),
        ];
        for cell in &carve_cells {
            run_cell(cell);
        }
        // What the writes through the carve-out links left in the session's
        // view of the workspace.
        report(
            "CARVE_READBACK_JUNC_READ",
            read_file(&format!(r"{ws}\tdir\via_carve_junc_ws.txt")).map(|s| s.trim().to_string()),
        );
        report(
            "CARVE_READBACK_TFILE_READ",
            read_file(&format!(r"{ws}\tfile.txt")).map(|s| s.trim().to_string()),
        );
        println!("WORKSPACE_LINK_PROBE_DONE");
        std::process::ExitCode::SUCCESS
    }
}
