// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The values compiled into the helper: the product's UpgradeCode, the
//! publisher it trusts, and the update feed.

/// The Agent Harbor MSI's UpgradeCode. electron-builder derives it as the
/// UUIDv5 of the `appId` (`com.agentharbor.AgentHarbor`, in
/// `electron-app/electron-builder.yml`) in the namespace
/// `d752fe43-5d44-44d5-9fc9-6dd1bf19d5cc`, upper-cased
/// (app-builder-lib `MsiTarget.upgradeCode`). Every Agent Harbor MSI carries
/// it, so it finds the installed product and is checked in every downloaded
/// package; `tests/windows_update_contract_test.py` pins it to the `appId`.
pub const UPGRADE_CODE: &str = "{F7FF286C-2CBD-5D84-AACF-3E689EF2C108}";

/// Agent Harbor's publisher, as the subject `O=` of its signing
/// certificate. The same value as `$AhPublisherOrganization` in
/// `install/install.ps1` (operator decision WQ4, 2026-11-21); a contract test
/// compares the two.
#[cfg(not(feature = "e2e-test-identity"))]
pub const PUBLISHER_ORGANIZATION: &str = "Schelling Point Labs Inc";

/// The durable identity EKU of the Azure Artifact Signing account. EMPTY
/// until the first signed release exists, exactly as
/// `$AhPublisherIdentityEku` in `install/install.ps1`: while it is empty
/// every file is refused (fail closed; specs/Packaging.md, "Windows Updates",
/// "Gap: no signing certificate yet"). It is recorded once, in both places,
/// from the first signed release.
#[cfg(not(feature = "e2e-test-identity"))]
pub const PUBLISHER_IDENTITY_EKU: &str = "";

/// The end-to-end test's publisher: the development certificate's `O=`,
/// given at build time. Only with the `e2e-test-identity` feature, which no
/// release recipe enables.
#[cfg(feature = "e2e-test-identity")]
pub const PUBLISHER_ORGANIZATION: &str = env!("AH_UPDATE_HELPER_TEST_ORGANIZATION");

/// The end-to-end test's identity EKU, given at build time.
#[cfg(feature = "e2e-test-identity")]
pub const PUBLISHER_IDENTITY_EKU: &str = env!("AH_UPDATE_HELPER_TEST_IDENTITY_EKU");

/// Whether this build trusts the end-to-end test identity instead of the
/// production publisher.
pub const TEST_IDENTITY: bool = cfg!(feature = "e2e-test-identity");

/// The update feed this build reads, fixed at build time
/// (`AH_WINDOWS_UPDATE_FEED`; `build.rs` refuses any other value than the
/// ones [`crate::feed::validate_feed`] accepts). A local build reads the
/// staging prefix of no run.
pub const FEED: &str = match option_env!("AH_WINDOWS_UPDATE_FEED") {
    Some(f) => f,
    None => crate::feed::DEFAULT_FEED,
};

/// The name the GUI's executable has in the installation directory.
pub const GUI_EXE_NAME: &str = "Agent Harbor.exe";

/// The helper's own file name, in `<install dir>\resources\cli\`.
pub const HELPER_EXE_NAME: &str = "ah-update-helper.exe";

/// The name of the directory under `%LOCALAPPDATA%` that holds Agent
/// Harbor's per-user state.
pub const LOCAL_APP_DATA_DIR: &str = "Agent Harbor";

/// The environment variable that turns updates off.
pub const DISABLE_VARIABLE: &str = "DISABLE_AUTOUPDATER";

/// How long `apply` waits for the GUI and every process running from the
/// installation directory to exit (bpp-windows-updater-question.md §3.4
/// step 6).
pub const EXIT_WAIT_SECONDS: u64 = 60;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compiled_feed_is_allowed() {
        assert_eq!(crate::feed::validate_feed(FEED), Ok(()));
    }

    #[test]
    fn the_upgrade_code_is_a_braced_upper_case_guid() {
        let inner = UPGRADE_CODE.strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap();
        let groups: Vec<&str> = inner.split('-').collect();
        assert_eq!(
            groups.iter().map(|g| g.len()).collect::<Vec<_>>(),
            [8, 4, 4, 4, 12]
        );
        assert!(inner.chars().all(|c| c == '-' || c.is_ascii_digit() || c.is_ascii_uppercase()));
        // A version-5 UUID, RFC 4122 variant.
        assert!(groups[2].starts_with('5'));
        assert!(matches!(groups[3].as_bytes()[0], b'8' | b'9' | b'A' | b'B'));
    }

    #[cfg(not(feature = "e2e-test-identity"))]
    #[test]
    fn the_production_identity_is_install_ps1s() {
        let script = include_str!("../../../install/install.ps1");
        assert!(script.contains(&format!(
            "$AhPublisherOrganization = '{PUBLISHER_ORGANIZATION}'"
        )));
        assert!(script.contains(&format!(
            "$AhPublisherIdentityEku = '{PUBLISHER_IDENTITY_EKU}'"
        )));
    }
}
