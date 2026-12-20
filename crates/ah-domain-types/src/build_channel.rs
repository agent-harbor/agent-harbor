// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The build channel and the checkout id compiled into every binary
//! ([Local-State-Channels.md § Build channels](../../../specs/Local-State-Channels.md#build-channels),
//! DBISO-AREQ1, DBISO-AREQ2, DBISO-AREQ11).
//!
//! `crates/ah-domain-types/build.rs` validates the packaging variable
//! `AH_BUILD_CHANNEL` (`release` or `dev`, `dev` when unset; anything else
//! fails the build) and computes the checkout id of a `dev` build. The values
//! become the constants below. Nothing here reads the environment, the
//! working directory or git at run time: a launcher that strips variables
//! cannot change the channel of a running binary.
//!
//! DBISO-M1 (rollout step 1 of
//! [§ Rollout order](../../../specs/Local-State-Channels.md#rollout-order)):
//! the channel is reported by `--version`, the daemon's PID file and the
//! daemon handshake. The one decision that reads it is
//! [`crate::workspace::dev_mode_applies`]: a `release` build ignores
//! `AH_DEV_MODE`, so it never takes the worktree suffix and resolves the
//! fs-snapshots socket as production does. Otherwise both channels still use
//! the release roots.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub mod inputs;

pub use inputs::BuildChannel;

/// This binary's build channel, fixed at build time.
pub const BUILD_CHANNEL: BuildChannel = match env!("AH_RESOLVED_BUILD_CHANNEL").as_bytes() {
    b"release" => BuildChannel::Release,
    b"dev" => BuildChannel::Dev,
    // The build script emits only the two names; anything else means the
    // constant was produced by something other than build.rs.
    _ => panic!("AH_RESOLVED_BUILD_CHANNEL must be `release` or `dev`"),
};

/// This binary's checkout id: the first 12 hex digits of the SHA-256 of the
/// canonical workspace root (a Cargo build) or of the flake revision (a Nix
/// build). `None` for a `release` build.
pub const CHECKOUT_ID: Option<&str> = {
    let id = env!("AH_RESOLVED_CHECKOUT_ID");
    if id.is_empty() { None } else { Some(id) }
};

/// The first 12 hex digits of the commit this binary was built from, when its
/// packaging named one (`AH_BUILD_SOURCE_REVISION`, set by the Nix dev
/// outputs of a committed tree); `None` for a release-channel build, a Cargo
/// build or an uncommitted tree.
pub const SOURCE_REVISION: Option<&str> = {
    let revision = env!("AH_RESOLVED_SOURCE_REVISION");
    if revision.is_empty() {
        None
    } else {
        Some(revision)
    }
};

/// The `version` label of the `ah_build_info` and `ah_hub_build_info` series
/// ([Versioning-Strategy.md § Build info metric](../../../specs/Versioning-Strategy.md#build-info-metric)):
/// the workspace version followed by `+` and the abbreviated source
/// revision (`0.6.29+0123456789ab`), or the bare workspace version when the
/// build names no revision. It changes with every commit a host is moved to,
/// not only with a workspace version bump.
pub fn build_info_version() -> String {
    build_info_version_of(env!("CARGO_PKG_VERSION"), SOURCE_REVISION)
}

/// [`build_info_version`] for the given workspace version and revision.
pub fn build_info_version_of(pkg_version: &str, source_revision: Option<&str>) -> String {
    match source_revision {
        Some(revision) => format!("{pkg_version}+{revision}"),
        None => pkg_version.to_owned(),
    }
}

/// The `ah_build_info{component, version} 1` family in the Prometheus text
/// format, with its `# HELP` and `# TYPE` lines, for a component that
/// serves its own metrics (`daemon`, `llm-proxy`). `component` is a fixed
/// name chosen by the caller, never user input.
pub fn build_info_exposition(component: &str) -> String {
    build_info_exposition_of(component, &build_info_version())
}

/// [`build_info_exposition`] for the given version label.
pub fn build_info_exposition_of(component: &str, version: &str) -> String {
    format!(
        "# HELP ah_build_info The running build of an Agent Harbor component; always 1.\n\
         # TYPE ah_build_info gauge\n\
         ah_build_info{{component=\"{component}\",version=\"{version}\"}} 1\n"
    )
}

/// The version a build reports, in `--version` and the REST version
/// endpoint ([Versioning-Strategy.md § Build Identification](../../../specs/Versioning-Strategy.md#build-identification)).
/// The build type is the channel, never git metadata: a `release`-channel
/// build reports the plain workspace version (`0.6.29`), tagged or not; a
/// `dev` build `0.6.29-dev`, followed by `+SHA.branch` (or `+SHA.dirty`) when
/// it was given git metadata. The callers pass their own compile-time
/// metadata and [`BUILD_CHANNEL`].
pub fn display_version(
    channel: BuildChannel,
    pkg_version: &str,
    git_sha: &str,
    git_branch: &str,
    git_dirty: bool,
) -> String {
    if channel == BuildChannel::Release {
        return pkg_version.to_string();
    }
    let mut version = format!("{pkg_version}-dev");
    if !git_sha.is_empty() {
        version.push('+');
        version.push_str(git_sha);
        if git_dirty {
            version.push_str(".dirty");
        } else if !git_branch.is_empty() {
            version.push('.');
            // Sanitize the branch name (replace / with -).
            version.push_str(&git_branch.replace('/', "-"));
        }
    }
    version
}

impl Serialize for BuildChannel {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// The channel names a PID file or handshake may carry.
const CHANNEL_NAMES: &[&str] = &[BuildChannel::Release.as_str(), BuildChannel::Dev.as_str()];

impl<'de> Deserialize<'de> for BuildChannel {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        BuildChannel::from_name(&name)
            .ok_or_else(|| serde::de::Error::unknown_variant(&name, CHANNEL_NAMES))
    }
}

/// The identity of a build as the daemon's PID file and handshake carry it:
/// its channel and, for a `dev` build, its checkout id.
///
/// Serialized flat (`"channel": "dev", "checkout_id": "…"`), so it can be
/// embedded with `#[serde(flatten)]` into the PID file.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BuildIdentity {
    pub channel: BuildChannel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_id: Option<String>,
}

impl BuildIdentity {
    /// The identity of the running binary.
    pub fn current() -> Self {
        BuildIdentity {
            channel: BUILD_CHANNEL,
            checkout_id: CHECKOUT_ID.map(str::to_owned),
        }
    }
}

/// `channel dev, checkout 0123456789ab` or `channel release`: the fields the
/// version string appends after the build date.
impl fmt::Display for BuildIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "channel {}", self.channel)?;
        if let Some(checkout_id) = &self.checkout_id {
            write!(f, ", checkout {checkout_id}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_release_build_reports_the_plain_version() {
        // Even with git metadata: the channel decides, not the metadata.
        assert_eq!(
            display_version(BuildChannel::Release, "0.6.29", "a1b2c3d", "agents", false),
            "0.6.29"
        );
        assert_eq!(
            display_version(BuildChannel::Release, "0.6.29", "", "", false),
            "0.6.29"
        );
        assert_eq!(
            display_version(BuildChannel::Release, "0.6.29", "a1b2c3d", "", true),
            "0.6.29"
        );
    }

    #[test]
    fn a_dev_build_reports_dev_and_its_metadata() {
        assert_eq!(
            display_version(BuildChannel::Dev, "0.6.29", "", "", false),
            "0.6.29-dev"
        );
        assert_eq!(
            display_version(BuildChannel::Dev, "0.6.29", "a1b2c3d", "light/gate", false),
            "0.6.29-dev+a1b2c3d.light-gate"
        );
        assert_eq!(
            display_version(BuildChannel::Dev, "0.6.29", "a1b2c3d", "agents", true),
            "0.6.29-dev+a1b2c3d.dirty"
        );
    }

    use std::ffi::OsStr;
    use std::fs;

    use super::inputs::*;
    use super::*;

    #[test]
    fn unset_channel_is_dev_and_only_exact_names_parse() {
        assert_eq!(parse_channel(None), Ok(BuildChannel::Dev));
        assert_eq!(
            parse_channel(Some(OsStr::new("release"))),
            Ok(BuildChannel::Release)
        );
        assert_eq!(
            parse_channel(Some(OsStr::new("dev"))),
            Ok(BuildChannel::Dev)
        );
        for invalid in [
            "integration",
            "Release",
            "DEV",
            "",
            " dev",
            "dev\n",
            "stable",
        ] {
            assert_eq!(
                parse_channel(Some(OsStr::new(invalid))),
                Err(BuildInputError::InvalidChannel {
                    value: invalid.to_owned()
                }),
                "{invalid:?} must be refused"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_inputs_are_refused() {
        use std::os::unix::ffi::OsStrExt;
        let raw = OsStr::from_bytes(b"de\xffv");
        assert_eq!(
            parse_channel(Some(raw)),
            Err(BuildInputError::NonUnicodeChannel)
        );
        assert_eq!(
            parse_checkout_revision(Some(raw)),
            Err(BuildInputError::NonUnicodeCheckoutRevision)
        );
    }

    #[test]
    fn invalid_channel_error_names_the_variable_and_value() {
        let message = BuildInputError::InvalidChannel {
            value: "integration".into(),
        }
        .to_string();
        assert!(message.contains("AH_BUILD_CHANNEL"), "{message}");
        assert!(message.contains("\"integration\""), "{message}");
    }

    #[test]
    fn checkout_revisions_must_look_like_revisions() {
        let rev = "0123456789abcdef0123456789abcdef01234567";
        for valid in [
            rev.to_owned(),
            format!("{rev}-dirty"),
            "sha256-AbC+/012=".to_owned(),
        ] {
            assert_eq!(
                parse_checkout_revision(Some(OsStr::new(&valid))),
                Ok(Some(valid.clone()))
            );
        }
        assert_eq!(parse_checkout_revision(None), Ok(None));
        for invalid in ["", "abc def", "abc\n", "a;b", &"a".repeat(257)] {
            assert!(
                matches!(
                    parse_checkout_revision(Some(OsStr::new(invalid))),
                    Err(BuildInputError::InvalidCheckoutRevision { .. })
                ),
                "{invalid:?} must be refused"
            );
        }
    }

    #[test]
    fn source_revision_is_a_full_commit_hash_abbreviated() {
        let sha1 = "0123456789abcdef0123456789abcdef01234567";
        let sha256 = "0123456789abcdef".repeat(4);
        assert_eq!(
            parse_source_revision(Some(OsStr::new(sha1))),
            Ok(Some("0123456789ab".to_owned()))
        );
        assert_eq!(
            parse_source_revision(Some(OsStr::new(&sha256))),
            Ok(Some("0123456789ab".to_owned()))
        );
        assert_eq!(parse_source_revision(None), Ok(None));
        let dirty = format!("{sha1}-dirty");
        let upper = sha1.to_uppercase();
        for invalid in [
            "",
            "0123456789ab",
            "sha256-AbC+/012=",
            &dirty,
            &upper,
            &sha1[..39],
        ] {
            assert!(
                matches!(
                    parse_source_revision(Some(OsStr::new(invalid))),
                    Err(BuildInputError::InvalidSourceRevision { .. })
                ),
                "{invalid:?} must be refused"
            );
        }
    }

    #[test]
    fn checkout_id_is_the_sha256_prefix() {
        // SHA-256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a3...
        // (FIPS 180-2, Appendix B.1).
        assert_eq!(checkout_id_of(b"abc"), "ba7816bf8f01");
        let id = checkout_id_of(b"/some/checkout");
        assert_eq!(id.len(), CHECKOUT_ID_HEX_DIGITS);
        assert!(id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    }

    #[test]
    fn workspace_root_is_the_nearest_manifest_with_a_workspace_table() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("checkout");
        let member = root.join("crates").join("member");
        fs::create_dir_all(&member).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        fs::write(member.join("Cargo.toml"), "[package]\nname = \"member\"\n").unwrap();
        assert_eq!(find_workspace_root(&member), root);

        // A package outside any workspace is its own root.
        let lone = tmp.path().join("lone");
        fs::create_dir_all(&lone).unwrap();
        fs::write(lone.join("Cargo.toml"), "[package]\nname = \"lone\"\n").unwrap();
        assert_eq!(find_workspace_root(&lone), lone);
    }

    #[test]
    fn dev_checkout_id_follows_revision_else_canonical_workspace_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("checkout");
        let member = root.join("crates").join("member");
        fs::create_dir_all(&member).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();

        let from_root = resolve(None, None, &member).unwrap();
        let canonical = fs::canonicalize(&root).unwrap();
        assert_eq!(
            from_root,
            ResolvedBuildInputs {
                channel: BuildChannel::Dev,
                checkout_id: Some(checkout_id_of(canonical.as_os_str().as_encoded_bytes())),
            }
        );

        // Another worktree gets another id; the same worktree reached
        // through a symlink keeps its id.
        let other = tmp.path().join("other");
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("Cargo.toml"), "[workspace]\n").unwrap();
        assert_ne!(resolve(None, None, &other).unwrap(), from_root);
        #[cfg(unix)]
        {
            let link = tmp.path().join("link");
            std::os::unix::fs::symlink(&root, &link).unwrap();
            assert_eq!(resolve(None, None, &link).unwrap(), from_root);
        }

        let rev = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            resolve(None, Some(OsStr::new(rev)), &member).unwrap().checkout_id,
            Some(checkout_id_of(rev.as_bytes()))
        );
    }

    #[test]
    fn release_builds_carry_no_checkout_id_but_still_validate_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve(Some(OsStr::new("release")), None, tmp.path()).unwrap(),
            ResolvedBuildInputs {
                channel: BuildChannel::Release,
                checkout_id: None,
            }
        );
        assert!(matches!(
            resolve(
                Some(OsStr::new("release")),
                Some(OsStr::new("")),
                tmp.path()
            ),
            Err(BuildInputError::InvalidCheckoutRevision { .. })
        ));
    }

    #[test]
    fn identity_serializes_flat_and_round_trips() {
        let dev = BuildIdentity {
            channel: BuildChannel::Dev,
            checkout_id: Some("0123456789ab".into()),
        };
        let json = serde_json::to_value(&dev).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"channel": "dev", "checkout_id": "0123456789ab"})
        );
        assert_eq!(serde_json::from_value::<BuildIdentity>(json).unwrap(), dev);

        let release = BuildIdentity {
            channel: BuildChannel::Release,
            checkout_id: None,
        };
        assert_eq!(
            serde_json::to_value(&release).unwrap(),
            serde_json::json!({"channel": "release"})
        );
        assert!(
            serde_json::from_value::<BuildIdentity>(serde_json::json!({"channel": "integration"}))
                .is_err()
        );
    }

    #[test]
    fn identity_display_is_the_version_string_suffix() {
        let dev = BuildIdentity {
            channel: BuildChannel::Dev,
            checkout_id: Some("0123456789ab".into()),
        };
        assert_eq!(dev.to_string(), "channel dev, checkout 0123456789ab");
        let release = BuildIdentity {
            channel: BuildChannel::Release,
            checkout_id: None,
        };
        assert_eq!(release.to_string(), "channel release");
    }

    #[test]
    fn build_info_version_appends_the_source_revision() {
        assert_eq!(
            build_info_version_of("0.6.29", Some("0123456789ab")),
            "0.6.29+0123456789ab"
        );
        assert_eq!(build_info_version_of("0.6.29", None), "0.6.29");
        // The compiled value is the workspace version, plus the revision
        // exactly when the build was given one.
        let compiled = build_info_version();
        assert!(compiled.starts_with(env!("CARGO_PKG_VERSION")));
        assert_eq!(compiled.contains('+'), SOURCE_REVISION.is_some());
    }

    #[test]
    fn build_info_exposition_is_one_gauge_sample() {
        assert_eq!(
            build_info_exposition_of("daemon", "0.6.29+0123456789ab"),
            "# HELP ah_build_info The running build of an Agent Harbor component; always 1.\n\
             # TYPE ah_build_info gauge\n\
             ah_build_info{component=\"daemon\",version=\"0.6.29+0123456789ab\"} 1\n"
        );
        let compiled = build_info_exposition("llm-proxy");
        assert!(compiled.contains(&format!(
            "ah_build_info{{component=\"llm-proxy\",version=\"{}\"}} 1\n",
            build_info_version()
        )));
    }

    #[test]
    fn compiled_constants_are_consistent() {
        // A dev build always has a checkout id and a release build never does.
        assert_eq!(CHECKOUT_ID.is_some(), BUILD_CHANNEL == BuildChannel::Dev);
        assert_eq!(BuildIdentity::current().channel, BUILD_CHANNEL);
    }
}
