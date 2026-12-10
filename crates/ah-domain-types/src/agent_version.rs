// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading a third-party agent's reported version and checking it against a
//! verified range.
//!
//! Every version-pinned claim Agent Harbor makes about a third-party agent —
//! a hook contract, a background stream-watching tool
//! (`specs/Agent-Notification-Channel.md` § "Per-agent support") — holds for
//! the versions it was checked against, and a version outside that range
//! **degrades** rather than assuming the claim still holds
//! (`specs/3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md`).
//! The launcher reads the version from `<agent> --version`; the LLM API proxy
//! reads it from the request's `User-Agent`. Both compare it here, so the two
//! never disagree about what "inside the range" means.

/// Parse an agent's reported version: the first whitespace-separated token
/// that is a SemVer version once a leading `v` is dropped (`codex-cli 0.162.1`,
/// `v3.0.71`, `2.1.272 (Claude Code)`, `0.66.0-nightly.20261013.g204db94ae`).
/// Build metadata is ignored, as SemVer precedence ignores it.
///
/// A date-stamped release (`2026.09.28-64d2043`, Cursor CLI's scheme: the
/// release date and a commit hash) is read as the version
/// `year.month.day`, so releases compare by date; the commit hash names the
/// build of that date and is dropped. Its zero-padded month and day are not
/// SemVer, which is why it needs its own reading.
///
/// A version can end a sentence: GitHub Copilot CLI 1.0.40 answers
/// `--version` with `GitHub Copilot CLI 1.0.40.`. When no token is a version,
/// the tokens are read again with one full stop removed from the end of each,
/// so the sentence-final version is read. Only one stop is removed, and only
/// on that second reading, so `1.0.40..` and `1.0.` stay unreadable and a
/// token that is a version as written is always preferred
/// (`specs/Agent-Session-Supervision.md` § SS-7: the capability is selected
/// from the version a probe of the actual binary reports).
pub fn parse_agent_version(raw: &str) -> Option<semver::Version> {
    raw.split_whitespace().find_map(parse_version_token).or_else(|| {
        raw.split_whitespace()
            .map(|token| token.strip_suffix('.').unwrap_or(token))
            .find_map(parse_version_token)
    })
}

/// One whitespace-separated token as a version: a date-stamped release or a
/// SemVer version, after a leading `v` is dropped; build metadata is ignored.
fn parse_version_token(token: &str) -> Option<semver::Version> {
    let token = token.trim_start_matches('v');
    if let Some(version) = parse_date_version(token) {
        return Some(version);
    }
    let mut version = semver::Version::parse(token).ok()?;
    version.build = semver::BuildMetadata::EMPTY;
    Some(version)
}

/// `YYYY.MM.DD` or `YYYY.MM.DD-<hex commit>` as `YYYY.M.D`.
fn parse_date_version(token: &str) -> Option<semver::Version> {
    let (date, commit) = match token.split_once('-') {
        Some((date, commit)) => (date, Some(commit)),
        None => (token, None),
    };
    if commit.is_some_and(|commit| {
        commit.is_empty() || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return None;
    }
    let mut parts = date.split('.');
    let (year, month, day) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return None;
    }
    let (year, month, day) = (
        year.parse::<u64>().ok()?,
        month.parse::<u64>().ok()?,
        day.parse::<u64>().ok()?,
    );
    ((1..=12).contains(&month) && (1..=31).contains(&day))
        .then(|| semver::Version::new(year, month, day))
}

/// The version a `User-Agent` header names for `product`: the token
/// `<product>/<version>` (RFC 9110 §10.1.5 product tokens), e.g.
/// `claude-cli/2.1.272 (external, cli)` for product `claude-cli`.
///
/// `None` when no token names the product or its version does not parse —
/// which every caller treats as "not verified", never as "verified".
///
/// <https://www.rfc-editor.org/rfc/rfc9110#section-10.1.5>
pub fn user_agent_product_version(user_agent: &str, product: &str) -> Option<semver::Version> {
    user_agent.split_whitespace().find_map(|token| {
        let (name, version) = token.split_once('/')?;
        if !name.eq_ignore_ascii_case(product) {
            return None;
        }
        parse_agent_version(version)
    })
}

/// Whether `version` lies inside the inclusive range `first..=last`; the error
/// is a sentence saying why not (including a range that does not parse, which
/// is a bug in the table that declared it and must refuse rather than pass).
pub fn check_version_in_range(
    version: &semver::Version,
    first: &str,
    last: &str,
) -> Result<(), String> {
    let range = format!("{first}..={last}");
    let (Some(first), Some(last)) = (parse_agent_version(first), parse_agent_version(last)) else {
        return Err(format!("the verified range {range} does not parse"));
    };
    if *version < first || *version > last {
        return Err(format!("{version} is outside the verified range {range}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_out_of_version_banners() {
        assert_eq!(
            parse_agent_version("codex-cli 0.162.1"),
            Some(semver::Version::new(0, 162, 1))
        );
        assert_eq!(
            parse_agent_version("2.1.272 (Claude Code)"),
            Some(semver::Version::new(2, 1, 272))
        );
        assert_eq!(
            parse_agent_version("v3.0.71"),
            Some(semver::Version::new(3, 0, 71))
        );
        assert_eq!(parse_agent_version("0.64"), None);
        // Cursor CLI's date-stamped releases compare by date.
        assert_eq!(
            parse_agent_version("cursor-agent version 2026.09.28-64d2043"),
            Some(semver::Version::new(2026, 9, 28))
        );
        assert_eq!(
            parse_agent_version("2026.01.17"),
            Some(semver::Version::new(2026, 1, 17))
        );
        assert_eq!(parse_agent_version("2026.13.01-abc"), None);
        assert_eq!(parse_agent_version("2026.09.28-not-hex"), None);
        assert_eq!(parse_agent_version(""), None);
    }

    /// A version that ends a sentence is read without its full stop: GitHub
    /// Copilot CLI 1.0.40 answers `--version` with `GitHub Copilot CLI
    /// 1.0.40.`. Only one stop is removed, so `1.0.40..` and `1.0.` stay
    /// unreadable.
    #[test]
    fn test_a_version_that_ends_a_sentence_is_read_by_parse_agent_version() {
        assert_eq!(
            parse_agent_version(
                "GitHub Copilot CLI 1.0.40.\nRun 'copilot update' to check for updates."
            ),
            Some(semver::Version::new(1, 0, 40))
        );
        assert_eq!(
            parse_agent_version("codex-cli 0.154.0"),
            Some(semver::Version::new(0, 154, 0))
        );
        assert_eq!(parse_agent_version("GitHub Copilot CLI 1.0.40.."), None);
        assert_eq!(parse_agent_version("GitHub Copilot CLI 1.0."), None);
        assert_eq!(parse_agent_version("1.0"), None);
    }

    #[test]
    fn user_agent_product_tokens_name_the_requesting_agent() {
        let ua = "claude-cli/2.1.272 (external, cli)";
        assert_eq!(
            user_agent_product_version(ua, "claude-cli"),
            Some(semver::Version::new(2, 1, 272))
        );
        assert_eq!(user_agent_product_version(ua, "codex"), None);
        assert_eq!(
            user_agent_product_version("node-fetch/1.0 claude-cli/x.y", "claude-cli"),
            None
        );
        assert_eq!(user_agent_product_version("", "claude-cli"), None);
    }

    #[test]
    fn ranges_are_inclusive_and_a_malformed_range_refuses() {
        let version = semver::Version::new(2, 1, 272);
        assert!(check_version_in_range(&version, "2.1.140", "2.1.300").is_ok());
        assert!(check_version_in_range(&version, "2.1.272", "2.1.272").is_ok());
        let error = check_version_in_range(&version, "2.1.273", "2.1.300").unwrap_err();
        assert!(error.contains("outside"), "{error}");
        let error = check_version_in_range(&version, "2.1", "2.1.300").unwrap_err();
        assert!(error.contains("does not parse"), "{error}");
    }
}
