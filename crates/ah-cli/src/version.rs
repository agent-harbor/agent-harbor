// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Version and build information for Agent Harbor CLI.
//!
//! This module provides version strings that distinguish between release and
//! development builds:
//!
//! - Release builds (with git metadata injected): `0.1.0`
//! - Development builds (no metadata): `0.1.0-dev`
//! - Release builds (dev checkout, metadata injected): `0.1.0-dev+a1b2c3d.main`
//!
//! Git metadata is NOT derived at build time (that forced a rebuild on every
//! commit and lied on dirty trees — see `build.rs`). The `GIT_*` values are read
//! via `option_env!` and default to empty, so a plain `cargo build` embeds
//! nothing; a release/CI build may inject `GIT_SHA` / `GIT_DESCRIBE` / … as
//! environment variables to get the exact provenance.
//!
//! The long version string also carries the build channel and, for a `dev`
//! build, the checkout id ([`ah_domain_types::BUILD_CHANNEL`]); those are
//! always compiled in, by the `ah-domain-types` build script.

/// Cargo package version from Cargo.toml
pub const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Git commit SHA (short hash), or empty if not in a git repo
pub const GIT_SHA: &str = match option_env!("GIT_SHA") {
    Some(s) => s,
    None => "",
};

/// Git branch name, or empty if not in a git repo
pub const GIT_BRANCH: &str = match option_env!("GIT_BRANCH") {
    Some(s) => s,
    None => "",
};

/// Whether the working tree has uncommitted changes ("true" or "false")
pub const GIT_DIRTY_STR: &str = match option_env!("GIT_DIRTY") {
    Some(s) => s,
    None => "false",
};

/// Whether the working tree has uncommitted changes
pub fn git_dirty() -> bool {
    GIT_DIRTY_STR == "true"
}

/// Git describe output (includes tag info), or empty
pub const GIT_DESCRIBE: &str = match option_env!("GIT_DESCRIBE") {
    Some(s) => s,
    None => "",
};

/// Build profile ("debug" or "release")
pub const BUILD_PROFILE: &str = match option_env!("BUILD_PROFILE") {
    Some(s) => s,
    None => "unknown",
};

/// Build timestamp (YYYY-MM-DD)
pub const BUILD_TIMESTAMP: &str = match option_env!("BUILD_TIMESTAMP") {
    Some(s) => s,
    None => "unknown",
};

/// Build information struct for structured access.
#[derive(Debug, Clone)]
pub struct BuildInfo {
    pub version: &'static str,
    pub git_sha: &'static str,
    pub git_branch: &'static str,
    pub git_dirty: bool,
    pub git_describe: &'static str,
    pub build_profile: &'static str,
    pub build_timestamp: &'static str,
    pub is_release: bool,
    /// The build channel compiled into this binary (`release` or `dev`), see
    /// [`ah_domain_types::BUILD_CHANNEL`]. Not the same as [`Self::is_release`],
    /// which means "built from an exact `vX.Y.Z` tag".
    pub channel: ah_domain_types::BuildChannel,
    /// The checkout id of a `dev` build; `None` for a `release` build.
    pub checkout_id: Option<&'static str>,
}

/// Get build information.
pub fn build_info() -> BuildInfo {
    BuildInfo {
        version: PKG_VERSION,
        git_sha: GIT_SHA,
        git_branch: GIT_BRANCH,
        git_dirty: git_dirty(),
        git_describe: GIT_DESCRIBE,
        build_profile: BUILD_PROFILE,
        build_timestamp: BUILD_TIMESTAMP,
        is_release: is_release_build(),
        channel: ah_domain_types::BUILD_CHANNEL,
        checkout_id: ah_domain_types::CHECKOUT_ID,
    }
}

/// Check if this is a release build (built from a version tag).
///
/// A release build is identified by:
/// - GIT_DESCRIBE matches `vX.Y.Z` exactly (no commits after tag)
/// - Working tree is not dirty
pub fn is_release_build() -> bool {
    if git_dirty() {
        return false;
    }

    // Check if git describe is exactly a version tag (vX.Y.Z)
    if GIT_DESCRIBE.is_empty() {
        return false;
    }

    // Release if describe is just `vX.Y.Z` without additional commits
    // Non-release would be like `v0.1.0-5-ga1b2c3d` (5 commits after tag)
    let desc = GIT_DESCRIBE.trim_start_matches('v');
    desc.chars()
        .all(|c| c.is_ascii_digit() || c == '.' || c == '-' && desc.contains('-'))
        && !desc.contains("-g") // -g indicates commits after tag
}

/// Generate the version string for display.
///
/// Format:
/// - Release: `0.1.0`
/// - Dev: `0.1.0-dev+a1b2c3d.main`
/// - Dirty: `0.1.0-dev+a1b2c3d.dirty`
pub fn version_string() -> String {
    if is_release_build() {
        return PKG_VERSION.to_string();
    }

    let mut version = format!("{}-dev", PKG_VERSION);

    // Add build metadata if we have git info
    if !GIT_SHA.is_empty() {
        version.push('+');
        version.push_str(GIT_SHA);

        if git_dirty() {
            version.push_str(".dirty");
        } else if !GIT_BRANCH.is_empty() {
            version.push('.');
            // Sanitize branch name (replace / with -)
            version.push_str(&GIT_BRANCH.replace('/', "-"));
        }
    }

    version
}

/// Generate the long version string with build details.
///
/// The build channel is a field after the build date
/// ([Local-State-Channels.md § Build channels](../../../specs/Local-State-Channels.md#build-channels)),
/// followed, for a `dev` build, by its checkout id:
///
/// - `0.1.0-dev+a1b2c3d.main (debug, 2026-02-18, channel dev, checkout 0123456789ab)`
/// - `0.1.0-dev+a1b2c3d.agents (release, 2026-02-18, channel release)`
///
/// The first slot stays the Cargo profile. A build that was given neither
/// the profile nor the date (a plain `cargo build`, a Nix build) reports only
/// the channel fields: `0.1.0-dev (channel dev, checkout 0123456789ab)`.
pub fn long_version_string() -> String {
    format_long_version(
        &version_string(),
        BUILD_PROFILE,
        BUILD_TIMESTAMP,
        &ah_domain_types::BuildIdentity::current(),
    )
}

/// The formatting rule of [`long_version_string`], separated from the
/// compiled-in constants so that every shape can be tested.
fn format_long_version(
    base: &str,
    profile: &str,
    timestamp: &str,
    identity: &ah_domain_types::BuildIdentity,
) -> String {
    if profile == "unknown" && timestamp == "unknown" {
        return format!("{base} ({identity})");
    }
    format!("{base} ({profile}, {timestamp}, {identity})")
}

/// Get the long version string as a static str (for clap).
/// This leaks memory, but it's only called once at startup.
pub fn long_version_static() -> &'static str {
    Box::leak(long_version_string().into_boxed_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn test_version_constants_exist() {
        // These should all be defined (may be empty in test environment)
        let _ = PKG_VERSION;
        let _ = GIT_SHA;
        let _ = GIT_BRANCH;
        let _ = git_dirty();
        let _ = BUILD_PROFILE;
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_info() {
        let info = build_info();
        assert!(!info.version.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn long_version_carries_the_channel_after_the_build_date() {
        use ah_domain_types::{BuildChannel, BuildIdentity};
        let release = BuildIdentity {
            channel: BuildChannel::Release,
            checkout_id: None,
        };
        let dev = BuildIdentity {
            channel: BuildChannel::Dev,
            checkout_id: Some("0123456789ab".to_string()),
        };
        // The spec's example (Local-State-Channels.md § Build channels).
        assert_eq!(
            format_long_version(
                "0.7.2-dev+5296e9b57.agents",
                "release",
                "2026-10-24",
                &release
            ),
            "0.7.2-dev+5296e9b57.agents (release, 2026-10-24, channel release)"
        );
        assert_eq!(
            format_long_version("0.1.0-dev+a1b2c3d.main", "debug", "2026-02-18", &dev),
            "0.1.0-dev+a1b2c3d.main (debug, 2026-02-18, channel dev, checkout 0123456789ab)"
        );
        // Without profile and date the channel is still reported.
        assert_eq!(
            format_long_version("0.1.0-dev", "unknown", "unknown", &dev),
            "0.1.0-dev (channel dev, checkout 0123456789ab)"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn long_version_reports_this_binarys_channel() {
        let info = build_info();
        assert_eq!(info.channel, ah_domain_types::BUILD_CHANNEL);
        let long = long_version_string();
        assert!(
            long.contains(&format!("channel {}", info.channel)),
            "{long}"
        );
        if let Some(checkout_id) = info.checkout_id {
            assert!(long.contains(&format!("checkout {checkout_id}")), "{long}");
        }
    }
}
