// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared image-discovery helpers.
//!
//! Implements the cloud-agnostic `image_ref` resolution per
//! `specs/Public/Cloud-VM-Base-Images.md §1`:
//!
//! - Canonical name: `agent-harbor-base-<arch>-<version>`.
//! - Rolling alias: `agent-harbor-base-<arch>` → newest non-deprecated.
//!
//! Each adapter calls [`resolve_image_ref`] with its cloud-native
//! catalog (an iterator of [`ImageRecord`]) to translate user-supplied
//! `image_ref` strings into a stable cloud-native id.

use serde::{Deserialize, Serialize};

/// A normalized image record as surfaced by every adapter's image
/// catalog (`DescribeImages` for AWS, `images.list` for GCE, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageRecord {
    /// AH-canonical name (`agent-harbor-base-<arch>-<version>`) or the
    /// cloud-native display name when the image is not AH-published.
    pub name: String,
    /// Cloud-native id (AMI id, GCE image URI, OCI OCID, …).
    pub native_id: String,
    /// Architecture (`x86_64`, `aarch64`).
    pub arch: String,
    /// Channel (`stable`, `edge`, `lts`) — extracted from the cloud's
    /// tag/label store, or `"unknown"` when the cloud doesn't expose
    /// one.
    pub channel: String,
    /// Version tag (e.g. `2026.06.10`) — parsed from the name.
    pub version: Option<String>,
    /// Whether the cloud marks this image as deprecated.
    pub deprecated: bool,
}

/// Caller-supplied query for [`resolve_image_ref`].
#[derive(Debug, Clone)]
pub struct ImageQuery {
    /// The `image_ref` the user typed (`agent-harbor-base-x86_64`,
    /// `agent-harbor-base-x86_64-2026.06.10`, or `agent-harbor-base-x86_64@edge`).
    pub image_ref: String,
    /// Required architecture; ignored for fully-qualified
    /// `agent-harbor-base-<arch>-<version>` queries.
    pub arch: Option<String>,
}

impl ImageQuery {
    /// Parse the `image_ref` into (base, channel) parts.
    pub fn channel(&self) -> &str {
        if let Some((_, ch)) = self.image_ref.split_once('@') {
            ch
        } else {
            "stable"
        }
    }

    /// Strip the `@channel` suffix.
    pub fn base_name(&self) -> &str {
        self.image_ref.split('@').next().unwrap_or(&self.image_ref)
    }

    /// True iff the query is a fully-qualified
    /// `agent-harbor-base-<arch>-<version>` reference (not an alias).
    pub fn is_fully_qualified(&self) -> bool {
        // Count trailing dash-separated segments after `base-<arch>`.
        // `agent-harbor-base-x86_64-2026.06.10` → version tail present.
        // `agent-harbor-base-x86_64` → no version tail.
        let s = self.base_name();
        let prefix = "agent-harbor-base-";
        if let Some(rest) = s.strip_prefix(prefix) {
            // arch may itself contain underscores ("x86_64"); split off
            // the LAST dash to detect a trailing version.
            if let Some((arch_part, _version_part)) = rest.rsplit_once('-') {
                // If `arch_part` matches a known arch with no further
                // dashes the rest is a version.
                return matches!(arch_part, "x86_64" | "aarch64" | "riscv64");
            }
        }
        false
    }
}

/// Resolve an [`ImageQuery`] against an iterator of cloud-native
/// [`ImageRecord`]s. Returns the picked record or `None` if no record
/// matches.
///
/// Resolution rules (per `Cloud-VM-Base-Images.md §1.1`):
///
/// - If `image_ref` is fully qualified, return the exact match
///   (ignoring the channel).
/// - Else filter by the requested channel (default `stable`) and the
///   requested arch, then pick the newest by version-string
///   lexicographic ordering on the normalized `YYYY.MM.DD[.HHMM]` form.
/// - Deprecated images are excluded UNLESS the query is fully qualified
///   (operators pinning to a specific version may want to launch a
///   deprecated image).
pub fn resolve_image_ref(
    query: &ImageQuery,
    catalog: impl IntoIterator<Item = ImageRecord>,
) -> Option<ImageRecord> {
    let mut matches: Vec<ImageRecord> = catalog.into_iter().collect();

    if query.is_fully_qualified() {
        let base = query.base_name();
        return matches.into_iter().find(|r| r.name == base);
    }

    let want_channel = query.channel();
    let want_arch = query.arch.as_deref();
    matches.retain(|r| {
        if r.deprecated {
            return false;
        }
        if !r.channel.eq_ignore_ascii_case(want_channel) {
            return false;
        }
        if let Some(arch) = want_arch {
            if !r.arch.eq_ignore_ascii_case(arch) {
                return false;
            }
        }
        true
    });

    // Sort descending by version (None last).
    matches.sort_by(|a, b| match (&a.version, &b.version) {
        (Some(av), Some(bv)) => bv.cmp(av),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    matches.into_iter().next()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(
        name: &str,
        native: &str,
        arch: &str,
        channel: &str,
        ver: &str,
        dep: bool,
    ) -> ImageRecord {
        ImageRecord {
            name: name.to_string(),
            native_id: native.to_string(),
            arch: arch.to_string(),
            channel: channel.to_string(),
            version: Some(ver.to_string()),
            deprecated: dep,
        }
    }

    #[test]
    fn fully_qualified_returns_exact_match() {
        let catalog = vec![
            rec(
                "agent-harbor-base-x86_64-2026.06.01",
                "ami-old",
                "x86_64",
                "stable",
                "2026.06.01",
                true,
            ),
            rec(
                "agent-harbor-base-x86_64-2026.06.10",
                "ami-new",
                "x86_64",
                "stable",
                "2026.06.10",
                false,
            ),
        ];
        let q = ImageQuery {
            image_ref: "agent-harbor-base-x86_64-2026.06.01".to_string(),
            arch: Some("x86_64".to_string()),
        };
        let r = resolve_image_ref(&q, catalog).unwrap();
        // Even though the older image is deprecated, the fully-
        // qualified query returns it.
        assert_eq!(r.native_id, "ami-old");
    }

    #[test]
    fn alias_picks_newest_non_deprecated() {
        let catalog = vec![
            rec(
                "agent-harbor-base-x86_64-2026.05.01",
                "ami-old",
                "x86_64",
                "stable",
                "2026.05.01",
                false,
            ),
            rec(
                "agent-harbor-base-x86_64-2026.06.10",
                "ami-new",
                "x86_64",
                "stable",
                "2026.06.10",
                false,
            ),
            rec(
                "agent-harbor-base-x86_64-2026.06.15",
                "ami-dep",
                "x86_64",
                "stable",
                "2026.06.15",
                true,
            ),
        ];
        let q = ImageQuery {
            image_ref: "agent-harbor-base-x86_64".to_string(),
            arch: Some("x86_64".to_string()),
        };
        let r = resolve_image_ref(&q, catalog).unwrap();
        assert_eq!(r.native_id, "ami-new", "should skip deprecated");
    }

    #[test]
    fn channel_filter_works() {
        let catalog = vec![
            rec(
                "agent-harbor-base-x86_64-2026.06.05",
                "ami-stable",
                "x86_64",
                "stable",
                "2026.06.05",
                false,
            ),
            rec(
                "agent-harbor-base-x86_64-2026.06.10",
                "ami-edge",
                "x86_64",
                "edge",
                "2026.06.10",
                false,
            ),
        ];
        let q = ImageQuery {
            image_ref: "agent-harbor-base-x86_64@edge".to_string(),
            arch: Some("x86_64".to_string()),
        };
        let r = resolve_image_ref(&q, catalog).unwrap();
        assert_eq!(r.native_id, "ami-edge");
    }

    #[test]
    fn arch_filter_works() {
        let catalog = vec![
            rec(
                "agent-harbor-base-x86_64-2026.06.10",
                "ami-x86",
                "x86_64",
                "stable",
                "2026.06.10",
                false,
            ),
            rec(
                "agent-harbor-base-aarch64-2026.06.10",
                "ami-arm",
                "aarch64",
                "stable",
                "2026.06.10",
                false,
            ),
        ];
        let q = ImageQuery {
            image_ref: "agent-harbor-base-aarch64".to_string(),
            arch: Some("aarch64".to_string()),
        };
        let r = resolve_image_ref(&q, catalog).unwrap();
        assert_eq!(r.native_id, "ami-arm");
    }

    #[test]
    fn is_fully_qualified_detects_versions() {
        let q = ImageQuery {
            image_ref: "agent-harbor-base-x86_64-2026.06.10".to_string(),
            arch: None,
        };
        assert!(q.is_fully_qualified());
        let q2 = ImageQuery {
            image_ref: "agent-harbor-base-x86_64".to_string(),
            arch: None,
        };
        assert!(!q2.is_fully_qualified());
    }
}
