// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_core::browser_version::{
    BrowserVersionError, ensure_supported_chromium_version, parse_browser_version,
    supported_chromium_major_range,
};

#[test]
fn version_parse_and_range() {
    let supported = supported_chromium_major_range();

    let chromium = parse_browser_version("Chromium 131.0.6778.85").expect("parse chromium");
    assert_eq!(chromium.major, 131);
    assert_eq!(chromium.build, Some(85));
    ensure_supported_chromium_version(&chromium, supported).expect("131 should be supported");

    let electron_version = parse_browser_version("Electron 33.4.11").expect("parse electron");
    assert_eq!(electron_version.major, 33);

    let chrome_segment = parse_browser_version("Chrome/130.0.6723.191").expect("parse chrome");
    assert_eq!(chrome_segment.major, 130);
    ensure_supported_chromium_version(&chrome_segment, supported).expect("130 should be supported");

    let out_of_range =
        parse_browser_version("Google Chrome 129.0.6668.58").expect("parse old chrome");
    let error = ensure_supported_chromium_version(&out_of_range, supported)
        .expect_err("129 should be rejected");
    assert_eq!(
        error,
        BrowserVersionError::Unsupported {
            detected: out_of_range.clone(),
            supported_range: supported,
        }
    );
    assert!(error.to_string().contains("supported Chromium major range is 130-133"));
}

#[test]
fn accepts_supported_range_boundaries_and_trims_raw_input() {
    let supported = supported_chromium_major_range();

    let min_supported =
        parse_browser_version("  Chrome/130.0.6723.191  ").expect("parse lower boundary");
    assert_eq!(min_supported.raw, "Chrome/130.0.6723.191");
    ensure_supported_chromium_version(&min_supported, supported)
        .expect("130 should remain supported");

    let max_supported =
        parse_browser_version("Chromium 133.0.6943.54").expect("parse upper boundary");
    assert_eq!(max_supported.build, Some(54));
    ensure_supported_chromium_version(&max_supported, supported)
        .expect("133 should remain supported");
}

#[test]
fn rejects_versions_outside_supported_range_on_both_sides() {
    let supported = supported_chromium_major_range();

    let below_range =
        parse_browser_version("Google Chrome 129.0.6668.58").expect("parse old chrome");
    assert_eq!(
        ensure_supported_chromium_version(&below_range, supported),
        Err(BrowserVersionError::Unsupported {
            detected: below_range,
            supported_range: supported,
        })
    );

    let above_range = parse_browser_version("Chromium 134.0.6998.35").expect("parse new chrome");
    assert_eq!(
        ensure_supported_chromium_version(&above_range, supported),
        Err(BrowserVersionError::Unsupported {
            detected: above_range,
            supported_range: supported,
        })
    );
}

#[test]
fn rejects_ambiguous_or_invalid_version_strings() {
    let too_many_segments = parse_browser_version("Chromium 131.0.6778.85.1")
        .expect_err("versions with more than 4 numeric segments should be rejected");
    assert_eq!(
        too_many_segments,
        BrowserVersionError::Unparseable {
            raw: "Chromium 131.0.6778.85.1".to_string(),
        }
    );

    let missing_segment = parse_browser_version("Chromium 131..6778")
        .expect_err("versions with empty numeric segments should be rejected");
    assert_eq!(
        missing_segment,
        BrowserVersionError::Unparseable {
            raw: "Chromium 131..6778".to_string(),
        }
    );

    let missing_numeric_token = parse_browser_version("Chromium stable")
        .expect_err("versions without a semantic version token should be rejected");
    assert_eq!(
        missing_numeric_token,
        BrowserVersionError::Unparseable {
            raw: "Chromium stable".to_string(),
        }
    );
}
