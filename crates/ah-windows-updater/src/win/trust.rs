// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Authenticode facts of a file, as `Get-AuthenticodeSignature` reports
//! them: `WinVerifyTrust` (`WINTRUST_ACTION_GENERIC_VERIFY_V2`, no UI, no
//! revocation check, as PowerShell calls it) on an open handle, then the
//! signer certificate's subject, its EKU extension, and whether a timestamp
//! countersigner exists. `crate::verdict` decides.
//! <https://learn.microsoft.com/windows/win32/api/wintrust/nf-wintrust-winverifytrust>
//! <https://learn.microsoft.com/windows/win32/api/wintrust/nf-wintrust-wthelpergetprovsignerfromchain>

use super::util::{from_wide, wide};
use crate::verdict::{SignatureFacts, SignerFacts, win_verify_trust_status};
use std::ffi::CStr;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Cryptography::{
    CERT_CONTEXT, CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG, CERT_NAME_STR_REVERSE_FLAG,
    CERT_X500_NAME_STR, CTL_USAGE, CertGetEnhancedKeyUsage, CertNameToStrW, X509_ASN_ENCODING,
};
use windows_sys::Win32::Security::WinTrust::{
    CRYPT_PROVIDER_SGNR, WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_FILE_INFO,
    WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
};

/// The subject as .NET's `X509Certificate2.Subject` shows it: X.500 form,
/// most significant last (`CN=…, O=…, C=US`), with values quoted where
/// needed.
fn subject(cert: *const CERT_CONTEXT) -> String {
    // SAFETY: `cert` is the signer's certificate context, valid while the
    // WinVerifyTrust state is open.
    let info = unsafe { (*cert).pCertInfo };
    if info.is_null() {
        return String::new();
    }
    // SAFETY: `info` is the certificate's CERT_INFO.
    let name = unsafe { &(*info).Subject };
    let flags = CERT_X500_NAME_STR | CERT_NAME_STR_REVERSE_FLAG;
    // SAFETY: a size query (null buffer).
    let n = unsafe { CertNameToStrW(X509_ASN_ENCODING, name, flags, std::ptr::null_mut(), 0) };
    if n <= 1 {
        return String::new();
    }
    let mut buf = vec![0u16; n as usize];
    // SAFETY: the buffer holds `n` units.
    unsafe { CertNameToStrW(X509_ASN_ENCODING, name, flags, buf.as_mut_ptr(), n) };
    from_wide(&buf)
}

/// The OIDs of the certificate's EKU extension only (install.ps1's
/// `Get-AhCertificateEkus` reads the extension, not extended properties).
fn ekus(cert: *const CERT_CONTEXT) -> Vec<String> {
    let mut size: u32 = 0;
    // SAFETY: a size query.
    let ok = unsafe {
        CertGetEnhancedKeyUsage(
            cert,
            CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG,
            std::ptr::null_mut(),
            &mut size,
        )
    };
    if ok == 0 || size == 0 {
        return Vec::new();
    }
    // u64 storage keeps the CTL_USAGE header aligned.
    let mut storage = vec![0u64; (size as usize).div_ceil(8)];
    let usage = storage.as_mut_ptr().cast::<CTL_USAGE>();
    // SAFETY: the buffer holds `size` bytes.
    let ok = unsafe {
        CertGetEnhancedKeyUsage(cert, CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG, usage, &mut size)
    };
    if ok == 0 {
        return Vec::new();
    }
    // SAFETY: CertGetEnhancedKeyUsage filled a CTL_USAGE whose array points
    // into the same buffer.
    let usage = unsafe { &*usage };
    (0..usage.cUsageIdentifier as usize)
        .filter_map(|i| {
            // SAFETY: `i` is within the array's length.
            let p = unsafe { *usage.rgpszUsageIdentifier.add(i) };
            (!p.is_null()).then(|| {
                // SAFETY: each identifier is a NUL-terminated ANSI OID.
                unsafe { CStr::from_ptr(p.cast()) }.to_string_lossy().into_owned()
            })
        })
        .collect()
}

/// The first certificate of a signer's chain (the signer's own).
fn first_cert(signer: *const CRYPT_PROVIDER_SGNR) -> Option<*const CERT_CONTEXT> {
    if signer.is_null() {
        return None;
    }
    // SAFETY: a signer structure owned by the open WinVerifyTrust state.
    let s = unsafe { &*signer };
    if s.csCertChain == 0 || s.pasCertChain.is_null() {
        return None;
    }
    // SAFETY: the chain holds `csCertChain` entries.
    let cert = unsafe { (*s.pasCertChain).pCert };
    (!cert.is_null()).then_some(cert)
}

/// Verifies the file open as `handle` (its path given for the providers
/// that want one) and reads what `Get-AuthenticodeSignature` would report.
pub fn signature_facts(handle: HANDLE, path: &str) -> SignatureFacts {
    let path_w = wide(path);
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path_w.as_ptr(),
        hFile: handle,
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    data.Anonymous.pFile = &mut file;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: the structures above live until the close call below.
    let result = unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE as _,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    let status = win_verify_trust_status(result).to_string();

    let mut signer = None;
    let mut timestamped = false;
    if !data.hWVTStateData.is_null() {
        // SAFETY: the state handle WinVerifyTrust returned.
        let prov = unsafe { WTHelperProvDataFromStateData(data.hWVTStateData) };
        if !prov.is_null() {
            // SAFETY: provider data of the open state.
            let sgnr = unsafe { WTHelperGetProvSignerFromChain(prov, 0, 0, 0) };
            if let Some(cert) = first_cert(sgnr) {
                signer = Some(SignerFacts {
                    subject: subject(cert),
                    ekus: ekus(cert),
                });
            }
            // A timestamp is a countersigner of the first signer, RFC 3161
            // ones included; PowerShell's TimeStamperCertificate is its
            // certificate.
            // SAFETY: provider data of the open state.
            let counter = unsafe { WTHelperGetProvSignerFromChain(prov, 0, 1, 0) };
            timestamped = first_cert(counter).is_some();
        }
    }

    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: closes the state opened above.
    unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE as _,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };

    SignatureFacts {
        status,
        signer,
        timestamped,
    }
}
