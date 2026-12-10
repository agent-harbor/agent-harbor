// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Restart Manager, for detection only: which processes have the
//! installation directory's `.exe`, `.dll` and `.node` files in use. It also
//! sees processes of other sessions that the image-path query cannot open
//! (bpp-windows-updater-question.md §3.4 step 6).
//!
//! The helper only registers files and reads the list. It never asks Restart
//! Manager to shut anything down. The package guard does not use Restart
//! Manager at all: Microsoft says custom actions should not.
//! <https://learn.microsoft.com/windows/win32/rstmgr/using-restart-manager-with-a-primary-installer>
//! <https://learn.microsoft.com/windows/win32/api/restartmanager/nf-restartmanager-rmgetlist>

use super::procs::RunningProcess;
use super::util::{from_wide, wide, win32_error};
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};

/// The files whose use shows a running Agent Harbor program.
fn is_watched_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".dll") || lower.ends_with(".node")
}

/// The `.exe`, `.dll` and `.node` files under `dir`, not following links or
/// junctions.
fn watched_files(dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let path = e.path();
        if ft.is_dir() {
            watched_files(&path, out);
        } else if is_watched_file(&e.file_name().to_string_lossy()) {
            out.push(path.to_string_lossy().into_owned());
        }
    }
}

struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a session this value started.
        unsafe { RmEndSession(self.0) };
    }
}

/// The processes Restart Manager reports as using the directory's program
/// files.
pub fn processes_using(dir: &str) -> Result<Vec<RunningProcess>, String> {
    let mut files = Vec::new();
    watched_files(Path::new(dir), &mut files);
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let mut handle = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: the key buffer holds CCH_RM_SESSION_KEY + 1 units.
    let rc = unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) };
    if rc != ERROR_SUCCESS {
        return Err(win32_error("Restart Manager cannot be started", rc));
    }
    let session = Session(handle);
    for chunk in files.chunks(512) {
        let wides: Vec<Vec<u16>> = chunk.iter().map(|f| wide(f)).collect();
        let ptrs: Vec<*const u16> = wides.iter().map(|w| w.as_ptr()).collect();
        // SAFETY: `ptrs` points at NUL-terminated strings that outlive the call.
        let rc = unsafe {
            RmRegisterResources(
                session.0,
                ptrs.len() as u32,
                ptrs.as_ptr(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(win32_error(
                "Restart Manager cannot watch the installation",
                rc,
            ));
        }
    }
    let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
    for _ in 0..5 {
        let mut needed = 0u32;
        let mut count = infos.len() as u32;
        let mut reasons = 0u32;
        // SAFETY: `infos` holds `count` entries.
        let rc = unsafe {
            RmGetList(
                session.0,
                &mut needed,
                &mut count,
                if infos.is_empty() {
                    std::ptr::null_mut()
                } else {
                    infos.as_mut_ptr()
                },
                &mut reasons,
            )
        };
        match rc {
            ERROR_SUCCESS => {
                infos.truncate(count as usize);
                return Ok(infos
                    .iter()
                    .map(|i| RunningProcess {
                        pid: i.Process.dwProcessId,
                        image: from_wide(&i.strAppName),
                    })
                    .collect());
            }
            ERROR_MORE_DATA => infos = vec![RM_PROCESS_INFO::default(); needed as usize + 4],
            other => {
                return Err(win32_error(
                    "Restart Manager cannot list the processes",
                    other,
                ));
            }
        }
    }
    Err("Restart Manager's process list keeps changing".to_string())
}
