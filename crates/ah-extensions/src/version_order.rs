// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Release ordering for Extension versions: Semantic Versioning 2.0.0
//! precedence (<https://semver.org/#spec-item-11>).
//!
//! A registry used to sort its versions as strings, so `9.0.0` came after
//! `10.0.0`: "the latest version" could be an old one, and nothing could tell
//! an install that went backwards. Versions now compare by SemVer precedence:
//!
//! - major, minor and patch compare numerically (of any length: a numeric
//!   identifier is compared by length, then digit by digit, so no value
//!   overflows);
//! - a pre-release sorts before its release; pre-release identifiers compare
//!   left to right, numeric ones numerically and below alphanumeric ones,
//!   which compare in ASCII order, and a longer list wins a tie;
//! - build metadata (`+…`) never affects precedence.
//!
//! A version that is not SemVer 2.0.0 (`1.0`, `v1.0.0`, `01.0.0`) has no
//! precedence. [`compare`] returns `None` for it, which a caller deciding
//! whether an install goes backwards must read as "cannot tell" and refuse
//! without an explicit approval; [`sort_versions`] places such versions
//! before every SemVer one, in byte order, so the highest SemVer version of a
//! list is always its last.

use std::cmp::Ordering;

use crate::update_policy::ReleaseRelation;

/// The precedence-bearing parts of a SemVer 2.0.0 version. Build metadata is
/// validated and then dropped: it never affects precedence.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SemVer<'a> {
    major: &'a str,
    minor: &'a str,
    patch: &'a str,
    pre_release: Vec<&'a str>,
}

impl<'a> SemVer<'a> {
    /// Parse `text` per the SemVer 2.0.0 grammar
    /// (<https://semver.org/#backusnaur-form-grammar-for-valid-semver-versions>),
    /// or `None`.
    fn parse(text: &'a str) -> Option<Self> {
        let (rest, build) = match text.split_once('+') {
            Some((rest, build)) => (rest, Some(build)),
            None => (text, None),
        };
        if let Some(build) = build {
            if !build.split('.').all(is_identifier) {
                return None;
            }
        }
        // The version core holds no '-', so the first one starts the
        // pre-release, which may itself contain hyphens.
        let (core, pre_release) = match rest.split_once('-') {
            Some((core, pre_release)) => (core, Some(pre_release)),
            None => (rest, None),
        };
        let mut parts = core.split('.');
        let major = numeric_identifier(parts.next()?)?;
        let minor = numeric_identifier(parts.next()?)?;
        let patch = numeric_identifier(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        let pre_release = match pre_release {
            None => Vec::new(),
            Some(pre_release) => {
                let identifiers: Vec<&str> = pre_release.split('.').collect();
                for identifier in &identifiers {
                    if !is_identifier(identifier)
                        || (is_numeric(identifier) && numeric_identifier(identifier).is_none())
                    {
                        return None;
                    }
                }
                identifiers
            }
        };
        Some(Self {
            major,
            minor,
            patch,
            pre_release,
        })
    }

    /// SemVer precedence (spec item 11).
    fn precedence(&self, other: &Self) -> Ordering {
        compare_numeric(self.major, other.major)
            .then_with(|| compare_numeric(self.minor, other.minor))
            .then_with(|| compare_numeric(self.patch, other.patch))
            .then_with(
                || match (self.pre_release.is_empty(), other.pre_release.is_empty()) {
                    (true, true) => Ordering::Equal,
                    // A release outranks any of its pre-releases.
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => compare_pre_release(&self.pre_release, &other.pre_release),
                },
            )
    }
}

/// `[0-9A-Za-z-]+`: an identifier of a pre-release or of build metadata.
fn is_identifier(identifier: &str) -> bool {
    !identifier.is_empty()
        && identifier.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn is_numeric(identifier: &str) -> bool {
    !identifier.is_empty() && identifier.bytes().all(|byte| byte.is_ascii_digit())
}

/// A numeric identifier: digits, with no leading zero unless it is `0`.
fn numeric_identifier(identifier: &str) -> Option<&str> {
    (is_numeric(identifier) && (identifier == "0" || !identifier.starts_with('0')))
        .then_some(identifier)
}

/// Compare two numeric identifiers without parsing them into a bounded
/// integer: with no leading zeros, the longer one is the larger.
fn compare_numeric(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn compare_pre_release(a: &[&str], b: &[&str]) -> Ordering {
    for (left, right) in a.iter().zip(b) {
        let ordering = match (is_numeric(left), is_numeric(right)) {
            (true, true) => compare_numeric(left, right),
            // Numeric identifiers have lower precedence than alphanumeric.
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => left.cmp(right),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    a.len().cmp(&b.len())
}

/// Whether `version` is a SemVer 2.0.0 version.
pub fn is_semver(version: &str) -> bool {
    SemVer::parse(version).is_some()
}

/// The SemVer precedence of `a` relative to `b`, or `None` when either is not
/// a SemVer 2.0.0 version. Versions differing only in build metadata are
/// `Equal`.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(SemVer::parse(a)?.precedence(&SemVer::parse(b)?))
}

/// Sort `versions` ascending by release order: versions that are not SemVer
/// first, in byte order, then SemVer versions by precedence (ties, which
/// differ only in build metadata, in byte order). The order is total, so the
/// last element is the highest SemVer version whenever the list has one.
pub fn sort_versions(versions: &mut [String]) {
    versions.sort_by(|a, b| match (SemVer::parse(a), SemVer::parse(b)) {
        (Some(left), Some(right)) => left.precedence(&right).then_with(|| a.cmp(b)),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (None, None) => a.cmp(b),
    });
}

/// How `candidate` relates to `installed`: [`ReleaseRelation::Upgrade`] when it
/// is strictly newer, [`ReleaseRelation::Downgrade`] when strictly older, and
/// [`ReleaseRelation::Unknown`] when the two have equal precedence or either
/// is not SemVer (no automated update may then proceed).
pub fn release_relation(installed: &str, candidate: &str) -> ReleaseRelation {
    match compare(candidate, installed) {
        Some(Ordering::Greater) => ReleaseRelation::Upgrade,
        Some(Ordering::Less) => ReleaseRelation::Downgrade,
        Some(Ordering::Equal) | None => ReleaseRelation::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The precedence chain of SemVer 2.0.0 spec item 11, plus numeric
    /// identifiers of different lengths, ascending.
    const ASCENDING: &[&str] = &[
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
        "2.0.0",
        "2.1.0",
        "2.1.1",
        "9.0.0",
        "10.0.0",
        "10.0.10",
        "99999999999999999999999.0.0",
    ];

    #[test]
    fn version_order_follows_semver_precedence() {
        for (index, lower) in ASCENDING.iter().enumerate() {
            for higher in &ASCENDING[index + 1..] {
                assert_eq!(
                    compare(lower, higher),
                    Some(Ordering::Less),
                    "{lower} < {higher}"
                );
                assert_eq!(
                    compare(higher, lower),
                    Some(Ordering::Greater),
                    "{higher} > {lower}"
                );
            }
            assert_eq!(compare(lower, lower), Some(Ordering::Equal));
        }
        assert_eq!(
            compare("1.0.0+build.7", "1.0.0+other"),
            Some(Ordering::Equal)
        );
        assert_eq!(
            compare("1.0.0-rc.1+build", "1.0.0-rc.1"),
            Some(Ordering::Equal)
        );
    }

    #[test]
    fn version_order_rejects_what_is_not_semver() {
        for invalid in [
            "",
            "1",
            "1.0",
            "1.0.0.0",
            "v1.0.0",
            "01.0.0",
            "1.00.0",
            "1.0.0-",
            "1.0.0-01",
            "1.0.0-a..b",
            "1.0.0+",
            "1.0.0+a..b",
            "1.0.0-a_b",
            " 1.0.0",
            "-1.0.0",
        ] {
            assert!(!is_semver(invalid), "{invalid:?} is not SemVer");
            assert_eq!(
                compare(invalid, "1.0.0"),
                None,
                "{invalid:?} has no precedence"
            );
        }
        assert!(is_semver("1.0.0-0.3.7"));
        assert!(is_semver("1.0.0-x-y-z.--"));
        assert!(is_semver("1.0.0+20130313144700"));
        assert!(is_semver("1.0.0-alpha+001"));
    }

    #[test]
    fn version_order_sorts_semver_last_and_highest_last() {
        let mut versions: Vec<String> = ["10.0.0", "9.0.0", "1.0", "2.0.0-rc.1", "2.0.0", "abc"]
            .into_iter()
            .map(String::from)
            .collect();
        sort_versions(&mut versions);
        assert_eq!(
            versions,
            ["1.0", "abc", "2.0.0-rc.1", "2.0.0", "9.0.0", "10.0.0"]
        );
    }

    #[test]
    fn version_order_release_relation() {
        assert_eq!(
            release_relation("9.0.0", "10.0.0"),
            ReleaseRelation::Upgrade
        );
        assert_eq!(
            release_relation("10.0.0", "9.0.0"),
            ReleaseRelation::Downgrade
        );
        assert_eq!(
            release_relation("1.0.0", "1.0.0+rebuild"),
            ReleaseRelation::Unknown
        );
        assert_eq!(release_relation("1.0", "2.0"), ReleaseRelation::Unknown);
    }
}
