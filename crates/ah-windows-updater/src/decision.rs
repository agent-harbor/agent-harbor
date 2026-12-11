// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether an update exists: the feed's release for the native architecture,
//! offered only when its version is greater than the installed one
//! (specs/Packaging.md, "Windows Updates", **Source**: "An older or equal
//! version is never offered").

use crate::msiexec::Scope;
use crate::paths::same_path;
use crate::sums::{Arch, Release, SelectError, parse_sums, select_release};
use crate::version::compare_versions;
use std::cmp::Ordering;

/// A product Windows Installer lists under Agent Harbor's UpgradeCode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledProduct {
    pub product_code: String,
    pub scope: Scope,
    /// `InstallLocation` (the MSI records it through `ARPINSTALLLOCATION`).
    pub location: String,
    /// `VersionString`.
    pub version: String,
}

/// The installation in `install_dir`: the first product whose
/// `InstallLocation` is that directory. A product without one, or
/// elsewhere, is another installation and never updated from here.
pub fn select_installation<'a>(
    products: &'a [InstalledProduct],
    install_dir: &str,
) -> Option<&'a InstalledProduct> {
    products
        .iter()
        .find(|p| !p.location.trim().is_empty() && same_path(&p.location, install_dir))
}

/// The result of a check against `SHA256SUMS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateDecision {
    /// A newer release exists.
    Available(Release),
    /// The feed names this version or an older one.
    UpToDate,
    /// The feed lists no MSI for this architecture: no update, not an error.
    NoReleaseForArchitecture,
}

/// Decides from the installed version and a selected release.
pub fn decide_release(installed: &str, release: Release) -> UpdateDecision {
    if compare_versions(&release.version, installed) == Ordering::Greater {
        UpdateDecision::Available(release)
    } else {
        UpdateDecision::UpToDate
    }
}

/// Parses `SHA256SUMS`, selects the architecture's line and decides. An
/// error is a feed that cannot be used (the script's text).
pub fn decide(installed: &str, sums_text: &str, arch: Arch) -> Result<UpdateDecision, String> {
    let sums = parse_sums(sums_text)?;
    match select_release(&sums, arch) {
        Ok(release) => Ok(decide_release(installed, release)),
        Err(SelectError::NoArchitecture(_)) => Ok(UpdateDecision::NoReleaseForArchitecture),
        Err(SelectError::Invalid(m)) => Err(m),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn text(name: &str) -> String {
        format!("{H}  {name}\n")
    }

    #[test]
    fn only_a_greater_version_is_available() {
        let d = decide("0.7.0.0", &text("AgentHarbor-0.7.1-x64.msi"), Arch::X64).unwrap();
        assert_eq!(
            d,
            UpdateDecision::Available(Release {
                version: "0.7.1".into(),
                file_name: "AgentHarbor-0.7.1-x64.msi".into(),
                hash: H.into()
            })
        );
        assert_eq!(
            decide("0.7.1.0", &text("AgentHarbor-0.7.1-x64.msi"), Arch::X64).unwrap(),
            UpdateDecision::UpToDate
        );
        assert_eq!(
            decide("0.7.2.0", &text("AgentHarbor-0.7.1-x64.msi"), Arch::X64).unwrap(),
            UpdateDecision::UpToDate
        );
        // A pre-release of the installed version compares equal: not offered.
        assert_eq!(
            decide(
                "0.7.1.0",
                &text("AgentHarbor-0.7.1-rc.2-x64.msi"),
                Arch::X64
            )
            .unwrap(),
            UpdateDecision::UpToDate
        );
    }

    #[test]
    fn the_installation_is_the_one_in_the_directory() {
        let p = |code: &str, scope, loc: &str| InstalledProduct {
            product_code: code.into(),
            scope,
            location: loc.into(),
            version: "0.7.0.0".into(),
        };
        let products = [
            p("{A}", Scope::Machine, "C:\\Program Files\\Agent Harbor\\"),
            p("{B}", Scope::User, ""),
            p(
                "{C}",
                Scope::User,
                "C:\\Users\\u\\AppData\\Local\\Programs\\Agent Harbor",
            ),
        ];
        assert_eq!(
            select_installation(&products, "c:\\program files\\agent harbor")
                .map(|p| p.product_code.as_str()),
            Some("{A}")
        );
        assert_eq!(
            select_installation(
                &products,
                "C:\\Users\\u\\AppData\\Local\\Programs\\Agent Harbor\\"
            )
            .map(|p| p.scope),
            Some(Scope::User)
        );
        assert_eq!(select_installation(&products, "D:\\Agent Harbor"), None);
        assert_eq!(select_installation(&products, ""), None);
    }

    #[test]
    fn no_line_for_the_architecture_is_no_update() {
        assert_eq!(
            decide("0.7.0", &text("AgentHarbor-0.7.1-x64.msi"), Arch::Arm64).unwrap(),
            UpdateDecision::NoReleaseForArchitecture
        );
    }

    #[test]
    fn a_bad_feed_is_an_error_with_the_scripts_text() {
        assert_eq!(
            decide("0.7.0", "nonsense\n", Arch::X64).unwrap_err(),
            "SHA256SUMS: line 1 is malformed"
        );
        let two = format!(
            "{}{}",
            text("AgentHarbor-0.7.1-x64.msi"),
            text("AgentHarbor-0.7.2-x64.msi")
        );
        assert_eq!(
            decide("0.7.0", &two, Arch::X64).unwrap_err(),
            "SHA256SUMS: more than one x64 MSI is listed"
        );
    }
}
