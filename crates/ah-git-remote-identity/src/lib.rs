// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The canonical identity of a Git remote.
//!
//! Every spelling Git accepts for one network repository
//! (`git@github.com:org/repo.git`, `https://github.com/org/repo`,
//! `ssh://git@github.com:22/org/repo.git`, …) has one canonical `host/path`
//! form ([`canonicalize_remote`]). Two consumers rely on it agreeing with
//! itself forever:
//!
//! - badge attribution hashes it into a repository fingerprint
//!   (`ah_badge_attribution::identity`, `specs/Public-Telemetry-Badges.md`
//!   § "Privacy-Preserving Repository Fingerprint"), so changing the
//!   canonicalization changes every fingerprint already recorded;
//! - the repository state fetcher identifies remotes by it, so two checkouts
//!   naming one repository by SSH and by HTTPS share one mirror
//!   (`specs/Repository-State-Fetcher.md` § "Terms").
//!
//! It lives in this std-only crate, moved verbatim from
//! `ah-badge-attribution` (which re-exports it), so the fetcher does not
//! depend on the badges crate. [`redact_user_info`] produces the form of a
//! URL that may be stored and logged, and [`redact_user_info_in_text`] the
//! form of free text (a Git error message) naming URLs.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used)]

/// Canonicalize a Git remote URL to `host/path`, or `None` when the remote is
/// not a network repository (a local path or `file://` URL, whose spelling is
/// machine-specific and so cannot identify a repository across machines).
///
/// The forms Git accepts (<https://git-scm.com/docs/git-clone#_git_urls>):
///
/// - `scheme://[user[:password]@]host[:port]/path` for `ssh`, `git`, `http`,
///   `https`, `ftp(s)` and `git+ssh`/`ssh+git`;
/// - the scp-like `[user@]host:path` (no scheme, no slash before the colon).
///
/// Normalization: the scheme, user info and port are dropped; the host and
/// path are lowercased (GitHub, GitLab and Gitea resolve owner and repository
/// names case-insensitively); a leading `/` or `~/`, a trailing `/` and a
/// trailing `.git` are removed; repeated slashes collapse. A path with a `..`
/// or `.` segment, or with no segment at all, is refused.
pub fn canonicalize_remote(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.chars().any(char::is_whitespace) {
        return None;
    }
    let (authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "ssh" | "git" | "http" | "https" | "ftp" | "ftps" | "git+ssh" | "ssh+git"
        ) {
            return None;
        }
        match rest.split_once('/') {
            Some((authority, path)) => (authority, path),
            None => return None,
        }
    } else {
        // scp-like syntax: a colon before any slash. A Windows drive path
        // (`C:\repo`, `C:/repo`) and anything with a slash first is local.
        let colon = url.find(':')?;
        if url[..colon].contains('/') || colon == 1 {
            return None;
        }
        (&url[..colon], &url[colon + 1..])
    };
    let host = strip_port(strip_user_info(authority))?.to_ascii_lowercase();
    if host.is_empty() || host.contains(['/', '\\']) {
        return None;
    }
    let path = canonical_path(path)?;
    Some(format!("{host}/{path}"))
}

/// Drop `user[:password]@` from an authority.
fn strip_user_info(authority: &str) -> &str {
    authority.rsplit_once('@').map_or(authority, |(_, host)| host)
}

/// Drop a `:port` from a host (keeping a bracketed IPv6 literal intact).
fn strip_port(host: &str) -> Option<&str> {
    if let Some(rest) = host.strip_prefix('[') {
        let (literal, _) = rest.split_once(']')?;
        return Some(literal);
    }
    match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => Some(name),
        Some(_) => None,
        None => Some(host),
    }
}

/// Normalize a repository path: lowercase, no leading `/` or `~`, no trailing
/// `/` or `.git`, single slashes, no dot segments.
fn canonical_path(path: &str) -> Option<String> {
    let path = path.trim_start_matches('/');
    let path = path.strip_prefix("~/").unwrap_or(path);
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() || segments.iter().any(|s| matches!(*s, "." | "..")) {
        return None;
    }
    let mut joined = segments.join("/").to_ascii_lowercase();
    if let Some(stripped) = joined.strip_suffix(".git") {
        joined = stripped.trim_end_matches('/').to_string();
    }
    if joined.is_empty() {
        return None;
    }
    Some(joined)
}

/// `url` with its user info removed, for storing and logging: a credential
/// embedded in a remote URL (`https://user:token@host/…`) is used by Git but
/// never written down (`specs/Repository-State-Fetcher.md` § "Privacy").
///
/// For `scheme://user[:password]@host/…` the whole `user[:password]@` is
/// dropped. For the scp-like `user@host:path` only a password could be a
/// secret and that syntax has none, but the user is dropped too, so both
/// forms read the same way. A local path is returned unchanged.
pub fn redact_user_info(url: &str) -> String {
    if let Some((scheme, rest)) = url.split_once("://") {
        let (authority, path) = match rest.find('/') {
            Some(slash) => rest.split_at(slash),
            None => (rest, ""),
        };
        return format!("{scheme}://{}{path}", strip_user_info(authority));
    }
    // scp-like `[user@]host:path`: a colon before any slash, and not a
    // one-letter Windows drive.
    if let Some(colon) = url.find(':') {
        let head = &url[..colon];
        if !head.contains('/') && colon != 1 {
            return format!("{}{}", strip_user_info(head), &url[colon..]);
        }
    }
    url.to_string()
}

/// `text` with the user info removed from every `scheme://user[:password]@host`
/// URL in it (the redaction [`redact_user_info`] applies to one URL), for
/// free text such as Git's error messages. The authority ends at the first
/// `/`, whitespace or quote after `://`; within it, everything up to the last
/// `@` is dropped.
pub fn redact_user_info_in_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("://") {
        let (head, tail) = rest.split_at(index + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || matches!(c, '\'' | '"' | '`'))
            .unwrap_or(tail.len());
        let (authority, after) = tail.split_at(end);
        out.push_str(authority.rsplit_once('@').map_or(authority, |(_, host)| host));
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_and_https_spellings_canonicalize_identically() {
        let expected = Some("github.com/org/repo".to_string());
        for url in [
            "git@github.com:org/repo.git",
            "git@github.com:org/repo",
            "https://github.com/org/repo",
            "https://github.com/org/repo.git",
            "https://github.com/org/repo/",
            "https://user:token@github.com/org/repo.git",
            "ssh://git@github.com/org/repo.git",
            "ssh://git@github.com:22/org/repo.git",
            "git://github.com/org/repo.git",
            "HTTPS://GitHub.com/Org/Repo.git",
            "git+ssh://git@github.com/org//repo.git",
        ] {
            assert_eq!(canonicalize_remote(url), expected, "{url}");
        }
    }

    #[test]
    fn nested_gitlab_groups_keep_every_segment() {
        assert_eq!(
            canonicalize_remote("git@gitlab.com:group/sub/project.git").as_deref(),
            Some("gitlab.com/group/sub/project")
        );
        assert_eq!(
            canonicalize_remote("https://gitlab.example.org:8443/group/sub/project").as_deref(),
            Some("gitlab.example.org/group/sub/project")
        );
    }

    #[test]
    fn local_and_malformed_remotes_have_no_canonical_form() {
        for url in [
            "",
            "/srv/git/repo.git",
            "../repo",
            "file:///srv/git/repo.git",
            "C:\\repos\\project",
            "C:/repos/project",
            "https://github.com",
            "https://github.com/",
            "git@github.com:",
            "https://github.com/org/../repo",
            "https://host:notaport/org/repo",
            "has space@host:org/repo",
        ] {
            assert_eq!(canonicalize_remote(url), None, "{url:?}");
        }
    }

    #[test]
    fn user_info_is_redacted_from_every_url_form() {
        for (url, redacted) in [
            (
                "https://user:token@github.com/org/repo.git",
                "https://github.com/org/repo.git",
            ),
            ("https://github.com/org/repo", "https://github.com/org/repo"),
            ("ssh://git@host:22/org/repo", "ssh://host:22/org/repo"),
            ("git@github.com:org/repo.git", "github.com:org/repo.git"),
            ("https://a:b@host", "https://host"),
            ("/srv/git/repo.git", "/srv/git/repo.git"),
            ("C:/repos/project", "C:/repos/project"),
            ("file:///srv/git/repo.git", "file:///srv/git/repo.git"),
        ] {
            assert_eq!(redact_user_info(url), redacted, "{url}");
        }
    }

    /// RSF-M1 stage 4 (moved here from `ah workspace repos` in RSF-M3, which
    /// `repositories.read` shares it with): free text such as Git's error
    /// message has the user info of every URL in it removed, however Git
    /// spelled the URL (quoted, a password holding `@`, several URLs), and text with
    /// no user info is unchanged.
    #[test]
    fn free_text_is_shown_without_user_info() {
        for (text, want) in [
            (
                "fatal: unable to access 'https://owner:tok@en@example.com/r.git/': 403",
                "fatal: unable to access 'https://example.com/r.git/': 403",
            ),
            (
                "fatal: https://x-access-token:ghp_abc@github.com failed; \
                 also ssh://git@host:22/r",
                "fatal: https://github.com failed; also ssh://host:22/r",
            ),
            (
                "Failed to connect to 127.0.0.1 port 9: Connection refused",
                "Failed to connect to 127.0.0.1 port 9: Connection refused",
            ),
            ("http://u:p@h", "http://h"),
        ] {
            assert_eq!(redact_user_info_in_text(text), want, "{text}");
        }
    }
}
