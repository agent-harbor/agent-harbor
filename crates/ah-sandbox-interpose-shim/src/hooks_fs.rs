// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Filesystem API hooks for the sandbox interpose shim.
//!
//! Hooks Win32 and NT file APIs to rewrite paths from host drives to the
//! overlay drive where AgentHarborFS provides copy-on-write isolation.
//!
//! When dynamic approval is enabled (M3), each filesystem access is checked
//! against the supervisor before proceeding. If the supervisor denies access,
//! the hook returns an error (e.g., ERROR_ACCESS_DENIED for CreateFileW).
#![allow(non_snake_case)]

#[cfg(windows)]
mod windows_hooks {
    use crate::REWRITER;
    use crate::handle_map::{self, PathInfo};
    use crate::path_rewrite::{self, PathRewriter, RewriteBypass};
    use ah_sandbox_supervisor_proto::FsOperation;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_CREATION_DISPOSITION, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE,
    };

    fn get_rewriter() -> Option<&'static PathRewriter> {
        REWRITER.get()
    }

    /// Check with the supervisor client whether a path access should be allowed.
    /// Returns `true` if allowed (or if dynamic approval is disabled).
    ///
    /// The supervisor is only consulted for paths the sandbox actually
    /// mediates — i.e., drive-letter paths the [`PathRewriter`] would
    /// rewrite (bare `C:\…`, `\\?\C:\…`, or `\??\C:\…`). Everything else
    /// (NT device paths like `\Device\KsecDD`, UNC paths, named pipes,
    /// and other NT object paths) is allowed unconditionally because the
    /// OS itself uses those during process startup; gating them would
    /// crash the sandboxed process with `STATUS_DLL_INIT_FAILED` before
    /// `main()` runs.
    ///
    /// Also returns `true` when [`RewriteBypass`] is active, because the
    /// supervisor client's own pipe I/O uses `RewriteBypass::enter()` and
    /// must not re-enter the supervisor check (which would deadlock on
    /// the pipe mutex).
    fn check_access(path: &str, op: FsOperation) -> bool {
        if RewriteBypass::is_active() {
            return true;
        }
        let rewriter = match get_rewriter() {
            Some(r) => r,
            // No path rewriter configured -- the sandbox is not mediating
            // filesystem paths at all, so don't consult the supervisor.
            None => return true,
        };
        if !rewriter.is_sandboxed_path(path) {
            return true;
        }
        crate::check_supervisor_access(path, op)
    }

    // ── CreateFileW ──────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: FILE_SHARE_MODE,
            lpSecurityAttributes: *const SECURITY_ATTRIBUTES,
            dwCreationDisposition: FILE_CREATION_DISPOSITION,
            dwFlagsAndAttributes: FILE_FLAGS_AND_ATTRIBUTES,
            hTemplateFile: HANDLE
        ) -> HANDLE => sandbox_CreateFileW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        lpFileName, dwDesiredAccess, dwShareMode,
                        lpSecurityAttributes, dwCreationDisposition,
                        dwFlagsAndAttributes, hTemplateFile
                    );
                }
            };

            // Determine the filesystem operation from the creation disposition
            let op = classify_create_file_op(dwCreationDisposition);

            // Read the original path for supervisor check
            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, op) {
                    // Denied by supervisor -- set ERROR_ACCESS_DENIED and return
                    // INVALID_HANDLE_VALUE
                    windows_sys::Win32::Foundation::SetLastError(5); // ERROR_ACCESS_DENIED
                    return -1isize as HANDLE; // INVALID_HANDLE_VALUE
                }
            }

            let rewritten = path_rewrite::rewrite_wide_path(rewriter, lpFileName);

            let (result, original_str, overlay_str) = if let Some(ref new_path) = rewritten {
                let original = path_rewrite::wide_ptr_to_string(lpFileName)
                    .unwrap_or_default();
                let overlay = String::from_utf16_lossy(&new_path[..new_path.len() - 1]);

                let _bypass = RewriteBypass::enter();
                let handle = stackable_hooks::call_next!(
                    new_path.as_ptr(), dwDesiredAccess, dwShareMode,
                    lpSecurityAttributes, dwCreationDisposition,
                    dwFlagsAndAttributes, hTemplateFile
                );
                (handle, original, overlay)
            } else {
                let handle = stackable_hooks::call_next!(
                    lpFileName, dwDesiredAccess, dwShareMode,
                    lpSecurityAttributes, dwCreationDisposition,
                    dwFlagsAndAttributes, hTemplateFile
                );
                return handle;
            };

            // Track handle mapping for reverse translation
            // INVALID_HANDLE_VALUE is -1 as isize
            if result as isize != -1 {
                handle_map::insert(result as usize, PathInfo {
                    original_path: original_str,
                    overlay_path: overlay_str,
                });
            }

            result
        }
    }

    /// Classify a CreateFile call into an FsOperation based on creation disposition.
    fn classify_create_file_op(disposition: FILE_CREATION_DISPOSITION) -> FsOperation {
        // CREATE_ALWAYS = 2, CREATE_NEW = 1, OPEN_ALWAYS = 4
        // OPEN_EXISTING = 3, TRUNCATE_EXISTING = 5
        match disposition {
            1 | 2 | 4 => FsOperation::Create,
            _ => FsOperation::Open,
        }
    }

    // ── CreateFile2 ──────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn CreateFile2(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: FILE_SHARE_MODE,
            dwCreationDisposition: FILE_CREATION_DISPOSITION,
            pCreateExParams: *const c_void
        ) -> HANDLE => sandbox_CreateFile2 {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        lpFileName, dwDesiredAccess, dwShareMode,
                        dwCreationDisposition, pCreateExParams
                    );
                }
            };

            let op = classify_create_file_op(dwCreationDisposition);

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, op) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return -1isize as HANDLE;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let original = path_rewrite::wide_ptr_to_string(lpFileName)
                    .unwrap_or_default();
                let overlay = String::from_utf16_lossy(&new_path[..new_path.len() - 1]);

                let _bypass = RewriteBypass::enter();
                let handle = stackable_hooks::call_next!(
                    new_path.as_ptr(), dwDesiredAccess, dwShareMode,
                    dwCreationDisposition, pCreateExParams
                );

                if handle as isize != -1 {
                    handle_map::insert(handle as usize, PathInfo {
                        original_path: original,
                        overlay_path: overlay,
                    });
                }

                return handle;
            }

            stackable_hooks::call_next!(
                lpFileName, dwDesiredAccess, dwShareMode,
                dwCreationDisposition, pCreateExParams
            )
        }
    }

    // ── FindFirstFileExW ─────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn FindFirstFileExW(
            lpFileName: *const u16,
            fInfoLevelId: u32,
            lpFindFileData: *mut c_void,
            fSearchOp: u32,
            lpSearchFilter: *const c_void,
            dwAdditionalFlags: u32
        ) -> HANDLE => sandbox_FindFirstFileExW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        lpFileName, fInfoLevelId, lpFindFileData,
                        fSearchOp, lpSearchFilter, dwAdditionalFlags
                    );
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, FsOperation::Enumerate) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return -1isize as HANDLE;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(
                    new_path.as_ptr(), fInfoLevelId, lpFindFileData,
                    fSearchOp, lpSearchFilter, dwAdditionalFlags
                );
            }

            stackable_hooks::call_next!(
                lpFileName, fInfoLevelId, lpFindFileData,
                fSearchOp, lpSearchFilter, dwAdditionalFlags
            )
        }
    }

    // ── FindFirstFileW ───────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn FindFirstFileW(
            lpFileName: *const u16,
            lpFindFileData: *mut c_void
        ) -> HANDLE => sandbox_FindFirstFileW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(lpFileName, lpFindFileData);
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, FsOperation::Enumerate) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return -1isize as HANDLE;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(new_path.as_ptr(), lpFindFileData);
            }

            stackable_hooks::call_next!(lpFileName, lpFindFileData)
        }
    }

    // ── GetFileAttributesExW ─────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn GetFileAttributesExW(
            lpFileName: *const u16,
            fInfoLevelId: u32,
            lpFileInformation: *mut c_void
        ) -> i32 => sandbox_GetFileAttributesExW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        lpFileName, fInfoLevelId, lpFileInformation
                    );
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, FsOperation::Metadata) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 0; // FALSE = failure
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(
                    new_path.as_ptr(), fInfoLevelId, lpFileInformation
                );
            }

            stackable_hooks::call_next!(lpFileName, fInfoLevelId, lpFileInformation)
        }
    }

    // ── GetFileAttributesW ───────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn GetFileAttributesW(
            lpFileName: *const u16
        ) -> u32 => sandbox_GetFileAttributesW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(lpFileName);
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, FsOperation::Metadata) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return u32::MAX; // INVALID_FILE_ATTRIBUTES
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(new_path.as_ptr());
            }

            stackable_hooks::call_next!(lpFileName)
        }
    }

    // ── SetFileAttributesW ───────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn SetFileAttributesW(
            lpFileName: *const u16,
            dwFileAttributes: u32
        ) -> i32 => sandbox_SetFileAttributesW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(lpFileName, dwFileAttributes);
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, FsOperation::Metadata) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 0;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(new_path.as_ptr(), dwFileAttributes);
            }

            stackable_hooks::call_next!(lpFileName, dwFileAttributes)
        }
    }

    // ── MoveFileExW ──────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn MoveFileExW(
            lpExistingFileName: *const u16,
            lpNewFileName: *const u16,
            dwFlags: u32
        ) -> i32 => sandbox_MoveFileExW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        lpExistingFileName, lpNewFileName, dwFlags
                    );
                }
            };

            // Check access for both source and destination
            if let Some(src_path) = path_rewrite::wide_ptr_to_string(lpExistingFileName) {
                if !check_access(&src_path, FsOperation::Rename) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 0;
                }
            }
            if let Some(dst_path) = path_rewrite::wide_ptr_to_string(lpNewFileName) {
                if !check_access(&dst_path, FsOperation::Create) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 0;
                }
            }

            let src = path_rewrite::rewrite_wide_path(rewriter, lpExistingFileName);
            let dst = path_rewrite::rewrite_wide_path(rewriter, lpNewFileName);

            let src_ptr = src.as_ref().map_or(lpExistingFileName, |p| p.as_ptr());
            let dst_ptr = dst.as_ref().map_or(lpNewFileName, |p| p.as_ptr());

            if src.is_some() || dst.is_some() {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(src_ptr, dst_ptr, dwFlags);
            }

            stackable_hooks::call_next!(lpExistingFileName, lpNewFileName, dwFlags)
        }
    }

    // ── DeleteFileW ──────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn DeleteFileW(
            lpFileName: *const u16
        ) -> i32 => sandbox_DeleteFileW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(lpFileName);
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpFileName) {
                if !check_access(&path_str, FsOperation::Delete) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 0;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(new_path.as_ptr());
            }

            stackable_hooks::call_next!(lpFileName)
        }
    }

    // ── RemoveDirectoryW ─────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn RemoveDirectoryW(
            lpPathName: *const u16
        ) -> i32 => sandbox_RemoveDirectoryW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(lpPathName);
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpPathName) {
                if !check_access(&path_str, FsOperation::Delete) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 0;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpPathName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(new_path.as_ptr());
            }

            stackable_hooks::call_next!(lpPathName)
        }
    }

    // ── CreateDirectoryW ─────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn CreateDirectoryW(
            lpPathName: *const u16,
            lpSecurityAttributes: *const SECURITY_ATTRIBUTES
        ) -> i32 => sandbox_CreateDirectoryW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(lpPathName, lpSecurityAttributes);
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpPathName) {
                if !check_access(&path_str, FsOperation::Create) {
                    windows_sys::Win32::Foundation::SetLastError(5);
                    return 0;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpPathName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(
                    new_path.as_ptr(), lpSecurityAttributes
                );
            }

            stackable_hooks::call_next!(lpPathName, lpSecurityAttributes)
        }
    }

    // ── SetCurrentDirectoryW ─────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn SetCurrentDirectoryW(
            lpPathName: *const u16
        ) -> i32 => sandbox_SetCurrentDirectoryW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(lpPathName);
                }
            };

            if let Some(path_str) = path_rewrite::wide_ptr_to_string(lpPathName) {
                if !check_access(&path_str, FsOperation::Open) {
                    windows_sys::Win32::Foundation::SetLastError(5); // ERROR_ACCESS_DENIED
                    return 0;
                }
            }

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpPathName) {
                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(new_path.as_ptr());
            }

            stackable_hooks::call_next!(lpPathName)
        }
    }

    // ── GetCurrentDirectoryW ─────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn GetCurrentDirectoryW(
            nBufferLength: u32,
            lpBuffer: *mut u16
        ) -> u32 => sandbox_GetCurrentDirectoryW {
            let result = stackable_hooks::call_next!(nBufferLength, lpBuffer);

            if result == 0 || lpBuffer.is_null() || result > nBufferLength {
                return result;
            }

            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => return result,
            };

            // Reverse-translate the returned path from overlay to host
            if let Some(reversed) = path_rewrite::reverse_wide_path(rewriter, lpBuffer) {
                let needed = reversed.len() - 1; // exclude null terminator
                if needed as u32 <= nBufferLength {
                    std::ptr::copy_nonoverlapping(
                        reversed.as_ptr(),
                        lpBuffer,
                        reversed.len(),
                    );
                    return needed as u32;
                }
                // Buffer too small — return required size
                return needed as u32 + 1;
            }

            result
        }
    }

    // ── GetFullPathNameW ─────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn GetFullPathNameW(
            lpFileName: *const u16,
            nBufferLength: u32,
            lpBuffer: *mut u16,
            lpFilePart: *mut *mut u16
        ) -> u32 => sandbox_GetFullPathNameW {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        lpFileName, nBufferLength, lpBuffer, lpFilePart
                    );
                }
            };

            if let Some(ref new_path) = path_rewrite::rewrite_wide_path(rewriter, lpFileName) {
                let _bypass = RewriteBypass::enter();
                let result = stackable_hooks::call_next!(
                    new_path.as_ptr(), nBufferLength, lpBuffer, lpFilePart
                );

                // Reverse-translate the result if it succeeded
                if result > 0 && result <= nBufferLength && !lpBuffer.is_null() {
                    if let Some(reversed) = path_rewrite::reverse_wide_path(rewriter, lpBuffer) {
                        let needed = reversed.len() - 1;
                        if needed as u32 <= nBufferLength {
                            std::ptr::copy_nonoverlapping(
                                reversed.as_ptr(),
                                lpBuffer,
                                reversed.len(),
                            );
                            return needed as u32;
                        }
                        return needed as u32 + 1;
                    }
                }

                return result;
            }

            stackable_hooks::call_next!(
                lpFileName, nBufferLength, lpBuffer, lpFilePart
            )
        }
    }

    // ── GetFinalPathNameByHandleW ────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn GetFinalPathNameByHandleW(
            hFile: HANDLE,
            lpszFilePath: *mut u16,
            cchFilePath: u32,
            dwFlags: u32
        ) -> u32 => sandbox_GetFinalPathNameByHandleW {
            let result = stackable_hooks::call_next!(
                hFile, lpszFilePath, cchFilePath, dwFlags
            );

            if result == 0 || lpszFilePath.is_null() || result > cchFilePath {
                return result;
            }

            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => return result,
            };

            // Reverse-translate overlay paths to host paths
            if let Some(reversed) = path_rewrite::reverse_wide_path(rewriter, lpszFilePath) {
                let needed = reversed.len() - 1;
                if needed as u32 <= cchFilePath {
                    std::ptr::copy_nonoverlapping(
                        reversed.as_ptr(),
                        lpszFilePath,
                        reversed.len(),
                    );
                    return needed as u32;
                }
                return needed as u32 + 1;
            }

            result
        }
    }

    // ── SetFileInformationByHandle ───────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn SetFileInformationByHandle(
            hFile: HANDLE,
            FileInformationClass: u32,
            lpFileInformation: *const c_void,
            dwBufferSize: u32
        ) -> i32 => sandbox_SetFileInformationByHandle {
            // FileRenameInfo = 3, FileRenameInfoEx = 22
            // These contain embedded file path that needs translation
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        hFile, FileInformationClass, lpFileInformation, dwBufferSize
                    );
                }
            };

            // Only intercept rename operations (class 3 = FileRenameInfo)
            if FileInformationClass == 3 && !lpFileInformation.is_null() {
                // FILE_RENAME_INFO layout:
                //   BOOLEAN ReplaceIfExists (4 bytes with padding)
                //   HANDLE  RootDirectory   (pointer-sized)
                //   ULONG   FileNameLength  (4 bytes, in bytes)
                //   WCHAR   FileName[1]     (variable length)
                let ptr = lpFileInformation as *const u8;
                let name_offset = 4 + std::mem::size_of::<usize>() + 4;
                let name_len_offset = 4 + std::mem::size_of::<usize>();

                if dwBufferSize as usize >= name_offset + 2 {
                    let name_len_bytes = *(ptr.add(name_len_offset) as *const u32);
                    let name_len_chars = name_len_bytes as usize / 2;
                    let name_ptr = ptr.add(name_offset) as *const u16;

                    if name_len_chars > 0 {
                        let name_slice = std::slice::from_raw_parts(name_ptr, name_len_chars);
                        let name_str = String::from_utf16_lossy(name_slice);

                        // Check supervisor access for rename target
                        if !check_access(&name_str, FsOperation::Rename) {
                            windows_sys::Win32::Foundation::SetLastError(5);
                            return 0;
                        }

                        if let Some(rewritten) = rewriter.rewrite_path(&name_str) {
                            // Build a new FILE_RENAME_INFO with the rewritten path
                            let rewritten_wide: Vec<u16> = rewritten.encode_utf16().collect();
                            let new_name_len_bytes = (rewritten_wide.len() * 2) as u32;
                            let new_buf_size = name_offset + rewritten_wide.len() * 2;
                            let mut new_buf = vec![0u8; new_buf_size];

                            // Copy header (ReplaceIfExists + RootDirectory)
                            std::ptr::copy_nonoverlapping(
                                ptr,
                                new_buf.as_mut_ptr(),
                                name_len_offset,
                            );
                            // Write new FileNameLength
                            *(new_buf.as_mut_ptr().add(name_len_offset) as *mut u32) =
                                new_name_len_bytes;
                            // Write new FileName
                            std::ptr::copy_nonoverlapping(
                                rewritten_wide.as_ptr() as *const u8,
                                new_buf.as_mut_ptr().add(name_offset),
                                rewritten_wide.len() * 2,
                            );

                            let _bypass = RewriteBypass::enter();
                            return stackable_hooks::call_next!(
                                hFile,
                                FileInformationClass,
                                new_buf.as_ptr() as *const c_void,
                                new_buf_size as u32
                            );
                        }
                    }
                }
            }

            stackable_hooks::call_next!(
                hFile, FileInformationClass, lpFileInformation, dwBufferSize
            )
        }
    }

    // ── NtCreateFile ─────────────────────────────────────────────────────

    // OBJECT_ATTRIBUTES layout for NT API
    #[repr(C)]
    #[allow(non_camel_case_types)]
    struct UNICODE_STRING {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    #[allow(non_camel_case_types)]
    struct OBJECT_ATTRIBUTES {
        length: u32,
        root_directory: HANDLE,
        object_name: *mut UNICODE_STRING,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    stackable_hooks::hook! {
        unsafe fn NtCreateFile(
            FileHandle: *mut HANDLE,
            DesiredAccess: u32,
            ObjectAttributes: *mut c_void,
            IoStatusBlock: *mut c_void,
            AllocationSize: *const i64,
            FileAttributes: u32,
            ShareAccess: u32,
            CreateDisposition: u32,
            CreateOptions: u32,
            EaBuffer: *mut c_void,
            EaLength: u32
        ) -> i32 => sandbox_NtCreateFile {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        FileHandle, DesiredAccess, ObjectAttributes,
                        IoStatusBlock, AllocationSize, FileAttributes,
                        ShareAccess, CreateDisposition, CreateOptions,
                        EaBuffer, EaLength
                    );
                }
            };

            // Only rewrite if we have an ObjectName and no RootDirectory
            let oa = ObjectAttributes as *mut OBJECT_ATTRIBUTES;
            if oa.is_null() || (*oa).object_name.is_null() {
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, AllocationSize, FileAttributes,
                    ShareAccess, CreateDisposition, CreateOptions,
                    EaBuffer, EaLength
                );
            }

            // Only rewrite absolute paths (no RootDirectory handle)
            if !(*oa).root_directory.is_null() {
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, AllocationSize, FileAttributes,
                    ShareAccess, CreateDisposition, CreateOptions,
                    EaBuffer, EaLength
                );
            }

            let us = (*oa).object_name;
            let len_chars = (*us).length as usize / 2;
            if len_chars == 0 || (*us).buffer.is_null() {
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, AllocationSize, FileAttributes,
                    ShareAccess, CreateDisposition, CreateOptions,
                    EaBuffer, EaLength
                );
            }

            let name_slice = std::slice::from_raw_parts((*us).buffer, len_chars);
            let name_str = String::from_utf16_lossy(name_slice);

            // Check supervisor access for NT paths
            let op = if CreateDisposition <= 2 {
                FsOperation::Create
            } else {
                FsOperation::Open
            };
            if !check_access(&name_str, op) {
                // STATUS_ACCESS_DENIED = 0xC0000022
                return 0xC0000022u32 as i32;
            }

            if let Some(rewritten) = rewriter.rewrite_path(&name_str) {
                let mut rewritten_wide: Vec<u16> = rewritten.encode_utf16().collect();

                let mut new_us = UNICODE_STRING {
                    length: (rewritten_wide.len() * 2) as u16,
                    maximum_length: (rewritten_wide.len() * 2) as u16,
                    buffer: rewritten_wide.as_mut_ptr(),
                };

                let mut new_oa = OBJECT_ATTRIBUTES {
                    length: (*oa).length,
                    root_directory: (*oa).root_directory,
                    object_name: &mut new_us,
                    attributes: (*oa).attributes,
                    security_descriptor: (*oa).security_descriptor,
                    security_quality_of_service: (*oa).security_quality_of_service,
                };

                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess,
                    &mut new_oa as *mut _ as *mut c_void,
                    IoStatusBlock, AllocationSize, FileAttributes,
                    ShareAccess, CreateDisposition, CreateOptions,
                    EaBuffer, EaLength
                );
            }

            stackable_hooks::call_next!(
                FileHandle, DesiredAccess, ObjectAttributes,
                IoStatusBlock, AllocationSize, FileAttributes,
                ShareAccess, CreateDisposition, CreateOptions,
                EaBuffer, EaLength
            )
        }
    }

    // ── NtOpenFile ───────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn NtOpenFile(
            FileHandle: *mut HANDLE,
            DesiredAccess: u32,
            ObjectAttributes: *mut c_void,
            IoStatusBlock: *mut c_void,
            ShareAccess: u32,
            OpenOptions: u32
        ) -> i32 => sandbox_NtOpenFile {
            let rewriter = match get_rewriter() {
                Some(r) => r,
                None => {
                    return stackable_hooks::call_next!(
                        FileHandle, DesiredAccess, ObjectAttributes,
                        IoStatusBlock, ShareAccess, OpenOptions
                    );
                }
            };

            let oa = ObjectAttributes as *mut OBJECT_ATTRIBUTES;
            if oa.is_null() || (*oa).object_name.is_null() || !(*oa).root_directory.is_null() {
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, ShareAccess, OpenOptions
                );
            }

            let us = (*oa).object_name;
            let len_chars = (*us).length as usize / 2;
            if len_chars == 0 || (*us).buffer.is_null() {
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess, ObjectAttributes,
                    IoStatusBlock, ShareAccess, OpenOptions
                );
            }

            let name_slice = std::slice::from_raw_parts((*us).buffer, len_chars);
            let name_str = String::from_utf16_lossy(name_slice);

            // Check supervisor access for NtOpenFile
            if !check_access(&name_str, FsOperation::Open) {
                return 0xC0000022u32 as i32; // STATUS_ACCESS_DENIED
            }

            if let Some(rewritten) = rewriter.rewrite_path(&name_str) {
                let mut rewritten_wide: Vec<u16> = rewritten.encode_utf16().collect();

                let mut new_us = UNICODE_STRING {
                    length: (rewritten_wide.len() * 2) as u16,
                    maximum_length: (rewritten_wide.len() * 2) as u16,
                    buffer: rewritten_wide.as_mut_ptr(),
                };

                let mut new_oa = OBJECT_ATTRIBUTES {
                    length: (*oa).length,
                    root_directory: (*oa).root_directory,
                    object_name: &mut new_us,
                    attributes: (*oa).attributes,
                    security_descriptor: (*oa).security_descriptor,
                    security_quality_of_service: (*oa).security_quality_of_service,
                };

                let _bypass = RewriteBypass::enter();
                return stackable_hooks::call_next!(
                    FileHandle, DesiredAccess,
                    &mut new_oa as *mut _ as *mut c_void,
                    IoStatusBlock, ShareAccess, OpenOptions
                );
            }

            stackable_hooks::call_next!(
                FileHandle, DesiredAccess, ObjectAttributes,
                IoStatusBlock, ShareAccess, OpenOptions
            )
        }
    }
}
