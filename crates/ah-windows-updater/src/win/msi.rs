// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows Installer: the installed Agent Harbor products, and the two
//! properties read from a downloaded package.
//! <https://learn.microsoft.com/windows/win32/api/msi/nf-msi-msienumrelatedproductsw>
//! <https://learn.microsoft.com/windows/win32/api/msi/nf-msi-msigetproductinfoexw>

use super::util::{from_wide, wide, win32_error};
use crate::constants::UPGRADE_CODE;
use crate::decision::InstalledProduct;
use crate::msiexec::Scope;
use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows_sys::Win32::System::ApplicationInstallationAndServicing::{
    INSTALLPROPERTY_INSTALLLOCATION, INSTALLPROPERTY_VERSIONSTRING, MSIDBOPEN_READONLY, MSIHANDLE,
    MSIINSTALLCONTEXT, MSIINSTALLCONTEXT_MACHINE, MSIINSTALLCONTEXT_USERUNMANAGED, MsiCloseHandle,
    MsiDatabaseOpenViewW, MsiEnumRelatedProductsW, MsiGetProductInfoExW, MsiGetProductInfoW,
    MsiOpenDatabaseW, MsiRecordGetStringW, MsiViewExecute, MsiViewFetch,
};

/// An MSI handle, closed when dropped.
pub struct MsiHandle(pub MSIHANDLE);

impl Drop for MsiHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: an open handle owned by this value.
            unsafe { MsiCloseHandle(self.0) };
        }
    }
}

/// Calls a Windows Installer "string out" function twice when the first
/// buffer is too small. `call(buf, &mut len)` returns the Win32 result;
/// `len` is in characters, without the NUL.
fn read_msi_string(mut call: impl FnMut(*mut u16, &mut u32) -> u32) -> Result<String, u32> {
    let mut buf = vec![0u16; 260];
    for _ in 0..3 {
        let mut len = buf.len() as u32;
        match call(buf.as_mut_ptr(), &mut len) {
            ERROR_SUCCESS => return Ok(from_wide(&buf[..(len as usize).min(buf.len())])),
            ERROR_MORE_DATA => buf = vec![0u16; len as usize + 1],
            other => return Err(other),
        }
    }
    Err(ERROR_MORE_DATA)
}

fn product_info_ex(
    code: &[u16],
    context: MSIINSTALLCONTEXT,
    property: *const u16,
) -> Option<String> {
    read_msi_string(|buf, len| {
        // SAFETY: valid NUL-terminated strings; `buf` holds `*len` units.
        unsafe {
            MsiGetProductInfoExW(code.as_ptr(), std::ptr::null(), context, property, buf, len)
        }
    })
    .ok()
}

/// The `InstallLocation` of a product, in whichever context it is installed
/// (as a custom action sees it).
pub fn product_install_location(product_code: &str) -> Option<String> {
    let code = wide(product_code);
    read_msi_string(|buf, len| {
        // SAFETY: valid NUL-terminated strings; `buf` holds `*len` units.
        unsafe { MsiGetProductInfoW(code.as_ptr(), INSTALLPROPERTY_INSTALLLOCATION, buf, len) }
    })
    .ok()
}

/// Every product installed under Agent Harbor's UpgradeCode, per user (the
/// current user, unmanaged) and per machine, with its location and version.
pub fn installed_products() -> Vec<InstalledProduct> {
    let upgrade = wide(UPGRADE_CODE);
    let mut out = Vec::new();
    for index in 0u32.. {
        let mut buf = [0u16; 39];
        // SAFETY: the buffer holds a GUID string (38 characters and a NUL).
        let rc = unsafe { MsiEnumRelatedProductsW(upgrade.as_ptr(), 0, index, buf.as_mut_ptr()) };
        if rc != ERROR_SUCCESS {
            // ERROR_NO_MORE_ITEMS ends the list; any other error ends it too.
            break;
        }
        let product_code = from_wide(&buf);
        let code = wide(&product_code);
        for (context, scope) in [
            (MSIINSTALLCONTEXT_USERUNMANAGED, Scope::User),
            (MSIINSTALLCONTEXT_MACHINE, Scope::Machine),
        ] {
            let Some(version) = product_info_ex(&code, context, INSTALLPROPERTY_VERSIONSTRING)
            else {
                continue;
            };
            let location = product_info_ex(&code, context, INSTALLPROPERTY_INSTALLLOCATION)
                .unwrap_or_default();
            out.push(InstalledProduct {
                product_code: product_code.clone(),
                scope,
                location,
                version,
            });
        }
    }
    out
}

/// One value of a package's Property table, or `None` when absent.
fn property(db: &MsiHandle, name: &str) -> Result<Option<String>, String> {
    // Property names are identifiers we pass, never outside input.
    let query = wide(&format!(
        "SELECT `Value` FROM `Property` WHERE `Property` = '{name}'"
    ));
    let mut view: MSIHANDLE = 0;
    // SAFETY: an open database and a valid query string.
    let rc = unsafe { MsiDatabaseOpenViewW(db.0, query.as_ptr(), &mut view) };
    if rc != ERROR_SUCCESS {
        return Err(win32_error(
            "the package's Property table cannot be read",
            rc,
        ));
    }
    let view = MsiHandle(view);
    // SAFETY: an open view, no parameters.
    let rc = unsafe { MsiViewExecute(view.0, 0) };
    if rc != ERROR_SUCCESS {
        return Err(win32_error(
            "the package's Property table cannot be read",
            rc,
        ));
    }
    let mut record: MSIHANDLE = 0;
    // SAFETY: an executed view.
    let rc = unsafe { MsiViewFetch(view.0, &mut record) };
    if rc == ERROR_NO_MORE_ITEMS {
        return Ok(None);
    }
    if rc != ERROR_SUCCESS {
        return Err(win32_error(
            "the package's Property table cannot be read",
            rc,
        ));
    }
    let record = MsiHandle(record);
    read_msi_string(|buf, len| {
        // SAFETY: an open record; `buf` holds `*len` units.
        unsafe { MsiRecordGetStringW(record.0, 1, buf, len) }
    })
    .map(Some)
    .map_err(|rc| win32_error("the package's Property table cannot be read", rc))
}

/// The package's `UpgradeCode` and `ProductVersion`, read through
/// `MsiOpenDatabaseW` read-only.
pub fn package_identity(path: &str) -> Result<(String, String), String> {
    let p = wide(path);
    let mut db: MSIHANDLE = 0;
    // SAFETY: a valid path; MSIDBOPEN_READONLY opens without writing.
    let rc = unsafe { MsiOpenDatabaseW(p.as_ptr(), MSIDBOPEN_READONLY, &mut db) };
    if rc != ERROR_SUCCESS {
        return Err(win32_error(
            "The download is not a Windows Installer package. Nothing was installed. (MsiOpenDatabase",
            rc,
        ) + ")");
    }
    let db = MsiHandle(db);
    let upgrade = property(&db, "UpgradeCode")?.unwrap_or_default();
    let version = property(&db, "ProductVersion")?.unwrap_or_default();
    Ok((upgrade, version))
}
