// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Refuses a build whose update feed is not an Agent Harbor feed, and one
//! with the end-to-end test identity enabled but not named
//! (specs/Packaging.md, "Windows Updates"). The helper checks the feed again
//! at run time with the same function.

#[path = "src/feed.rs"]
#[allow(dead_code)]
mod feed;

// Cargo reads its instructions from a build script's stdout, so printing is
// the interface here, not logging (specs/Logging-Guidelines.md).
#[allow(clippy::print_stdout, clippy::disallowed_methods)]
fn main() {
    println!("cargo:rerun-if-env-changed=AH_WINDOWS_UPDATE_FEED");
    for var in [
        "AH_UPDATE_HELPER_TEST_ORGANIZATION",
        "AH_UPDATE_HELPER_TEST_IDENTITY_EKU",
    ] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    println!("cargo:rerun-if-changed=src/feed.rs");

    let configured = std::env::var("AH_WINDOWS_UPDATE_FEED").ok();
    // The default is feed::DEFAULT_FEED, spelled out here too so the release
    // contract test can read it from this file.
    const LOCAL_FEED: &str = "https://downloads.agent-harbor.com/_staging/local/windows";
    assert_eq!(LOCAL_FEED, feed::DEFAULT_FEED);
    let feed = configured.as_deref().unwrap_or(LOCAL_FEED);
    if let Err(e) = feed::validate_feed(feed) {
        panic!("AH_WINDOWS_UPDATE_FEED: {e}");
    }

    if std::env::var_os("CARGO_FEATURE_E2E_TEST_IDENTITY").is_some() {
        for var in [
            "AH_UPDATE_HELPER_TEST_ORGANIZATION",
            "AH_UPDATE_HELPER_TEST_IDENTITY_EKU",
        ] {
            match std::env::var(var) {
                Ok(v) if !v.trim().is_empty() => {}
                // An --all-features build (the workspace clippy hook) turns
                // the feature on without a test identity. Build anyway, with
                // an empty identity, which refuses every file (fail closed),
                // and say so; the end-to-end test always sets both.
                _ => {
                    println!(
                        "cargo:warning=e2e-test-identity without {var}: the helper refuses every signature"
                    );
                    println!("cargo:rustc-env={var}=");
                }
            }
        }
    }
}
