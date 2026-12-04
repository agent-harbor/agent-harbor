// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Versions, as `install/install.ps1` reads and compares them
//! (`Test-AhVersionFormat`, `Compare-AhVersion`). The update is offered only
//! when the feed's version compares greater than the installed one, by the
//! script's rule (specs/Packaging.md, "Windows Updates", **Source**).

use std::cmp::Ordering;

fn is_number_without_leading_zero(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
}

fn is_identifier(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `Test-AhVersionFormat`: `latest`, or a release version with an optional
/// `v` and an optional pre-release suffix, matched case-sensitively and to
/// the end of the text (`\z`):
/// `^(latest|v?(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?)\z`.
pub fn is_version_format(version: &str) -> bool {
    if version == "latest" {
        return true;
    }
    let v = version.strip_prefix('v').unwrap_or(version);
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let numbers: Vec<&str> = core.split('.').collect();
    if numbers.len() != 3 || !numbers.iter().all(|n| is_number_without_leading_zero(n)) {
        return false;
    }
    match pre {
        None => true,
        Some(p) => p.split('.').all(is_identifier),
    }
}

/// .NET's `[int]::TryParse` with the default `NumberStyles.Integer`:
/// optional surrounding white space (U+0009–U+000D, U+0020), an optional
/// sign, ASCII digits, within `Int32`; anything else fails (and the script
/// then uses 0).
fn dotnet_try_parse_int(s: &str) -> Option<i32> {
    let white = |c: char| c == ' ' || ('\u{9}'..='\u{d}').contains(&c);
    let t = s.trim_matches(white);
    let (negative, digits) = if let Some(d) = t.strip_prefix('-') {
        (true, d)
    } else if let Some(d) = t.strip_prefix('+') {
        (false, d)
    } else {
        (false, t)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value: i64 = 0;
    for b in digits.bytes() {
        value = value * 10 + i64::from(b - b'0');
        if value > i64::from(i32::MAX) + 1 {
            return None;
        }
    }
    let value = if negative { -value } else { value };
    i32::try_from(value).ok()
}

/// The first three numbers of a version, as `Compare-AhVersion` reads them:
/// leading `v`s dropped, the part before the first `-`, split on `.`, each
/// part parsed as an integer or taken as 0, padded with zeros.
pub fn version_numbers(version: &str) -> [i32; 3] {
    let core = version.trim_start_matches('v').split('-').next().unwrap_or("");
    let mut out = [0i32; 3];
    for (slot, part) in out.iter_mut().zip(core.split('.')) {
        *slot = dotnet_try_parse_int(part).unwrap_or(0);
    }
    out
}

/// `Compare-AhVersion`: compares two versions by their first three numbers
/// (MSI versions have no pre-release part, so `0.7.0-rc.1` and `0.7.0`
/// compare equal).
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    version_numbers(left).cmp(&version_numbers(right))
}

/// `compare_versions` as the script returns it: -1, 0 or 1.
pub fn compare_versions_sign(left: &str, right: &str) -> i32 {
    match compare_versions(left, right) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_format_matches_the_script() {
        for ok in [
            "latest",
            "0.7.0",
            "v0.7.0",
            "10.20.30",
            "0.7.0-rc",
            "0.7.0-rc.1",
            "1.2.3-a.b.C9",
        ] {
            assert!(is_version_format(ok), "{ok}");
        }
        for bad in [
            "",
            "Latest",
            "LATEST",
            "vlatest",
            "0.7",
            "0.7.0.1",
            "00.7.0",
            "0.07.0",
            "V0.7.0",
            "vv0.7.0",
            "0.7.0-",
            "0.7.0-rc.",
            "0.7.0-rc..1",
            "0.7.0-rc_1",
            "0.7.0+build",
            "0.7.0\n",
            " 0.7.0",
            "-1.0.0",
        ] {
            assert!(!is_version_format(bad), "{bad:?}");
        }
    }

    #[test]
    fn comparison_uses_the_first_three_numbers() {
        assert_eq!(compare_versions_sign("0.7.0", "0.7.1"), -1);
        assert_eq!(compare_versions_sign("0.7.1", "0.7.0"), 1);
        assert_eq!(compare_versions_sign("0.7.0", "0.7.0"), 0);
        assert_eq!(compare_versions_sign("0.7.0-rc.1", "0.7.0"), 0);
        assert_eq!(compare_versions_sign("v0.7.0", "0.7.0"), 0);
        assert_eq!(compare_versions_sign("vv0.7.0", "0.7.0"), 0);
        assert_eq!(compare_versions_sign("0.7.0.5", "0.7.0"), 0);
        assert_eq!(compare_versions_sign("0.10.0", "0.9.9"), 1);
        assert_eq!(compare_versions_sign("1", "1.0.0"), 0);
        assert_eq!(compare_versions_sign("1.x.3", "1.0.3"), 0);
        assert_eq!(compare_versions_sign("", "0.0.0"), 0);
        assert_eq!(compare_versions_sign("1..2", "1.0.2"), 0);
        assert_eq!(compare_versions_sign("1. 2 .3", "1.2.3"), 0);
        assert_eq!(compare_versions_sign("1.+2.3", "1.2.3"), 0);
        // Out of Int32's range: not a number, so 0.
        assert_eq!(compare_versions_sign("99999999999.0.0", "0.0.0"), 0);
        assert_eq!(compare_versions_sign("2147483647.0.0", "0.0.0"), 1);
    }

    #[test]
    fn int_parsing_matches_dotnet() {
        assert_eq!(dotnet_try_parse_int("12"), Some(12));
        assert_eq!(dotnet_try_parse_int(" 12\t"), Some(12));
        assert_eq!(dotnet_try_parse_int("+12"), Some(12));
        assert_eq!(dotnet_try_parse_int("-2147483648"), Some(i32::MIN));
        assert_eq!(dotnet_try_parse_int("2147483648"), None);
        assert_eq!(dotnet_try_parse_int(""), None);
        assert_eq!(dotnet_try_parse_int("+"), None);
        assert_eq!(dotnet_try_parse_int("1 2"), None);
        assert_eq!(dotnet_try_parse_int("１"), None);
    }
}
