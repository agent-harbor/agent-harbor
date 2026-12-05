// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah_msi_guard.dll`: the Agent Harbor MSI's package guard
//! (specs/Packaging.md, "Windows Updates": "The package refuses installs,
//! upgrades and repairs on every route" and "Uninstall proceeds while Agent
//! Harbor runs, kills nothing, and says so").
//!
//! Two exports, both `extern "system"` and `#[no_mangle]`, so the names
//! stay undecorated on x64 and arm64 without a `.def` file:
//!
//! - `AhGuardPrepare` — an immediate custom action, sequenced after
//!   `CostFinalize` (so `APPLICATIONFOLDER` is resolved) and before the
//!   deferred one. It reads `REMOVE`, `UPGRADINGPRODUCTCODE`,
//!   `APPLICATIONFOLDER`, `WIX_UPGRADE_DETECTED`, `ProductCode` and
//!   `Installed`, decides the mode, collects the directories to watch
//!   (`APPLICATIONFOLDER`, each upgraded product's `InstallLocation`, and the
//!   installed product's own) and sets the property `AhRefuseWhileRunning`,
//!   which Windows Installer hands to the deferred action as its
//!   `CustomActionData`.
//! - `AhRefuseWhileRunning` — the deferred, no-impersonation action (it runs
//!   as LocalSystem, so it sees every session's processes), after
//!   `InstallInitialize` and before `RemoveExistingProducts`. It lists the
//!   processes whose image lies under a watched directory, by a process
//!   snapshot only: Microsoft says custom actions must not use Restart
//!   Manager. It logs each one with the `AhRefuseWhileRunning:` marker and
//!   then refuses (an error message and 1603) or, on a final uninstall,
//!   warns with OK and Cancel (Cancel is 1602; OK, or no user interface,
//!   continues).
//!
//! It never stops, closes or kills a process. An internal error fails
//! closed (1603) when refusing and continues when warning, so the guard can
//! never block an uninstall.
//! <https://learn.microsoft.com/windows/win32/msi/obtaining-context-information-for-deferred-execution-custom-actions>
//! <https://learn.microsoft.com/windows/win32/api/msiquery/nf-msiquery-msiprocessmessage>
//! <https://learn.microsoft.com/windows/win32/rstmgr/using-restart-manager-with-a-primary-installer>

#[cfg(windows)]
mod imp {
    use ah_windows_updater::guard::{
        DEFERRED_ACTION_NAME, ERROR_INSTALL_FAILURE, ERROR_SUCCESS, GuardAction, GuardData,
        GuardMode, collect_dirs, guard_action, guard_mode, internal_error_code, log_line,
        parse_guard_data, process_log_line, serialize_guard_data, split_product_codes,
        warn_response_code,
    };
    use ah_windows_updater::win::msi::{MsiHandle, product_install_location};
    use ah_windows_updater::win::procs::processes_under;
    use ah_windows_updater::win::util::{from_wide, wide};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS as WIN32_SUCCESS};
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
        INSTALLMESSAGE, INSTALLMESSAGE_ERROR, INSTALLMESSAGE_INFO, INSTALLMESSAGE_USER, MSIHANDLE,
        MsiCreateRecord, MsiGetPropertyW, MsiProcessMessage, MsiRecordSetStringW, MsiSetPropertyW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONERROR, MB_ICONWARNING, MB_OK, MB_OKCANCEL,
    };

    /// A property's value; an unset property is empty.
    fn property(h: MSIHANDLE, name: &str) -> Result<String, String> {
        let n = wide(name);
        let mut buf = vec![0u16; 512];
        for _ in 0..3 {
            let mut len = buf.len() as u32;
            // SAFETY: the session handle Windows Installer gave us; `buf`
            // holds `len` units.
            let rc = unsafe { MsiGetPropertyW(h, n.as_ptr(), buf.as_mut_ptr(), &mut len) };
            match rc {
                WIN32_SUCCESS => return Ok(from_wide(&buf[..(len as usize).min(buf.len())])),
                ERROR_MORE_DATA => buf = vec![0u16; len as usize + 1],
                other => {
                    return Err(format!(
                        "the property {name} cannot be read (error {other})"
                    ));
                }
            }
        }
        Err(format!("the property {name} cannot be read"))
    }

    fn set_property(h: MSIHANDLE, name: &str, value: &str) -> Result<(), String> {
        let (n, v) = (wide(name), wide(value));
        // SAFETY: the session handle and valid strings.
        let rc = unsafe { MsiSetPropertyW(h, n.as_ptr(), v.as_ptr()) };
        if rc == WIN32_SUCCESS {
            Ok(())
        } else {
            Err(format!("the property {name} cannot be set (error {rc})"))
        }
    }

    /// Sends a message whose text is taken literally: the template is
    /// `[1]` and the text is field 1, so brackets in a path are not
    /// formatted. Returns `MsiProcessMessage`'s result (-1 on error).
    fn message(h: MSIHANDLE, kind: INSTALLMESSAGE, text: &str) -> i32 {
        // SAFETY: plain call; 0 means failure.
        let rec = unsafe { MsiCreateRecord(1) };
        if rec == 0 {
            return -1;
        }
        let rec = MsiHandle(rec);
        let (template, value) = (wide("[1]"), wide(text));
        // SAFETY: an open record and valid strings.
        unsafe {
            MsiRecordSetStringW(rec.0, 0, template.as_ptr());
            MsiRecordSetStringW(rec.0, 1, value.as_ptr());
        }
        // SAFETY: the session handle and an open record.
        unsafe { MsiProcessMessage(h, kind, rec.0) }
    }

    /// A line in the Windows Installer log, with the marker.
    fn log(h: MSIHANDLE, text: &str) {
        message(h, INSTALLMESSAGE_INFO, &log_line(text));
    }

    fn prepare(h: MSIHANDLE, mode: GuardMode) -> Result<String, String> {
        let mut candidates = vec![property(h, "APPLICATIONFOLDER")?];
        for code in split_product_codes(&property(h, "WIX_UPGRADE_DETECTED")?) {
            if let Some(location) = product_install_location(&code) {
                candidates.push(location);
            }
        }
        if !property(h, "Installed")?.trim().is_empty() {
            if let Some(location) = product_install_location(&property(h, "ProductCode")?) {
                candidates.push(location);
            }
        }
        let dirs = collect_dirs(candidates);
        if dirs.is_empty() && mode == GuardMode::Refuse {
            return Err("no installation directory is known".to_string());
        }
        for d in &dirs {
            log(h, &format!("watching {d} ({mode:?})"));
        }
        serialize_guard_data(&GuardData { mode, dirs })
    }

    /// The immediate action: decides the mode and hands the directories to
    /// the deferred action.
    #[no_mangle]
    pub extern "system" fn AhGuardPrepare(h: MSIHANDLE) -> u32 {
        catch_unwind(AssertUnwindSafe(|| {
            let mode = match (property(h, "REMOVE"), property(h, "UPGRADINGPRODUCTCODE")) {
                (Ok(remove), Ok(upgrading)) => guard_mode(&remove, &upgrading),
                (Err(e), _) | (_, Err(e)) => {
                    log(h, &e);
                    return ERROR_INSTALL_FAILURE;
                }
            };
            match prepare(h, mode).and_then(|data| set_property(h, DEFERRED_ACTION_NAME, &data)) {
                Ok(()) => ERROR_SUCCESS,
                Err(e) => {
                    log(h, &format!("cannot prepare the check: {e}"));
                    internal_error_code(Some(mode))
                }
            }
        }))
        .unwrap_or(ERROR_INSTALL_FAILURE)
    }

    fn refuse_while_running(h: MSIHANDLE) -> u32 {
        let data = match property(h, "CustomActionData").and_then(|t| parse_guard_data(&t)) {
            Ok(d) => d,
            Err(e) => {
                log(h, &format!("cannot run the check: {e}"));
                return internal_error_code(None);
            }
        };
        let running = match processes_under(&data.dirs) {
            Ok(r) => r,
            Err(e) => {
                log(h, &format!("cannot list the processes: {e}"));
                return internal_error_code(Some(data.mode));
            }
        };
        for p in &running {
            message(h, INSTALLMESSAGE_INFO, &process_log_line(p.pid, &p.image));
        }
        let images: Vec<String> = running.into_iter().map(|p| p.image).collect();
        match guard_action(data.mode, &images) {
            GuardAction::Proceed => ERROR_SUCCESS,
            GuardAction::Refuse(text) => {
                log(h, &text);
                message(
                    h,
                    INSTALLMESSAGE_ERROR | (MB_OK | MB_ICONERROR) as i32,
                    &text,
                );
                ERROR_INSTALL_FAILURE
            }
            GuardAction::Warn(text) => {
                log(h, &text);
                let answer = message(
                    h,
                    INSTALLMESSAGE_USER | (MB_OKCANCEL | MB_ICONWARNING) as i32,
                    &text,
                );
                let code = warn_response_code(answer);
                log(
                    h,
                    if code == ERROR_SUCCESS {
                        "continuing"
                    } else {
                        "cancelled by the user"
                    },
                );
                code
            }
        }
    }

    /// The deferred action: refuses or warns while Agent Harbor runs.
    #[no_mangle]
    pub extern "system" fn AhRefuseWhileRunning(h: MSIHANDLE) -> u32 {
        catch_unwind(AssertUnwindSafe(|| refuse_while_running(h))).unwrap_or(ERROR_INSTALL_FAILURE)
    }
}

#[cfg(windows)]
pub use imp::{AhGuardPrepare, AhRefuseWhileRunning};

/// The exported entry points' names, as the WiX project's `CustomAction`
/// elements name them (`DllEntry`).
pub const EXPORTS: [&str; 2] = ["AhGuardPrepare", "AhRefuseWhileRunning"];

#[cfg(test)]
mod tests {
    #[test]
    fn the_exports_are_undecorated_no_mangle_functions() {
        let src = include_str!("lib.rs");
        for name in super::EXPORTS {
            assert!(
                src.contains(&format!(
                    "#[no_mangle]\n    pub extern \"system\" fn {name}(h: MSIHANDLE) -> u32"
                )),
                "{name}"
            );
        }
    }
}
