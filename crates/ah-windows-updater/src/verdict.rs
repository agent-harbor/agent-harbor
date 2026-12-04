// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The verification verdicts of `install/install.ps1` step 6
//! (`Get-AhSubjectOrganization`, `Get-AhSignatureVerdict`,
//! `Get-AhVerifiedFile`), plus the two MSI checks only the updater makes
//! (specs/Packaging.md, "Windows Updates", **Verification**).
//!
//! The Windows half (`win::trust`) gathers the facts — the WinVerifyTrust
//! result as the status name `Get-AuthenticodeSignature` reports, the
//! signer's subject in the form .NET's `X509Certificate2.Subject` shows, its
//! EKU OIDs and whether a timestamp countersignature exists — and these
//! functions decide, with the script's reason texts.

use crate::version::{compare_versions, version_numbers};
use std::cmp::Ordering;

/// What an Authenticode check found, as `Get-AuthenticodeSignature`
/// reports it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignatureFacts {
    /// The `Status` name: `Valid`, `NotSigned`, `HashMismatch`,
    /// `NotTrusted`, `UnknownError`, …
    pub status: String,
    /// The signer certificate, when there is one.
    pub signer: Option<SignerFacts>,
    /// Whether a timestamp countersigner certificate is present
    /// (`TimeStamperCertificate` is not `$null`).
    pub timestamped: bool,
}

/// The signer certificate's subject and EKU OIDs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SignerFacts {
    /// The subject, e.g. `CN=Agent Harbor, O=Schelling Point Labs Inc, C=US`.
    pub subject: String,
    /// The OIDs of the certificate's EKU extension.
    pub ekus: Vec<String>,
}

/// A verdict: acceptable, or the reason it is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub ok: bool,
    /// Empty when `ok`.
    pub reason: String,
}

impl Verdict {
    fn no(reason: impl Into<String>) -> Verdict {
        Verdict {
            ok: false,
            reason: reason.into(),
        }
    }
}

/// The reason given while the identity EKU is unrecorded: the script's own
/// text, so the parity test compares verdicts one to one.
pub const UNKNOWN_IDENTITY_REASON: &str = "this install script does not know the publisher's signing identity yet, because no signed Windows release exists";

/// `Get-AhSubjectOrganization`: the `O=` of an X.500 subject such as
/// `CN=x, O="A, Inc", C=US`. The subject is split on commas outside double
/// quotes; the first part that, trimmed, starts with `O=` (case-sensitive)
/// gives the value, unquoted when it is quoted (`""` stands for `"`).
pub fn subject_organization(subject: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for ch in subject.chars() {
        if ch == '"' {
            quoted = !quoted;
            cur.push(ch);
        } else if ch == ',' && !quoted {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    parts.push(cur);
    for p in parts {
        // .NET's String.Trim() removes Unicode white space, as char's does.
        let t = p.trim();
        // `^O=(.*)\z`: `.` does not match a newline.
        if let Some(v) = t.strip_prefix("O=") {
            if v.contains('\n') {
                continue;
            }
            if v.chars().count() >= 2 && v.starts_with('"') && v.ends_with('"') {
                return Some(v[1..v.len() - 1].replace("\"\"", "\""));
            }
            return Some(v.to_string());
        }
    }
    None
}

/// `Get-AhSignatureVerdict`: acceptable when the status is `Valid`, the
/// signer's `O=` is `organization` (case-sensitive), its EKUs include
/// `identity_eku` (unless `no_eku_check`; an empty EKU refuses every file)
/// and the signature is timestamped.
/// <https://learn.microsoft.com/dotnet/api/system.management.automation.signaturestatus>
pub fn signature_verdict(
    facts: Option<&SignatureFacts>,
    organization: &str,
    identity_eku: &str,
    no_eku_check: bool,
) -> Verdict {
    let Some(sig) = facts else {
        return Verdict::no("no signature");
    };
    // `-ne` compares strings case-insensitively.
    if !sig.status.eq_ignore_ascii_case("Valid") {
        return Verdict::no(format!("status {}", sig.status));
    }
    let Some(cert) = &sig.signer else {
        return Verdict::no("no signer certificate");
    };
    let org = subject_organization(&cert.subject);
    if org.as_deref() != Some(organization) {
        return Verdict::no(format!("signed by O={}", org.unwrap_or_default()));
    }
    if !no_eku_check {
        if identity_eku.is_empty() {
            return Verdict::no(UNKNOWN_IDENTITY_REASON);
        }
        // `-notcontains` also ignores case.
        if !cert.ekus.iter().any(|e| e.eq_ignore_ascii_case(identity_eku)) {
            return Verdict::no("the certificate lacks the publisher's identity EKU");
        }
    }
    if !sig.timestamped {
        return Verdict::no("the signature has no timestamp");
    }
    Verdict {
        ok: true,
        reason: String::new(),
    }
}

/// `Get-AhVerifiedFile`'s message when the SHA-256 differs.
pub fn checksum_mismatch_message(file_name: &str, expected: &str, actual: &str) -> String {
    format!(
        "The download does not match its published checksum. Nothing was installed. ({file_name}: expected {expected}, got {actual})"
    )
}

/// `Get-AhVerifiedFile`'s message when the signature is refused.
pub fn signature_refused_message(organization: &str, reason: &str) -> String {
    format!("The download is not signed by {organization} ({reason}). Nothing was installed.")
}

/// The status name `Get-AuthenticodeSignature` reports for a
/// `WinVerifyTrust` result, as PowerShell's `Get-AuthenticodeSignature`
/// names it (System.Management.Automation `SignatureHelper`,
/// `GetSignatureStatusFromWin32Error`): `TRUST_E_NOSIGNATURE` is
/// `NotSigned`; `TRUST_E_BAD_DIGEST` and `CRYPT_E_BAD_MSG` are
/// `HashMismatch`; `TRUST_E_PROVIDER_UNKNOWN` is `NotSupportedFileFormat`;
/// `NTE_BAD_ALGID` is `Incompatible`; `TRUST_E_EXPLICIT_DISTRUST` is
/// `NotTrusted`; anything else, an untrusted root (`CERT_E_UNTRUSTEDROOT`)
/// included, is `UnknownError`. The untrusted-root case was confirmed on
/// Windows by windows_update_verdict_parity.
/// <https://github.com/PowerShell/PowerShell/blob/master/src/System.Management.Automation/security/MshSignature.cs>
/// <https://learn.microsoft.com/windows/win32/api/wintrust/nf-wintrust-winverifytrust>
pub fn win_verify_trust_status(result: i32) -> &'static str {
    const TRUST_E_NOSIGNATURE: u32 = 0x800B_0100;
    const TRUST_E_PROVIDER_UNKNOWN: u32 = 0x800B_0001;
    const TRUST_E_BAD_DIGEST: u32 = 0x8009_6010;
    const CRYPT_E_BAD_MSG: u32 = 0x8009_200D;
    const NTE_BAD_ALGID: u32 = 0x8009_0008;
    const TRUST_E_EXPLICIT_DISTRUST: u32 = 0x800B_0111;
    match result as u32 {
        0 => "Valid",
        TRUST_E_NOSIGNATURE => "NotSigned",
        TRUST_E_BAD_DIGEST | CRYPT_E_BAD_MSG => "HashMismatch",
        TRUST_E_PROVIDER_UNKNOWN => "NotSupportedFileFormat",
        NTE_BAD_ALGID => "Incompatible",
        TRUST_E_EXPLICIT_DISTRUST => "NotTrusted",
        _ => "UnknownError",
    }
}

/// The first MSI check: the package's UpgradeCode is Agent Harbor's
/// (GUIDs compare case-insensitively).
pub fn check_upgrade_code(found: &str, expected: &str) -> Result<(), String> {
    if found.trim().eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(format!(
            "The package is not Agent Harbor's: its UpgradeCode is {found}, not {expected}. Nothing was installed."
        ))
    }
}

fn is_msi_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    (3..=4).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The second MSI check: the package's `ProductVersion` is the version its
/// file name gives, and greater than the installed one. electron-builder
/// writes `ProductVersion` as `<major>.<minor>.<patch>.<build>`
/// (app-builder-lib `getVersionInWeirdWindowsForm`), so "the version its name
/// gives" means equal first three numbers (the script's comparison rule).
/// This rejects an older signed MSI served under a newer name.
pub fn check_product_version(
    product_version: &str,
    file_version: &str,
    installed: &str,
) -> Result<(), String> {
    if !is_msi_version(product_version) {
        return Err(format!(
            "The package's ProductVersion {product_version:?} is not a Windows Installer version. Nothing was installed."
        ));
    }
    if version_numbers(product_version) != version_numbers(file_version) {
        return Err(format!(
            "The package is version {product_version}, but its name says {file_version}. Nothing was installed."
        ));
    }
    if compare_versions(product_version, installed) != Ordering::Greater {
        return Err(format!(
            "The package is version {product_version}, which is not newer than the installed {installed}. Nothing was installed."
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: &str = "Schelling Point Labs Inc";
    const EKU: &str = "1.3.6.1.4.1.311.97.1.2.3";

    fn facts(status: &str, subject: Option<&str>, ekus: &[&str], ts: bool) -> SignatureFacts {
        SignatureFacts {
            status: status.into(),
            signer: subject.map(|s| SignerFacts {
                subject: s.into(),
                ekus: ekus.iter().map(|e| e.to_string()).collect(),
            }),
            timestamped: ts,
        }
    }

    fn reason(f: Option<&SignatureFacts>, eku: &str, no_eku: bool) -> String {
        let v = signature_verdict(f, ORG, eku, no_eku);
        assert_eq!(v.ok, v.reason.is_empty());
        v.reason
    }

    const GOOD: &str =
        "CN=Schelling Point Labs Inc, O=Schelling Point Labs Inc, L=Wilmington, S=Delaware, C=US";

    #[test]
    fn organization_parsing_matches_the_script() {
        assert_eq!(subject_organization(GOOD).as_deref(), Some(ORG));
        assert_eq!(
            subject_organization("CN=x, O=\"A, Inc\", C=US").as_deref(),
            Some("A, Inc")
        );
        assert_eq!(
            subject_organization("O=\"Say \"\"hi\"\"\"").as_deref(),
            Some("Say \"hi\"")
        );
        assert_eq!(subject_organization("O=\"").as_deref(), Some("\""));
        assert_eq!(subject_organization("O=\"\"").as_deref(), Some(""));
        assert_eq!(
            subject_organization("CN=x,O=First,O=Second").as_deref(),
            Some("First")
        );
        assert_eq!(subject_organization("CN=x, OU=Unit").as_deref(), None);
        assert_eq!(subject_organization("CN=x, o=lower").as_deref(), None);
        assert_eq!(subject_organization("CN=\"a, O=inside\"").as_deref(), None);
        assert_eq!(subject_organization("").as_deref(), None);
        assert_eq!(
            subject_organization("  O=  padded  ").as_deref(),
            Some("  padded")
        );
    }

    #[test]
    fn verdicts_and_their_reasons_match_the_script() {
        assert_eq!(reason(None, EKU, false), "no signature");
        for status in ["NotSigned", "HashMismatch", "NotTrusted", "UnknownError"] {
            assert_eq!(
                reason(Some(&facts(status, Some(GOOD), &[EKU], true)), EKU, false),
                format!("status {status}")
            );
        }
        assert_eq!(
            reason(Some(&facts("Valid", None, &[], true)), EKU, false),
            "no signer certificate"
        );
        assert_eq!(
            reason(
                Some(&facts("Valid", Some("CN=x, O=Other Corp"), &[EKU], true)),
                EKU,
                false
            ),
            "signed by O=Other Corp"
        );
        assert_eq!(
            reason(
                Some(&facts("Valid", Some("CN=x"), &[EKU], true)),
                EKU,
                false
            ),
            "signed by O="
        );
        assert_eq!(
            reason(Some(&facts("Valid", Some(GOOD), &[EKU], true)), "", false),
            UNKNOWN_IDENTITY_REASON
        );
        assert_eq!(
            reason(
                Some(&facts("Valid", Some(GOOD), &["1.3.6.1.5.5.7.3.3"], true)),
                EKU,
                false
            ),
            "the certificate lacks the publisher's identity EKU"
        );
        assert_eq!(
            reason(Some(&facts("Valid", Some(GOOD), &[EKU], false)), EKU, false),
            "the signature has no timestamp"
        );
        assert_eq!(
            reason(Some(&facts("Valid", Some(GOOD), &[EKU], true)), EKU, false),
            ""
        );
        // The script's -ne ignores case.
        assert_eq!(
            reason(Some(&facts("valid", Some(GOOD), &[EKU], true)), EKU, false),
            ""
        );
    }

    #[test]
    fn no_eku_check_skips_only_the_eku() {
        assert_eq!(
            reason(Some(&facts("Valid", Some(GOOD), &[], true)), "", true),
            ""
        );
        assert_eq!(
            reason(Some(&facts("Valid", Some(GOOD), &[], false)), "", true),
            "the signature has no timestamp"
        );
    }

    #[test]
    fn the_order_of_checks_matches_the_script() {
        // Status before publisher, publisher before EKU, EKU before timestamp.
        assert_eq!(
            reason(
                Some(&facts("NotTrusted", Some("CN=x, O=Other"), &[], false)),
                "",
                false
            ),
            "status NotTrusted"
        );
        assert_eq!(
            reason(
                Some(&facts("Valid", Some("CN=x, O=Other"), &[], false)),
                "",
                false
            ),
            "signed by O=Other"
        );
        assert_eq!(
            reason(Some(&facts("Valid", Some(GOOD), &[], false)), EKU, false),
            "the certificate lacks the publisher's identity EKU"
        );
    }

    #[test]
    fn win_verify_trust_results_map_to_powershell_status_names() {
        let cases: [(u32, &str); 10] = [
            (0, "Valid"),
            (0x800B_0100, "NotSigned"),
            (0x800B_0001, "NotSupportedFileFormat"),
            (0x8009_6010, "HashMismatch"),
            (0x8009_200D, "HashMismatch"),
            (0x8009_0008, "Incompatible"),
            (0x800B_0111, "NotTrusted"),
            (0x800B_0109, "UnknownError"),
            (0x800B_010A, "UnknownError"),
            (0x800B_0003, "UnknownError"),
        ];
        for (code, name) in cases {
            assert_eq!(win_verify_trust_status(code as i32), name, "{code:#x}");
        }
    }

    #[test]
    fn verified_file_messages_match_the_script() {
        assert_eq!(
            checksum_mismatch_message("a.msi", "00", "11"),
            "The download does not match its published checksum. Nothing was installed. (a.msi: expected 00, got 11)"
        );
        assert_eq!(
            signature_refused_message(ORG, "status NotSigned"),
            "The download is not signed by Schelling Point Labs Inc (status NotSigned). Nothing was installed."
        );
    }

    #[test]
    fn upgrade_code_check() {
        let ours = "{F7FF286C-2CBD-5D84-AACF-3E689EF2C108}";
        assert!(check_upgrade_code(ours, ours).is_ok());
        assert!(check_upgrade_code(&ours.to_lowercase(), ours).is_ok());
        assert_eq!(
            check_upgrade_code("{00000000-0000-0000-0000-000000000000}", ours).unwrap_err(),
            "The package is not Agent Harbor's: its UpgradeCode is {00000000-0000-0000-0000-000000000000}, not {F7FF286C-2CBD-5D84-AACF-3E689EF2C108}. Nothing was installed."
        );
        assert!(check_upgrade_code("", ours).is_err());
    }

    #[test]
    fn product_version_check() {
        assert!(check_product_version("0.7.1.0", "0.7.1", "0.7.0.0").is_ok());
        assert!(check_product_version("0.7.1", "0.7.1", "0.7.0").is_ok());
        assert!(check_product_version("0.8.0.123", "0.8.0-rc.1", "0.7.9.0").is_ok());
        // An older signed MSI under a newer name.
        assert_eq!(
            check_product_version("0.7.0.0", "0.7.1", "0.6.0.0").unwrap_err(),
            "The package is version 0.7.0.0, but its name says 0.7.1. Nothing was installed."
        );
        // Not newer than the installed version.
        assert_eq!(
            check_product_version("0.7.1.0", "0.7.1", "0.7.1.0").unwrap_err(),
            "The package is version 0.7.1.0, which is not newer than the installed 0.7.1.0. Nothing was installed."
        );
        assert!(check_product_version("0.7.1.0", "0.7.1", "0.8.0").is_err());
        for bad in ["", "0.7", "0.7.1.0.0", "0.7.x", "v0.7.1", "0.7.1-rc"] {
            assert!(
                check_product_version(bad, "0.7.1", "0.0.0").is_err(),
                "{bad}"
            );
        }
    }
}
