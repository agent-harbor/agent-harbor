// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zellij version compatibility guidance

const RECOMMENDED_VERSION: &str = "0.43.1";

/// Get Zellij version guidance based on current setup
pub fn get_zellij_version_guidance(detected_version: Option<&str>) -> String {
    let mut guidance = String::new();
    guidance.push_str("💡 Zellij Version Check:\n");

    if let Some(version) = detected_version {
        // Compare versions
        if version == RECOMMENDED_VERSION {
            guidance.push_str(&format!("   ✅ Using recommended version: {}\n", version));
        } else {
            // Parse version to check if it's older or newer
            if is_version_compatible(version, RECOMMENDED_VERSION) {
                guidance.push_str(&format!("   ✅ Using compatible version: {}\n", version));
                guidance.push_str(&format!(
                    "   💡 Recommended version: {} or older\n",
                    RECOMMENDED_VERSION
                ));
            } else {
                guidance.push_str(&format!("   ⚠️  Using version: {}\n", version));
                guidance.push_str("   ⚠️  This version may not be fully compatible\n");
                guidance.push_str(&format!(
                    "   💡 Recommended: version {} or older\n",
                    RECOMMENDED_VERSION
                ));
            }
        }
    } else {
        guidance.push_str("   ⚠️  Could not detect Zellij version\n");
        guidance.push_str(&format!(
            "   💡 Recommended version: {} or older\n",
            RECOMMENDED_VERSION
        ));
    }

    guidance
}

/// Check if a version is compatible (equal to or older than the recommended version)
fn is_version_compatible(detected: &str, recommended: &str) -> bool {
    // Simple version comparison - parse major.minor.patch
    let parse_version = |v: &str| -> Option<(u32, u32, u32)> {
        let parts: Vec<&str> = v.split('.').collect();
        if parts.len() >= 3 {
            Some((
                parts[0].parse().ok()?,
                parts[1].parse().ok()?,
                parts[2].parse().ok()?,
            ))
        } else {
            None
        }
    };

    if let (Some((d_major, d_minor, d_patch)), Some((r_major, r_minor, r_patch))) =
        (parse_version(detected), parse_version(recommended))
    {
        // Version is compatible if it's less than or equal to recommended
        if d_major < r_major {
            return true;
        } else if d_major == r_major {
            if d_minor < r_minor {
                return true;
            } else if d_minor == r_minor {
                return d_patch <= r_patch;
            }
        }
        false
    } else {
        // If we can't parse, assume incompatible to be safe
        false
    }
}
