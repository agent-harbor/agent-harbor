// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zellij version guidance

use ah_mux::zellij::{
    ZELLIJ_SPLIT_MIN_VERSION, zellij_version_can_split_a_chosen_pane, zellij_version_number,
};

/// What `ah health` says about the zellij it found: whether its version is at
/// least the minimum (`specs/Terminal-Multiplexers/Zellij.md` § Detection and
/// Version Compatibility), and what a zellij below the minimum lacks. The
/// minimum and the comparison are the multiplexer's own, so the advice and
/// what the split routine does agree.
pub fn get_zellij_version_guidance(detected_version: Option<&str>) -> String {
    let (major, minor) = ZELLIJ_SPLIT_MIN_VERSION;
    let minimum = format!("{major}.{minor}");
    let mut guidance = String::from("💡 Zellij Version Check:\n");

    let version = detected_version.map(str::trim).filter(|version| !version.is_empty());
    let Some(version) = version else {
        guidance.push_str("   ⚠️  Could not detect Zellij version\n");
        guidance.push_str(&format!("   💡 Minimum version: {minimum}\n"));
        return guidance;
    };

    if zellij_version_can_split_a_chosen_pane(Some(version)) {
        guidance.push_str(&format!(
            "   ✅ Using version: {version} (minimum version: {minimum})\n"
        ));
    } else if zellij_version_number(version).is_some() {
        guidance.push_str(&format!("   ⚠️  Using version: {version}\n"));
        guidance.push_str(
            "   ⚠️  It lacks `zellij action list-panes`, so split views open inside the viewer\n",
        );
        guidance.push_str(&format!("   💡 Install Zellij {minimum} or newer\n"));
    } else {
        guidance.push_str(&format!(
            "   ⚠️  Could not read a version number from: {version}\n"
        ));
        guidance.push_str(&format!("   💡 Minimum version: {minimum}\n"));
    }

    guidance
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zellij at or above the minimum is reported without a warning and
    /// without advice to install another one, however new it is and whatever
    /// follows its number.
    #[test]
    fn a_zellij_from_the_minimum_on_gets_no_warning() {
        for version in [
            "0.44.0",
            "0.44.1",
            "0.45.0",
            "1.0.0",
            "0.44.0-rc.1",
            "0.45-dev",
            "0.44.1 (abc1234)",
        ] {
            let guidance = get_zellij_version_guidance(Some(version));
            assert!(
                guidance.contains(&format!(
                    "✅ Using version: {version} (minimum version: 0.44)"
                )),
                "{version} meets the minimum: {guidance}"
            );
            assert!(
                !guidance.contains("⚠️") && !guidance.contains("Install"),
                "{version} is reported without a warning: {guidance}"
            );
        }
    }

    /// A zellij below the minimum is told which command it lacks, what that
    /// changes, and which version to install.
    #[test]
    fn a_zellij_below_the_minimum_is_told_what_it_lacks() {
        for version in ["0.43.1", "0.43.99", "0.40.0", "0.43.0-dev"] {
            let guidance = get_zellij_version_guidance(Some(version));
            assert!(
                guidance.contains(&format!("⚠️  Using version: {version}\n")),
                "{version} is below the minimum: {guidance}"
            );
            assert!(
                guidance.contains("It lacks `zellij action list-panes`"),
                "{version}: the missing command is named: {guidance}"
            );
            assert!(
                guidance.contains("Install Zellij 0.44 or newer"),
                "{version}: the version to install is named: {guidance}"
            );
        }
    }

    /// Without a version to compare, the guidance says so and names the
    /// minimum; it does not claim that the zellij is too old.
    #[test]
    fn a_zellij_without_a_readable_version_is_told_the_minimum() {
        for (version, said) in [
            (None, "Could not detect Zellij version"),
            (Some(""), "Could not detect Zellij version"),
            (
                Some("nightly"),
                "Could not read a version number from: nightly",
            ),
        ] {
            let guidance = get_zellij_version_guidance(version);
            assert!(
                guidance.contains(said),
                "{version:?} says what is unknown: {guidance}"
            );
            assert!(
                guidance.contains("Minimum version: 0.44"),
                "{version:?} names the minimum: {guidance}"
            );
            assert!(
                !guidance.contains("lacks"),
                "{version:?} is not called too old: {guidance}"
            );
        }
    }
}
