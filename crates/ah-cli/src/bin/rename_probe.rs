// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Windows-only test-helper binary (see the `[[bin]]` block in
// `crates/ah-cli/Cargo.toml`). Its stdout is the wire signal the integration
// test parses. It runs inside a sandboxed child (no tracing subscriber), so
// opt out of the workspace `println!` ban at the file level.
#![allow(clippy::disallowed_methods)]

//! `rename_probe` — does every way a program renames a file or a directory
//! replace an existing name only when it asks to, as NTFS does?
//!
//! `Local-Sandboxing-on-Windows.md` § 1.2: within the boundary the APIs
//! answer as they would outside. A rename replaces an existing name only when
//! the caller asks — `MOVEFILE_REPLACE_EXISTING`
//! (<https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-movefileexw>),
//! `ReplaceIfExists` / `FILE_RENAME_REPLACE_IF_EXISTS`
//! (<https://learn.microsoft.com/windows-hardware/drivers/ddi/ntifs/ns-ntifs-_file_rename_information>)
//! — and fails `ERROR_ALREADY_EXISTS` / `STATUS_OBJECT_NAME_COLLISION`
//! otherwise; and even when asked, NTFS does not replace a directory, a
//! read-only file, a delete-pending object or (without POSIX semantics) an
//! open file. `e2e_windows_sandbox_a_rename_replaces_only_as_on_the_host` in
//! `crates/ah-cli/tests/sandbox_workspace_agentharborfs_windows.rs` runs this
//! probe on the host and in the sandbox and compares the two.
//!
//! Subcommands:
//!
//! * `seed <src-dir> <dst-dir> <set>` — make the objects every case of `<set>`
//!   works on: each case's source in `<src-dir>` and its existing target in
//!   `<dst-dir>` (see [`win::seed`]).
//! * `run <key> <src-dir> <dst-dir> <set> [<case>,…]` — run every case of
//!   `<set>` (or only those whose `<API>_<SRC>_<TGT>` starts with one of the
//!   given prefixes) on
//!   them: `<key>_<API>_<SRC>_<TGT>=OK` or `ERR:<code>` (a Win32 code, or an
//!   `NTSTATUS` in hex for the `NT*` APIs); `…_HELD` what an open of the
//!   target held across the rename reads afterwards (`OPEN` targets);
//!   `…_BEFORE_SRC` / `…_BEFORE_DST` what the source and the target name
//!   hold before it, and, once every handle is closed, `…_SRC` / `…_DST`
//!   what they hold after it (see [`win::state`]).
//!
//! `<set>` is `full` (every [`win::APIS`] API × source × target, `<src-dir>`
//! and `<dst-dir>` the same directory) or `cross` (a subset across two
//! directories, for a move into or out of another class of directory).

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
        CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FindClose,
        FindFirstFileW, FindNextFileW, GetFileAttributesW, INVALID_FILE_ATTRIBUTES, OPEN_EXISTING,
        ReadFile, WIN32_FIND_DATAW,
    };

    const GENERIC_READ: u32 = 0x8000_0000;
    const DELETE: u32 = 0x0001_0000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

    /// `MoveFileExW` flags (`winbase.h`).
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_COPY_ALLOWED: u32 = 0x2;
    /// `FILE_INFO_BY_HANDLE_CLASS` (`minwinbase.h`).
    const FILE_RENAME_INFO: u32 = 3;
    const FILE_DISPOSITION_INFO: u32 = 4;
    const FILE_RENAME_INFO_EX: u32 = 22;
    /// `FILE_INFORMATION_CLASS` (`wdm.h`).
    const FILE_RENAME_INFORMATION: u32 = 10;
    const FILE_RENAME_INFORMATION_EX: u32 = 65;
    /// `FILE_RENAME_INFORMATION_EX::Flags` (`ntifs.h`).
    const FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x1;
    const FILE_RENAME_POSIX_SEMANTICS: u32 = 0x2;
    const FILE_RENAME_IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
        fn MoveFileW(from: *const u16, to: *const u16) -> i32;
        fn MoveFileWithProgressW(
            from: *const u16,
            to: *const u16,
            progress: *const core::ffi::c_void,
            data: *const core::ffi::c_void,
            flags: u32,
        ) -> i32;
        fn SetFileInformationByHandle(
            h: HANDLE,
            class: u32,
            info: *const core::ffi::c_void,
            len: u32,
        ) -> i32;
        fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
        fn CreateDirectoryW(path: *const u16, security: *const core::ffi::c_void) -> i32;
        fn SetFilePointer(h: HANDLE, distance: i32, high: *mut i32, method: u32) -> u32;
    }

    #[repr(C)]
    struct IoStatusBlock {
        status: isize,
        information: usize,
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtSetInformationFile(
            h: HANDLE,
            iosb: *mut IoStatusBlock,
            info: *const core::ffi::c_void,
            len: u32,
            class: u32,
        ) -> i32;
    }

    /// How a case renames: the API and the flags it passes.
    #[derive(Clone, Copy)]
    enum Api {
        /// `MoveFileExW(from, to, flags)`.
        MoveEx(u32),
        /// `MoveFileW(from, to)`, which never replaces.
        Move,
        /// `MoveFileWithProgressW(from, to, NULL, NULL, flags)`.
        Progress(u32),
        /// `SetFileInformationByHandle(FileRenameInfo)` with `ReplaceIfExists`.
        Info(bool),
        /// `SetFileInformationByHandle(FileRenameInfoEx)` with these `Flags`.
        InfoEx(u32),
        /// `NtSetInformationFile(FileRenameInformation)` with `ReplaceIfExists`.
        Nt(bool),
        /// `NtSetInformationFile(FileRenameInformationEx)` with these `Flags`.
        NtEx(u32),
    }

    const R: u32 = FILE_RENAME_REPLACE_IF_EXISTS;
    const P: u32 = FILE_RENAME_POSIX_SEMANTICS;
    const I: u32 = FILE_RENAME_IGNORE_READONLY_ATTRIBUTE;

    /// Every rename API and flag combination the probe runs, by key.
    const APIS: [(&str, Api); 18] = [
        ("MFX0", Api::MoveEx(0)),
        ("MFXR", Api::MoveEx(MOVEFILE_REPLACE_EXISTING)),
        // What the C runtime's `rename` passes.
        ("MFXC", Api::MoveEx(MOVEFILE_COPY_ALLOWED)),
        ("MF", Api::Move),
        ("MFP0", Api::Progress(0)),
        ("MFPR", Api::Progress(MOVEFILE_REPLACE_EXISTING)),
        ("SFI0", Api::Info(false)),
        ("SFIR", Api::Info(true)),
        ("SFIX0", Api::InfoEx(0)),
        ("SFIXR", Api::InfoEx(R)),
        ("SFIXRP", Api::InfoEx(R | P)),
        ("NT0", Api::Nt(false)),
        ("NTR", Api::Nt(true)),
        ("NTX0", Api::NtEx(0)),
        ("NTXP", Api::NtEx(P)),
        ("NTXR", Api::NtEx(R)),
        ("NTXRP", Api::NtEx(R | P)),
        ("NTXRI", Api::NtEx(R | I)),
    ];

    /// The APIs of the `cross` set.
    const CROSS_APIS: [&str; 5] = ["MFX0", "MFXR", "MF", "SFIR", "NTXRP"];

    /// What a case renames: a file, or a directory holding one file.
    const SOURCES: [&str; 2] = ["F", "D"];

    /// What is at the new name before the rename:
    ///
    /// * `MISS` — nothing;
    /// * `FILE` — a file; `ROF` — a read-only file;
    /// * `EDIR` — an empty directory; `FDIR` — a directory holding a file;
    /// * `DPF` — a file whose delete disposition this process sets, and holds
    ///   across the rename;
    /// * `OPEN` — a file this process holds open (sharing everything) across
    ///   the rename; `OPENX` — one it holds open without `FILE_SHARE_DELETE`;
    /// * `CASE` — the source's own name in another case (a case-only rename);
    /// * `OCASE` — another file's name, spelled in another case.
    const TARGETS: [&str; 10] = [
        "MISS", "FILE", "ROF", "EDIR", "FDIR", "DPF", "OPEN", "OPENX", "CASE", "OCASE",
    ];

    /// The targets of the `cross` set.
    const CROSS_TARGETS: [&str; 3] = ["MISS", "FILE", "EDIR"];

    /// Every `(api, source, target)` case of `set`.
    fn cases(set: &str) -> Vec<(&'static str, Api, &'static str, &'static str)> {
        let mut out = Vec::new();
        for (name, api) in APIS {
            if set == "cross" && !CROSS_APIS.contains(&name) {
                continue;
            }
            for source in SOURCES {
                for target in TARGETS {
                    if set == "cross" && !CROSS_TARGETS.contains(&target) {
                        continue;
                    }
                    out.push((name, api, source, target));
                }
            }
        }
        out
    }

    /// The stem of a case's object names: `<api>-<source>-<target>`.
    fn stem(api: &str, source: &str, target: &str) -> String {
        format!("{api}-{source}-{target}").to_ascii_lowercase()
    }

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn last_error() -> u32 {
        // SAFETY: reads the calling thread's last-error value.
        unsafe { GetLastError() }
    }

    fn win32(ok: i32) -> Result<(), String> {
        if ok == 0 {
            Err(last_error().to_string())
        } else {
            Ok(())
        }
    }

    /// Open `path` (a file or a directory) for `access`, sharing everything.
    fn open(path: &str, access: u32) -> Result<HANDLE, u32> {
        open_sharing(
            path,
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
        )
    }

    /// Open `path` (a file or a directory) for `access`, sharing `share`.
    fn open_sharing(path: &str, access: u32, share: u32) -> Result<HANDLE, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated and outlives the call.
        let h = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                share,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if h == INVALID_HANDLE_VALUE {
            Err(last_error())
        } else {
            Ok(h)
        }
    }

    fn read_handle(h: HANDLE) -> Result<String, u32> {
        let mut buf = vec![0u8; 4096];
        let mut read = 0u32;
        // SAFETY: `h` is a live handle; the buffer is writable for its length.
        let ok = unsafe {
            ReadFile(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(String::from_utf8_lossy(&buf[..read as usize]).into_owned())
    }

    fn read_file(path: &str) -> Result<String, u32> {
        let h = open(path, GENERIC_READ)?;
        let result = read_handle(h);
        // SAFETY: closes the handle opened above.
        unsafe { CloseHandle(h) };
        result
    }

    fn write_new(path: &str, content: &str) -> Result<(), String> {
        std::fs::write(path, content).map_err(|e| e.raw_os_error().unwrap_or(-1).to_string())
    }

    fn mkdir(path: &str) -> Result<(), String> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated; no security attributes.
        win32(unsafe { CreateDirectoryW(wide.as_ptr(), std::ptr::null()) })
    }

    fn set_attributes(path: &str, attributes: u32) -> Result<(), String> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated.
        win32(unsafe { SetFileAttributesW(wide.as_ptr(), attributes) })
    }

    fn attributes(path: &str) -> Result<u32, u32> {
        let wide = to_wide(path);
        // SAFETY: `wide` is NUL-terminated.
        let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            Err(last_error())
        } else {
            Ok(attrs)
        }
    }

    /// The name `FindFirstFileW` reports for `pattern`'s first match, and
    /// every match's name, sorted (`.` and `..` left out).
    fn find(pattern: &str) -> Result<Vec<String>, u32> {
        let wide = to_wide(pattern);
        // SAFETY: an all-zero WIN32_FIND_DATAW is a valid output buffer.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is NUL-terminated; `data` is writable.
        let h = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        if h == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let mut names = Vec::new();
        loop {
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let name = String::from_utf16_lossy(&data.cFileName[..len]);
            if name != "." && name != ".." {
                names.push(name);
            }
            // SAFETY: `h` is a live find handle; `data` is writable.
            if unsafe { FindNextFileW(h, &mut data) } == 0 {
                break;
            }
        }
        // SAFETY: closes the find handle opened above.
        unsafe { FindClose(h) };
        names.sort();
        Ok(names)
    }

    /// What the name `path` holds: `ERR:<code>` when nothing (its attribute
    /// query's error), else the spelling its directory stores
    /// (`FindFirstFileW`), then `F:<content>` for a file (`:RO` after it when
    /// read-only) or `D{<name>:<content>,…}` for a directory and the files in
    /// it.
    fn state(path: &str) -> String {
        let attrs = match attributes(path) {
            Ok(a) => a,
            Err(code) => return format!("ERR:{code}"),
        };
        let stored = find(path)
            .ok()
            .and_then(|names| names.into_iter().next())
            .unwrap_or_else(|| "?".to_string());
        if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
            let entries = match find(&format!(r"{path}\*")) {
                Ok(names) => names
                    .iter()
                    .map(|n| match read_file(&format!(r"{path}\{n}")) {
                        Ok(c) => format!("{n}:{c}"),
                        Err(code) => format!("{n}:ERR:{code}"),
                    })
                    .collect::<Vec<_>>()
                    .join(","),
                Err(code) => format!("ERR:{code}"),
            };
            format!("{stored}|D{{{entries}}}")
        } else {
            let content = match read_file(path) {
                Ok(c) => format!("F:{c}"),
                Err(code) => format!("F:ERR:{code}"),
            };
            let ro = if attrs & FILE_ATTRIBUTE_READONLY != 0 {
                ":RO"
            } else {
                ""
            };
            format!("{stored}|{content}{ro}")
        }
    }

    /// The source's and the new name's paths of a case.
    fn paths(src_dir: &str, dst_dir: &str, s: &str, target: &str) -> (String, String) {
        let src = format!(r"{src_dir}\{s}.src");
        let dst = match target {
            "CASE" => format!(r"{src_dir}\{}.SRC", s.to_ascii_uppercase()),
            "OCASE" => format!(r"{dst_dir}\{}.DST", s.to_ascii_uppercase()),
            _ => format!(r"{dst_dir}\{s}.dst"),
        };
        (src, dst)
    }

    /// `seed <src-dir> <dst-dir> <set>`: each case's source — a file holding
    /// `S:<stem>`, or a directory holding `c.txt` with `SC:<stem>` — in
    /// `<src-dir>`, and its target in `<dst-dir>`: a file holding `T:<stem>`
    /// (`FILE`, `ROF` read-only, `DPF`, `OPEN`, `OCASE`), an empty directory
    /// (`EDIR`) or a directory holding `c.txt` with `TC:<stem>` (`FDIR`).
    /// Prints `SEED=OK` or the first failure.
    fn seed(src_dir: &str, dst_dir: &str, set: &str) {
        let run = || -> Result<(), String> {
            for (api, _, source, target) in cases(set) {
                let s = stem(api, source, target);
                let src = format!(r"{src_dir}\{s}.src");
                if source == "F" {
                    write_new(&src, &format!("S:{s}"))?;
                } else {
                    mkdir(&src)?;
                    write_new(&format!(r"{src}\c.txt"), &format!("SC:{s}"))?;
                }
                let dst = format!(r"{dst_dir}\{s}.dst");
                match target {
                    "MISS" | "CASE" => {}
                    "EDIR" => mkdir(&dst)?,
                    "FDIR" => {
                        mkdir(&dst)?;
                        write_new(&format!(r"{dst}\c.txt"), &format!("TC:{s}"))?;
                    }
                    _ => write_new(&dst, &format!("T:{s}"))?,
                }
                if target == "ROF" {
                    set_attributes(&dst, FILE_ATTRIBUTE_READONLY)?;
                }
            }
            Ok(())
        };
        match run() {
            Ok(()) => println!("SEED=OK"),
            Err(code) => println!("SEED=ERR:{code}"),
        }
    }

    /// A `FILE_RENAME_INFO` / `FILE_RENAME_INFORMATION{,_EX}` buffer for x64:
    /// `ReplaceIfExists` (a BOOLEAN) or `Flags` (a ULONG) at 0,
    /// `RootDirectory` at 8 (NULL), `FileNameLength` (bytes) at 16,
    /// `FileName` at 20.
    fn rename_buffer(first: u32, name: &str) -> Vec<u8> {
        let name: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().collect();
        let mut buf = vec![0u8; (20 + name.len() * 2 + 2).max(24)];
        buf[0..4].copy_from_slice(&first.to_le_bytes());
        buf[16..20].copy_from_slice(&((name.len() * 2) as u32).to_le_bytes());
        for (i, unit) in name.iter().enumerate() {
            buf[20 + i * 2..22 + i * 2].copy_from_slice(&unit.to_le_bytes());
        }
        buf
    }

    /// Rename `src` to `dst` with `api`: `Ok` or the failure's code.
    fn rename(api: Api, src: &str, dst: &str) -> Result<(), String> {
        let (from, to) = (to_wide(src), to_wide(dst));
        let by_handle = |set: &dyn Fn(HANDLE) -> Result<(), String>| {
            let h = open(src, DELETE | SYNCHRONIZE | FILE_READ_ATTRIBUTES)
                .map_err(|code| format!("open:{code}"))?;
            let result = set(h);
            // SAFETY: closes the handle opened above.
            unsafe { CloseHandle(h) };
            result
        };
        let info = |class: u32, first: u32| {
            by_handle(&|h| {
                let buf = rename_buffer(first, dst);
                // SAFETY: `h` is live and `buf` is the class's structure.
                win32(unsafe {
                    SetFileInformationByHandle(h, class, buf.as_ptr().cast(), buf.len() as u32)
                })
            })
        };
        let nt = |class: u32, first: u32| {
            by_handle(&|h| {
                let buf = rename_buffer(first, &format!(r"\??\{dst}"));
                let mut iosb = IoStatusBlock {
                    status: 0,
                    information: 0,
                };
                // SAFETY: `h` is live and `buf` is the class's structure.
                let status = unsafe {
                    NtSetInformationFile(h, &mut iosb, buf.as_ptr().cast(), buf.len() as u32, class)
                };
                if status < 0 {
                    Err(format!("{:#010x}", status as u32))
                } else {
                    Ok(())
                }
            })
        };
        match api {
            // SAFETY (the three path APIs): both names are NUL-terminated.
            Api::MoveEx(flags) => win32(unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) }),
            Api::Move => win32(unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) }),
            Api::Progress(flags) => win32(unsafe {
                MoveFileWithProgressW(
                    from.as_ptr(),
                    to.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    flags,
                )
            }),
            Api::Info(replace) => info(FILE_RENAME_INFO, u32::from(replace)),
            Api::InfoEx(flags) => info(FILE_RENAME_INFO_EX, flags),
            Api::Nt(replace) => nt(FILE_RENAME_INFORMATION, u32::from(replace)),
            Api::NtEx(flags) => nt(FILE_RENAME_INFORMATION_EX, flags),
        }
    }

    /// `run <key> <src-dir> <dst-dir> <set>`: every case of `set`, on the
    /// objects `seed` made.
    fn run(key: &str, src_dir: &str, dst_dir: &str, set: &str, only: &str) {
        for (api, how, source, target) in cases(set) {
            let case = format!("{api}_{source}_{target}");
            if !only.is_empty() && !only.split(',').any(|o| case.starts_with(o)) {
                continue;
            }
            let s = stem(api, source, target);
            let k = format!("{key}_{api}_{source}_{target}");
            let (src, dst) = paths(src_dir, dst_dir, &s, target);
            println!("{k}_BEFORE_SRC={}", state(&src));
            println!("{k}_BEFORE_DST={}", state(&dst));
            // What the case holds across the rename.
            let mut held: Option<HANDLE> = None;
            let mut prepared = Ok(());
            if target == "DPF" {
                prepared = open(&dst, DELETE | SYNCHRONIZE | FILE_READ_ATTRIBUTES)
                    .map_err(|code| format!("hold:{code}"))
                    .and_then(|h| {
                        held = Some(h);
                        let delete: u8 = 1;
                        // SAFETY: `h` is live; the buffer is one BOOLEAN.
                        win32(unsafe {
                            SetFileInformationByHandle(
                                h,
                                FILE_DISPOSITION_INFO,
                                (&delete as *const u8).cast(),
                                1,
                            )
                        })
                        .map_err(|code| format!("dispose:{code}"))
                    });
            } else if target == "OPEN" || target == "OPENX" {
                let share = if target == "OPEN" {
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
                } else {
                    FILE_SHARE_READ | FILE_SHARE_WRITE
                };
                prepared = open_sharing(&dst, GENERIC_READ | SYNCHRONIZE, share)
                    .map(|h| held = Some(h))
                    .map_err(|code| format!("hold:{code}"));
            }
            let result = prepared.and_then(|()| rename(how, &src, &dst));
            match &result {
                Ok(()) => println!("{k}=OK"),
                Err(code) => println!("{k}=ERR:{code}"),
            }
            if let Some(h) = held {
                if target.starts_with("OPEN") {
                    // SAFETY: `h` is live; rewinds it to read from the start.
                    unsafe { SetFilePointer(h, 0, std::ptr::null_mut(), 0) };
                    match read_handle(h) {
                        Ok(c) => println!("{k}_HELD=OK:{c}"),
                        Err(code) => println!("{k}_HELD=ERR:{code}"),
                    }
                }
                // SAFETY: closes the handle this case held.
                unsafe { CloseHandle(h) };
            }
            println!("{k}_SRC={}", state(&src));
            println!("{k}_DST={}", state(&dst));
        }
    }

    pub(super) fn main() -> std::process::ExitCode {
        let args: Vec<String> = std::env::args().collect();
        let arg = |i: usize| {
            args.get(i).map(|a| a.trim_end_matches('\\').to_string()).unwrap_or_default()
        };
        match arg(1).as_str() {
            "seed" => seed(&arg(2), &arg(3), &arg(4)),
            "run" => run(&arg(2), &arg(3), &arg(4), &arg(5), &arg(6)),
            other => {
                eprintln!("rename_probe: unknown subcommand {other:?}");
                return std::process::ExitCode::from(2);
            }
        }
        std::process::ExitCode::SUCCESS
    }
}
